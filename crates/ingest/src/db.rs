//! SQLite output. One transaction, prepared statements — 658k message rows inserted
//! individually with autocommit would take minutes rather than seconds.

use anyhow::Result;
use fbgraph_core::GraphBuilder;
use rusqlite::{params, Connection};

use crate::messages::Built;

const SCHEMA: &str = r#"
CREATE TABLE node(
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,
    key        TEXT NOT NULL UNIQUE,
    label      TEXT NOT NULL,
    first_seen INTEGER,
    last_seen  INTEGER,
    is_self    INTEGER NOT NULL DEFAULT 0,
    is_bot     INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE edge(
    id       INTEGER PRIMARY KEY,
    src      INTEGER NOT NULL REFERENCES node(id),
    dst      INTEGER NOT NULL REFERENCES node(id),
    kind     TEXT NOT NULL,
    weight   REAL NOT NULL,
    first_ts INTEGER,
    last_ts  INTEGER
);

CREATE TABLE message(
    id          INTEGER PRIMARY KEY,
    thread_id   INTEGER NOT NULL REFERENCES node(id),
    sender_id   INTEGER NOT NULL REFERENCES node(id),
    ts_ms       INTEGER NOT NULL,
    content     TEXT,
    media_count INTEGER NOT NULL DEFAULT 0,
    -- 'chat' | 'system' | 'reaction'. Messenger writes conversation events into the
    -- same array as real messages; only 'chat' counts as something a person said.
    kind        TEXT NOT NULL DEFAULT 'chat',
    -- 'add', 'nick_set', … for system rows; NULL for chat.
    system_kind TEXT
);

CREATE TABLE reaction(
    message_id INTEGER NOT NULL REFERENCES message(id),
    actor_id   INTEGER NOT NULL REFERENCES node(id),
    emoji      TEXT NOT NULL
);

CREATE TABLE media(
    id         INTEGER PRIMARY KEY,
    -- The owning thread, kept for fast per-thread browsing.
    owner_id   INTEGER REFERENCES node(id),
    -- The message that carried it, and who sent it. NULL for files on disk that no
    -- message referenced (profile pictures, stickers, post albums).
    message_id INTEGER REFERENCES message(id),
    sender_id  INTEGER REFERENCES node(id),
    path       TEXT NOT NULL,
    ts         INTEGER,
    kind       TEXT NOT NULL
);

CREATE TABLE thread(
    node_id  INTEGER PRIMARY KEY REFERENCES node(id),
    category TEXT NOT NULL,
    path     TEXT NOT NULL
);

CREATE TABLE alias(
    node_id  INTEGER NOT NULL REFERENCES node(id),
    raw_name TEXT NOT NULL
);
"#;

/// Indexes and full-text search are created *after* the bulk insert; building them
/// incrementally during a 658k-row load is markedly slower.
const INDEXES: &str = r#"
CREATE INDEX idx_edge_src  ON edge(src);
CREATE INDEX idx_edge_dst  ON edge(dst);
CREATE INDEX idx_edge_kind ON edge(kind);
CREATE INDEX idx_msg_thread ON message(thread_id, ts_ms);
CREATE INDEX idx_msg_sender ON message(sender_id);
-- Serves both the transcript window (thread + kind, ordered by time) and the chat-only
-- message counts.
CREATE INDEX idx_msg_kind ON message(thread_id, kind, ts_ms);
CREATE INDEX idx_msg_sender_kind ON message(sender_id, kind);
CREATE INDEX idx_reaction_msg ON reaction(message_id);
CREATE INDEX idx_media_owner ON media(owner_id);
CREATE INDEX idx_media_sender ON media(sender_id, kind);
CREATE INDEX idx_media_message ON media(message_id);
CREATE INDEX idx_node_kind ON node(kind);
CREATE INDEX idx_alias_node ON alias(node_id);

CREATE VIRTUAL TABLE message_fts USING fts5(
    content,
    content='message',
    content_rowid='id',
    tokenize='unicode61'
);
INSERT INTO message_fts(rowid, content)
    SELECT id, content FROM message WHERE content IS NOT NULL AND content <> '';
"#;

pub fn write(path: &std::path::Path, g: &GraphBuilder, built: &Built) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let mut conn = Connection::open(path)?;

    // Durability is irrelevant here: the database is a derived artefact that can be
    // rebuilt from the export at any time, so trade safety for load speed.
    conn.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;",
    )?;
    conn.execute_batch(SCHEMA)?;

    let tx = conn.transaction()?;
    {
        let mut ins_node = tx.prepare(
            "INSERT INTO node(id, kind, key, label, first_seen, last_seen, is_self, is_bot)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for n in &g.nodes {
            ins_node.execute(params![
                n.id,
                n.kind.as_str(),
                n.key,
                n.label,
                n.first_seen,
                n.last_seen,
                n.is_self as i32,
                n.is_bot as i32,
            ])?;
        }

        let mut ins_edge = tx.prepare(
            "INSERT INTO edge(src, dst, kind, weight, first_ts, last_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for e in g.edges() {
            ins_edge.execute(params![
                e.src,
                e.dst,
                e.kind.as_str(),
                e.weight,
                e.first_ts,
                e.last_ts
            ])?;
        }

        let mut ins_alias = tx.prepare("INSERT INTO alias(node_id, raw_name) VALUES (?1, ?2)")?;
        for (id, raws) in &g.aliases {
            // Only worth recording when a node was seen spelled more than one way.
            if raws.len() > 1 {
                for raw in raws {
                    ins_alias.execute(params![id, raw])?;
                }
            }
        }

        let mut ins_msg = tx.prepare(
            "INSERT INTO message(id, thread_id, sender_id, ts_ms, content, media_count,
                                 kind, system_kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for m in &built.messages {
            ins_msg.execute(params![
                m.id,
                m.thread_id,
                m.sender_id,
                m.ts_ms,
                m.content,
                m.media_count,
                m.kind,
                m.system_kind,
            ])?;
        }

        let mut ins_reaction =
            tx.prepare("INSERT INTO reaction(message_id, actor_id, emoji) VALUES (?1, ?2, ?3)")?;
        for r in &built.reactions {
            ins_reaction.execute(params![r.message_id, r.actor_id, r.emoji])?;
        }

        let mut ins_thread =
            tx.prepare("INSERT INTO thread(node_id, category, path) VALUES (?1, ?2, ?3)")?;
        for (id, cat, path) in &built.threads {
            ins_thread.execute(params![id, cat, path])?;
        }

        let mut ins_media = tx.prepare(
            "INSERT INTO media(owner_id, message_id, sender_id, path, ts, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for m in &built.media {
            ins_media.execute(params![
                m.thread_id,
                m.message_id,
                m.sender_id,
                m.path,
                m.ts,
                media_kind(&m.path)
            ])?;
        }
    }
    tx.commit()?;

    conn.execute_batch(INDEXES)?;
    conn.execute_batch("PRAGMA optimize; VACUUM;")?;
    Ok(())
}

/// Classify a media path by extension so the UI knows whether it can render it inline.
pub fn media_kind(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "bmp" => "image",
        "gif" => "gif",
        "mp4" | "mov" | "webm" | "mkv" => "video",
        "mp3" | "m4a" | "aac" | "wav" | "ogg" => "audio",
        _ => "file",
    }
}

/// Media on disk that no message referenced — profile pictures, stickers, post albums.
/// Indexed with a NULL owner so the UI can still surface it.
pub fn index_orphan_media(
    path: &std::path::Path,
    export: &std::path::Path,
    known: &std::collections::HashSet<String>,
) -> Result<usize> {
    let mut conn = Connection::open(path)?;
    let tx = conn.transaction()?;
    let mut n = 0;
    {
        let mut ins =
            tx.prepare("INSERT INTO media(owner_id, path, ts, kind) VALUES (NULL, ?1, ?2, ?3)")?;
        for entry in walkdir::WalkDir::new(export).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(export) else { continue };
            let rel = rel.to_string_lossy();
            let kind = media_kind(&rel);
            if kind == "file" || known.contains(rel.as_ref()) {
                continue;
            }
            let ts = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            ins.execute(params![rel.as_ref(), ts, kind])?;
            n += 1;
        }
    }
    tx.commit()?;
    Ok(n)
}
