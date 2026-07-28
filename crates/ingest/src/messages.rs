//! Message thread ingestion — the bulk of the export at ~170MB across 554 threads.
//!
//! Parsed in parallel with rayon, then folded into the graph serially so that node ids
//! stay deterministic regardless of the order threads finish in.

use anyhow::{Context, Result};
use fbgraph_core::schema::MessageFile;
use fbgraph_core::{
    co_participation_weight, EdgeKind, GraphBuilder, NodeId, NodeKind, SystemMessage,
};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::PathBuf;

/// Co-participation is not computed for threads above this many people.
///
/// The largest threads in this export are 250-member spam blasts in `filtered_threads`
/// ("privatechat305", "mylivecamsroom3398"); pairing everyone in them would add ~1.7M
/// meaningless edges and drown the real social structure. Above this size, sharing a
/// thread says nothing about knowing someone.
const MAX_CO_PARTICIPATION_THREAD: usize = 25;

/// One thread, merged across its `message_1.json`, `message_2.json`, … parts.
pub struct Thread {
    pub path: String,
    pub title: String,
    /// `inbox`, `filtered_threads`, `message_requests`, `archived_threads`, `e2ee_cutover`.
    /// Spam lands in `filtered_threads` and `message_requests`, so the UI filters on this.
    pub category: String,
    pub participants: Vec<String>,
    pub messages: Vec<Msg>,
    /// Media from messages that carried no sender, so cannot be attached to a row.
    pub orphan_media: Vec<MediaItem>,
}

/// A media file referenced by a message: path relative to the export root, plus its
/// creation timestamp.
pub type MediaItem = (String, Option<i64>);

pub struct Msg {
    pub sender: String,
    pub ts_ms: i64,
    pub content: Option<String>,
    pub media: Vec<MediaItem>,
    /// (actor, reaction) pairs on this message, from the structured `reactions` array.
    pub reactions: Vec<(String, String)>,
    /// Set when the body is a Messenger system event rather than something typed.
    pub system: Option<SystemMessage>,
}

impl Msg {
    /// `chat`, `system` or `reaction` — what the UI and the counts key off.
    pub fn kind(&self) -> &'static str {
        self.system.as_ref().map_or("chat", |s| s.kind.message_kind())
    }

    pub fn system_kind(&self) -> Option<&'static str> {
        self.system.as_ref().map(|s| s.kind.as_str())
    }
}

/// A message row destined for SQLite, with graph ids resolved.
pub struct MessageRow {
    /// Assigned explicitly rather than left to autoincrement, so `reaction.message_id`
    /// and `media.message_id` can be written in the same pass.
    pub id: i64,
    pub thread_id: NodeId,
    pub sender_id: NodeId,
    pub ts_ms: i64,
    pub content: Option<String>,
    pub media_count: u32,
    pub kind: &'static str,
    pub system_kind: Option<&'static str>,
}

/// A reaction on a specific message, ready for the `reaction` table.
pub struct ReactionRow {
    pub message_id: i64,
    pub actor_id: NodeId,
    pub emoji: String,
}

/// A media file, attributed as tightly as the export allows.
pub struct MediaRow {
    pub path: String,
    pub ts: Option<i64>,
    pub thread_id: NodeId,
    pub message_id: Option<i64>,
    pub sender_id: Option<NodeId>,
}

pub fn parse_threads(files: &[(String, Vec<PathBuf>)]) -> Result<Vec<Thread>> {
    files.par_iter().map(|(rel, parts)| parse_thread(rel, parts)).collect::<Result<Vec<_>>>()
}

fn parse_thread(rel: &str, parts: &[PathBuf]) -> Result<Thread> {
    let mut thread = Thread {
        path: rel.to_string(),
        title: String::new(),
        category: rel.split('/').next().unwrap_or("inbox").to_string(),
        participants: Vec::new(),
        messages: Vec::new(),
        orphan_media: Vec::new(),
    };

    for path in parts {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let file: MessageFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing {}", path.display()))?;

        if thread.title.is_empty() {
            if let Some(t) = file.title {
                thread.title = t;
            }
        }
        for p in file.participants {
            if !thread.participants.contains(&p.name) {
                thread.participants.push(p.name);
            }
        }
        for m in file.messages {
            let media: Vec<MediaItem> =
                m.media().filter_map(|x| Some((x.uri.clone()?, x.creation_timestamp))).collect();

            // Media on a senderless message can still be shown against the thread, but
            // there is nobody to attribute it to.
            let Some(sender) = m.sender_name else {
                thread.orphan_media.extend(media);
                continue;
            };

            thread.messages.push(Msg {
                sender,
                ts_ms: m.timestamp_ms.unwrap_or(0),
                content: m.content.clone(),
                media,
                reactions: m
                    .reactions
                    .into_iter()
                    .filter_map(|r| Some((r.actor?, r.reaction.unwrap_or_default())))
                    .collect(),
                system: m.content.as_deref().and_then(fbgraph_core::classify_system),
            });
        }
    }

    // The thread's own directory name is the fallback title for unnamed 1:1 chats.
    if thread.title.is_empty() {
        thread.title = rel.rsplit('/').next().unwrap_or(rel).to_string();
    }
    Ok(thread)
}

/// Everything the graph pass produces beyond the nodes and edges themselves.
#[derive(Default)]
pub struct Built {
    pub messages: Vec<MessageRow>,
    pub reactions: Vec<ReactionRow>,
    pub media: Vec<MediaRow>,
    /// (thread node, category, thread_path) for the `thread` detail table.
    pub threads: Vec<(NodeId, String, String)>,
}

/// Fold parsed threads into the graph, returning the rows destined for SQLite.
///
/// Produces `PARTICIPATES_IN`, `MESSAGED_IN`, `REACTED_TO` and the derived
/// `CO_PARTICIPANT` edges.
pub fn build(threads: &[Thread], g: &mut GraphBuilder) -> Built {
    let mut out = Built::default();
    let me = g.me();

    for t in threads {
        let span: Vec<i64> = t.messages.iter().map(|m| m.ts_ms / 1000).filter(|s| *s > 0).collect();
        let first = span.iter().copied().min();
        let last = span.iter().copied().max();
        // Keyed on the thread's directory path: titles collide across unnamed chats.
        // Interned twice so the node's active window covers the whole conversation
        // rather than collapsing to its first message.
        let thread_id = g.node_keyed(NodeKind::Thread, &t.path, &t.title, first);
        g.node_keyed(NodeKind::Thread, &t.path, &t.title, last);

        // Senders are the ground truth for who was actually in a conversation; the
        // `participants` list omits people who left, and includes some who never spoke.
        let mut people: Vec<NodeId> = Vec::new();
        for name in &t.participants {
            let p = g.node(NodeKind::Person, name, first);
            g.edge(p, thread_id, EdgeKind::ParticipatesIn, 1.0, first);
            if !people.contains(&p) {
                people.push(p);
            }
        }

        // Per-thread message tallies, so MESSAGED_IN carries volume rather than 1.
        // Only chat rows are counted: "how much this person talks" should not be
        // inflated by group-admin events and reaction notices.
        let mut sent: HashMap<NodeId, (u32, i64, i64)> = HashMap::new();
        for m in &t.messages {
            let ts = if m.ts_ms > 0 { Some(m.ts_ms / 1000) } else { None };
            let sender = g.node(NodeKind::Person, &m.sender, ts);
            if !people.contains(&sender) {
                people.push(sender);
            }

            let message_id = out.messages.len() as i64 + 1;
            let kind = m.kind();

            if kind == "chat" {
                let e = sent.entry(sender).or_insert((0, i64::MAX, i64::MIN));
                e.0 += 1;
                if m.ts_ms > 0 {
                    e.1 = e.1.min(m.ts_ms / 1000);
                    e.2 = e.2.max(m.ts_ms / 1000);
                }
            }

            // Structured reactions: an edge from the reactor to the message's sender,
            // plus a row so the transcript can show the emoji against the message.
            for (actor, emoji) in &m.reactions {
                let a = g.node(NodeKind::Person, actor, ts);
                if !people.contains(&a) {
                    people.push(a);
                }
                g.edge(a, sender, EdgeKind::ReactedTo, 1.0, ts);
                out.reactions.push(ReactionRow { message_id, actor_id: a, emoji: emoji.clone() });
            }

            // The older text form ("Nadia reacted ❤ to your message") names an actor and
            // an emoji but not which message, so it yields an edge to the account owner
            // and no reaction row.
            if m.system.as_ref().map(|s| s.kind) == Some(fbgraph_core::SystemKind::Reaction) {
                g.edge(sender, me, EdgeKind::ReactedTo, 1.0, ts);
            }

            for (uri, mts) in &m.media {
                out.media.push(MediaRow {
                    path: uri.clone(),
                    ts: *mts,
                    thread_id,
                    message_id: Some(message_id),
                    sender_id: Some(sender),
                });
            }

            out.messages.push(MessageRow {
                id: message_id,
                thread_id,
                sender_id: sender,
                ts_ms: m.ts_ms,
                content: m.content.clone(),
                media_count: m.media.len() as u32,
                kind,
                system_kind: m.system_kind(),
            });
        }

        for (sender, (count, lo, hi)) in sent {
            let lo = (lo != i64::MAX).then_some(lo);
            let hi = (hi != i64::MIN).then_some(hi);
            g.edge_span(sender, thread_id, EdgeKind::MessagedIn, count as f64, lo, hi);
        }

        // Co-participation: every unordered pair in the thread, weighted down by size.
        // Stored once per pair (lower id first) so the edge is undirected.
        if people.len() <= MAX_CO_PARTICIPATION_THREAD {
            let w = co_participation_weight(people.len());
            for i in 0..people.len() {
                for j in (i + 1)..people.len() {
                    let (a, b) = (people[i].min(people[j]), people[i].max(people[j]));
                    g.edge(a, b, EdgeKind::CoParticipant, w, first);
                }
            }
        }

        for (uri, ts) in &t.orphan_media {
            out.media.push(MediaRow {
                path: uri.clone(),
                ts: *ts,
                thread_id,
                message_id: None,
                sender_id: None,
            });
        }
        out.threads.push((thread_id, t.category.clone(), t.path.clone()));
    }

    out
}
