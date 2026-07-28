//! Loading `graph.db` into memory and answering the questions the detail pane asks.

use anyhow::Result;
use fbgraph_core::{EdgeKind, NodeKind};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;

pub struct Node {
    pub id: u32,
    pub kind: NodeKind,
    pub label: String,
    pub first_seen: Option<i64>,
    pub last_seen: Option<i64>,
    pub is_self: bool,
    pub is_bot: bool,
    /// Only set for threads.
    pub category: Option<String>,
    /// Sum of incident edge weights; drives node size.
    pub degree: f32,
}

pub struct Edge {
    pub src: u32,
    pub dst: u32,
    pub kind: EdgeKind,
    pub weight: f32,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
}

pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// Incident edge indices per node, for neighbour lookups.
    pub incident: Vec<Vec<u32>>,
    conn: Connection,
}

pub struct PersonStats {
    /// Messages they actually wrote.
    pub chat: i64,
    pub first: Option<i64>,
    pub last: Option<i64>,
    /// Rows attributed to them that were Messenger events, not messages.
    pub system: i64,
}

/// Whose media a lightbox is showing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MediaOwner {
    Thread(u32),
    Person(u32),
}

pub struct MediaItem {
    pub path: String,
    pub ts: Option<i64>,
    /// `image`, `gif` or `video`.
    pub kind: String,
    /// The thread it came from, or who sent it — whichever the query did not key on.
    pub context: String,
    /// The message that carried it, for jumping back to where it was sent. `None` for
    /// files on disk no message referenced, and for the handful of messages that carried
    /// media without a sender.
    pub message_id: Option<i64>,
    /// The thread that message belongs to.
    pub thread_id: Option<u32>,
    /// Timestamp of that message, used to anchor the transcript window.
    pub message_ts: Option<i64>,
}

/// Which way a transcript page extends from its anchor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Older,
    Newer,
}

/// One line of a transcript.
pub struct Row {
    pub id: i64,
    pub sender_id: u32,
    pub sender: String,
    pub ts_ms: i64,
    pub content: Option<String>,
    /// `chat`, `system` or `reaction`.
    pub kind: String,
    /// (path, kind) for media carried by this message.
    pub media: Vec<(String, String)>,
    /// (emoji, actor name).
    pub reactions: Vec<(String, String)>,
}

impl Row {
    pub fn is_chat(&self) -> bool {
        self.kind == "chat"
    }
}

impl Graph {
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_conn(Connection::open(path)?)
    }

    /// Build from an open connection, so tests can drive an in-memory database.
    pub fn from_conn(conn: Connection) -> Result<Self> {
        let mut categories: HashMap<u32, String> = HashMap::new();
        {
            let mut st = conn.prepare("SELECT node_id, category FROM thread")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, cat) = row?;
                categories.insert(id, cat);
            }
        }

        let mut nodes = Vec::new();
        {
            let mut st = conn.prepare(
                "SELECT id, kind, label, first_seen, last_seen, is_self, is_bot
                 FROM node ORDER BY id",
            )?;
            let rows = st.query_map([], |r| {
                let id: u32 = r.get(0)?;
                let kind: String = r.get(1)?;
                Ok(Node {
                    id,
                    kind: NodeKind::from_name(&kind).unwrap_or(NodeKind::Person),
                    label: r.get(2)?,
                    first_seen: r.get(3)?,
                    last_seen: r.get(4)?,
                    is_self: r.get::<_, i32>(5)? != 0,
                    is_bot: r.get::<_, i32>(6)? != 0,
                    category: categories.get(&id).cloned(),
                    degree: 0.0,
                })
            })?;
            for n in rows {
                nodes.push(n?);
            }
        }

        let mut edges = Vec::new();
        {
            let mut st =
                conn.prepare("SELECT src, dst, kind, weight, first_ts, last_ts FROM edge")?;
            let rows = st.query_map([], |r| {
                let kind: String = r.get(2)?;
                Ok(Edge {
                    src: r.get(0)?,
                    dst: r.get(1)?,
                    kind: EdgeKind::from_name(&kind).unwrap_or(EdgeKind::CoParticipant),
                    weight: r.get::<_, f64>(3)? as f32,
                    first_ts: r.get(4)?,
                    last_ts: r.get(5)?,
                })
            })?;
            for e in rows {
                edges.push(e?);
            }
        }

        let mut incident = vec![Vec::new(); nodes.len()];
        for (i, e) in edges.iter().enumerate() {
            let w = e.weight.max(1.0);
            if let Some(n) = nodes.get_mut(e.src as usize) {
                n.degree += w;
            }
            if let Some(n) = nodes.get_mut(e.dst as usize) {
                n.degree += w;
            }
            incident[e.src as usize].push(i as u32);
            incident[e.dst as usize].push(i as u32);
        }

        Ok(Graph { nodes, edges, incident, conn })
    }

    pub fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    /// Messages a person actually wrote, their time span, and how many rows attributed to
    /// them were Messenger events rather than messages.
    pub fn person_stats(&self, id: u32) -> Result<PersonStats> {
        let mut st = self.conn.prepare_cached(
            "SELECT count(*) FILTER (WHERE kind = 'chat'),
                    min(NULLIF(ts_ms,0)) FILTER (WHERE kind = 'chat'),
                    max(ts_ms) FILTER (WHERE kind = 'chat'),
                    count(*) FILTER (WHERE kind <> 'chat')
             FROM message WHERE sender_id = ?1",
        )?;
        Ok(st.query_row(params![id], |r| {
            Ok(PersonStats {
                chat: r.get(0)?,
                first: r.get(1)?,
                last: r.get(2)?,
                system: r.get(3)?,
            })
        })?)
    }

    /// Threads a person appears in, most active first. Counts exclude system rows.
    pub fn person_threads(&self, id: u32, limit: usize) -> Result<Vec<(u32, String, i64)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT m.thread_id, n.label, count(*) c FROM message m
             JOIN node n ON n.id = m.thread_id
             WHERE m.sender_id = ?1 AND m.kind = 'chat'
             GROUP BY m.thread_id ORDER BY c DESC LIMIT ?2",
        )?;
        let rows =
            st.query_map(params![id, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Who a person shares the most conversation with, by co-participation weight.
    pub fn top_correspondents(&self, id: u32, limit: usize) -> Vec<(u32, f32)> {
        let mut out: Vec<(u32, f32)> = self.incident[id as usize]
            .iter()
            .filter_map(|&ei| {
                let e = &self.edges[ei as usize];
                (e.kind == EdgeKind::CoParticipant)
                    .then_some((if e.src == id { e.dst } else { e.src }, e.weight))
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.truncate(limit);
        out
    }

    /// Per-sender message counts within a thread, and the participant's node id so the
    /// pane can link back to them.
    pub fn thread_breakdown(&self, id: u32, limit: usize) -> Result<Vec<(u32, String, i64)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT m.sender_id, n.label, count(*) c FROM message m
             JOIN node n ON n.id = m.sender_id
             WHERE m.thread_id = ?1 AND m.kind = 'chat'
             GROUP BY m.sender_id ORDER BY c DESC LIMIT ?2",
        )?;
        let rows =
            st.query_map(params![id, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Total chat messages in a thread.
    pub fn thread_total(&self, id: u32) -> Result<i64> {
        let mut st = self.conn.prepare_cached(
            "SELECT count(*) FROM message WHERE thread_id = ?1 AND kind = 'chat'",
        )?;
        Ok(st.query_row(params![id], |r| r.get(0))?)
    }

    /// Media browsable for a node: every image/gif/video in a thread, or everything a
    /// person sent. Ordered oldest-first so the lightbox pages chronologically.
    pub fn media_list(&self, owner: MediaOwner, limit: usize) -> Result<Vec<MediaItem>> {
        // `msg` is a LEFT JOIN: media indexed from disk that no message referenced still
        // belongs in the gallery, it just has nowhere to jump back to.
        let (sql, id) = match owner {
            MediaOwner::Thread(id) => (
                "SELECT m.path, m.ts, m.kind, n.label, m.message_id, m.owner_id, msg.ts_ms
                 FROM media m
                 LEFT JOIN node n ON n.id = m.sender_id
                 LEFT JOIN message msg ON msg.id = m.message_id
                 WHERE m.owner_id = ?1 AND m.kind IN ('image','gif','video')
                 ORDER BY m.ts, m.id LIMIT ?2",
                id,
            ),
            MediaOwner::Person(id) => (
                "SELECT m.path, m.ts, m.kind, n.label, m.message_id, m.owner_id, msg.ts_ms
                 FROM media m
                 LEFT JOIN node n ON n.id = m.owner_id
                 LEFT JOIN message msg ON msg.id = m.message_id
                 WHERE m.sender_id = ?1 AND m.kind IN ('image','gif','video')
                 ORDER BY m.ts, m.id LIMIT ?2",
                id,
            ),
        };
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map(params![id, limit as i64], |r| {
            Ok(MediaItem {
                path: r.get(0)?,
                ts: r.get(1)?,
                kind: r.get(2)?,
                context: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                message_id: r.get(4)?,
                thread_id: r.get(5)?,
                message_ts: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// How much media a node has, by kind, for the "browse" affordance.
    pub fn media_counts(&self, owner: MediaOwner) -> Result<(i64, i64)> {
        let (sql, id) = match owner {
            MediaOwner::Thread(id) => {
                ("SELECT kind, count(*) FROM media WHERE owner_id = ?1 GROUP BY kind", id)
            }
            MediaOwner::Person(id) => {
                ("SELECT kind, count(*) FROM media WHERE sender_id = ?1 GROUP BY kind", id)
            }
        };
        let mut st = self.conn.prepare_cached(sql)?;
        let rows =
            st.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let (mut pics, mut vids) = (0, 0);
        for row in rows {
            let (kind, n) = row?;
            match kind.as_str() {
                "image" | "gif" => pics += n,
                "video" => vids += n,
                _ => {}
            }
        }
        Ok((pics, vids))
    }

    // ------------------------------------------------------------- transcript

    /// A window of a thread's messages, returned oldest-first.
    ///
    /// The largest thread holds 142,579 messages, so the transcript never loads a whole
    /// conversation — it pages around an anchor and extends as the reader scrolls.
    pub fn transcript_window(
        &self,
        thread: u32,
        anchor_ts: Option<i64>,
        dir: Dir,
        limit: usize,
    ) -> Result<Vec<Row>> {
        let sql = match (dir, anchor_ts) {
            // Newest page: take the tail and reverse it.
            (Dir::Older, None) => {
                "SELECT m.id, m.sender_id, n.label, m.ts_ms, m.content, m.kind, m.media_count
                 FROM message m JOIN node n ON n.id = m.sender_id
                 WHERE m.thread_id = ?1 ORDER BY m.ts_ms DESC, m.id DESC LIMIT ?3"
            }
            (Dir::Older, Some(_)) => {
                "SELECT m.id, m.sender_id, n.label, m.ts_ms, m.content, m.kind, m.media_count
                 FROM message m JOIN node n ON n.id = m.sender_id
                 WHERE m.thread_id = ?1 AND m.ts_ms < ?2
                 ORDER BY m.ts_ms DESC, m.id DESC LIMIT ?3"
            }
            (Dir::Newer, _) => {
                "SELECT m.id, m.sender_id, n.label, m.ts_ms, m.content, m.kind, m.media_count
                 FROM message m JOIN node n ON n.id = m.sender_id
                 WHERE m.thread_id = ?1 AND m.ts_ms > ?2
                 ORDER BY m.ts_ms, m.id LIMIT ?3"
            }
        };
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map(params![thread, anchor_ts.unwrap_or(0), limit as i64], |r| {
            Ok(Row {
                id: r.get(0)?,
                sender_id: r.get(1)?,
                sender: r.get(2)?,
                ts_ms: r.get(3)?,
                content: r.get(4)?,
                kind: r.get(5)?,
                media: Vec::new(),
                reactions: Vec::new(),
            })
        })?;
        let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if dir == Dir::Older {
            out.reverse();
        }
        self.hydrate(&mut out)?;
        Ok(out)
    }

    /// Attach reactions and media to a loaded window — two queries for the whole page
    /// rather than two per row.
    fn hydrate(&self, rows: &mut [Row]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = rows.iter().map(|r| r.id.to_string()).collect();
        let list = ids.join(",");
        let index: HashMap<i64, usize> = rows.iter().enumerate().map(|(i, r)| (r.id, i)).collect();

        let sql = format!(
            "SELECT x.message_id, x.emoji, n.label FROM reaction x
             JOIN node n ON n.id = x.actor_id WHERE x.message_id IN ({list})"
        );
        for row in self.conn.prepare(&sql)?.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })? {
            let (mid, emoji, actor) = row?;
            if let Some(&i) = index.get(&mid) {
                rows[i].reactions.push((emoji, actor));
            }
        }

        let sql = format!("SELECT message_id, path, kind FROM media WHERE message_id IN ({list})");
        for row in self.conn.prepare(&sql)?.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })? {
            let (mid, path, kind) = row?;
            if let Some(&i) = index.get(&mid) {
                rows[i].media.push((path, kind));
            }
        }
        Ok(())
    }

    pub fn aliases(&self, id: u32) -> Result<Vec<String>> {
        let mut st =
            self.conn.prepare_cached("SELECT DISTINCT raw_name FROM alias WHERE node_id = ?1")?;
        let rows = st.query_map(params![id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Full-text search over message bodies.
    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<MessageHit>> {
        let mut st = self.conn.prepare_cached(
            "SELECT m.thread_id, t.label, s.label, m.ts_ms,
                    snippet(message_fts, 0, '', '', '…', 12)
             FROM message_fts f
             JOIN message m ON m.id = f.rowid
             JOIN node t ON t.id = m.thread_id
             JOIN node s ON s.id = m.sender_id
             WHERE message_fts MATCH ?1 AND m.kind = 'chat' ORDER BY rank LIMIT ?2",
        )?;
        let rows = st.query_map(params![query, limit as i64], |r| {
            Ok(MessageHit {
                thread_id: r.get(0)?,
                thread: r.get(1)?,
                sender: r.get(2)?,
                ts_ms: r.get(3)?,
                snippet: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

/// One full-text search result.
pub struct MessageHit {
    pub thread_id: u32,
    pub thread: String,
    pub sender: String,
    pub ts_ms: i64,
    pub snippet: String,
}

/// Escape a user's raw search box input into a safe FTS5 MATCH expression.
///
/// FTS5 treats characters like `"`, `*`, `:` and `-` as operators, so an unescaped query
/// is both a syntax-error risk and a surprise. Each whitespace-separated word is quoted
/// and the words are ANDed.
pub fn fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split_whitespace()
        .map(|w| w.replace('"', ""))
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" AND "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_terms_and_ands_them() {
        assert_eq!(fts_query("knowledge graph").as_deref(), Some("\"knowledge\" AND \"graph\""));
    }

    #[test]
    fn strips_fts_operators_that_would_be_a_syntax_error() {
        // A bare `"` or a trailing `-` would otherwise make MATCH fail outright.
        assert_eq!(fts_query("say \"hi\"").as_deref(), Some("\"say\" AND \"hi\""));
        assert!(fts_query("  ").is_none());
    }
}
