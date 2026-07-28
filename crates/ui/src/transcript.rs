//! Reading a conversation.
//!
//! Threads run to 142,579 messages, so this holds a window rather than the whole
//! conversation: it opens at the newest page (or at a search hit) and extends in either
//! direction as the reader reaches an end.

use crate::graph::{Dir, Graph, Row};

/// How many rows a single page fetch pulls.
const PAGE: usize = 300;

/// Ceiling on rows held in memory; older pages are dropped from the far end when the
/// reader keeps scrolling one way.
const MAX_LOADED: usize = 3000;

pub struct Transcript {
    pub thread: u32,
    pub rows: Vec<Row>,
    /// No more history in that direction.
    pub at_oldest: bool,
    pub at_newest: bool,
    /// Message this view was opened on — a search hit, or the message that carried a
    /// photo. Highlighted, and scrolled to once.
    pub focus: Option<i64>,
    /// Cleared after the first scroll so the reader is not yanked back on every frame.
    pub scroll_pending: bool,
    /// Show Messenger's own events (joins, nickname changes, reaction notices).
    pub show_system: bool,
}

impl Transcript {
    /// Open at the newest messages, or centred on `anchor_ts` when arriving from a search
    /// hit or from a photo in the gallery. `focus` marks the exact message to highlight.
    pub fn open(g: &Graph, thread: u32, anchor_ts: Option<i64>, focus: Option<i64>) -> Self {
        let mut t = Transcript {
            thread,
            rows: Vec::new(),
            at_oldest: false,
            at_newest: anchor_ts.is_none(),
            focus,
            scroll_pending: focus.is_some() || anchor_ts.is_some(),
            show_system: true,
        };

        match anchor_ts {
            None => {
                t.rows = g.transcript_window(thread, None, Dir::Older, PAGE).unwrap_or_default();
                t.at_oldest = t.rows.len() < PAGE;
            }
            Some(ts) => {
                // Half a page either side of the hit, so there is context above and below.
                let mut before = g
                    .transcript_window(thread, Some(ts + 1), Dir::Older, PAGE / 2)
                    .unwrap_or_default();
                let after =
                    g.transcript_window(thread, Some(ts), Dir::Newer, PAGE / 2).unwrap_or_default();
                t.at_oldest = before.len() < PAGE / 2;
                t.at_newest = after.len() < PAGE / 2;
                before.extend(after);
                t.rows = before;
                // A caller that knew only the timestamp still gets a highlight: pick the
                // message at that instant.
                if t.focus.is_none() {
                    t.focus = t.rows.iter().find(|r| r.ts_ms == ts).map(|r| r.id);
                }
            }
        }
        t
    }

    /// Fetch the next page of older messages.
    pub fn load_older(&mut self, g: &Graph) {
        if self.at_oldest {
            return;
        }
        let anchor = self.rows.first().map(|r| r.ts_ms);
        let older = g.transcript_window(self.thread, anchor, Dir::Older, PAGE).unwrap_or_default();
        self.at_oldest = older.len() < PAGE;
        if older.is_empty() {
            return;
        }
        let mut merged = older;
        merged.append(&mut self.rows);
        self.rows = merged;
        // Trim from the newer end, which is the direction being scrolled away from.
        if self.rows.len() > MAX_LOADED {
            self.rows.truncate(MAX_LOADED);
            self.at_newest = false;
        }
    }

    /// Fetch the next page of newer messages.
    pub fn load_newer(&mut self, g: &Graph) {
        if self.at_newest {
            return;
        }
        let anchor = self.rows.last().map(|r| r.ts_ms);
        let newer = g.transcript_window(self.thread, anchor, Dir::Newer, PAGE).unwrap_or_default();
        self.at_newest = newer.len() < PAGE;
        if newer.is_empty() {
            return;
        }
        self.rows.extend(newer);
        if self.rows.len() > MAX_LOADED {
            let excess = self.rows.len() - MAX_LOADED;
            self.rows.drain(..excess);
            self.at_oldest = false;
        }
    }

    /// Rows to draw, honouring the system-message toggle.
    pub fn visible(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(move |r| self.show_system || r.is_chat())
    }
}

/// Collapse a row's reactions into `[(emoji, count, "who, who")]`, most-used first —
/// what actually gets drawn under a message.
pub fn summarise_reactions(row: &Row) -> Vec<(String, usize, String)> {
    let mut order: Vec<String> = Vec::new();
    let mut by_emoji: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    for (emoji, actor) in &row.reactions {
        if !by_emoji.contains_key(emoji.as_str()) {
            order.push(emoji.clone());
        }
        by_emoji.entry(emoji.as_str()).or_default().push(actor.as_str());
    }
    let mut out: Vec<(String, usize, String)> = order
        .into_iter()
        .map(|e| {
            let who = by_emoji.remove(e.as_str()).unwrap_or_default();
            (e, who.len(), who.join(", "))
        })
        .collect();
    out.sort_by_key(|(_, count, _)| std::cmp::Reverse(*count));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::MediaOwner;
    use rusqlite::Connection;

    /// A miniature `graph.db`: one thread, one sender, `n` messages, and a photo on the
    /// message at `media_on`. Enough to exercise windowing, focus and backlinks without
    /// depending on the real export.
    fn fixture(n: i64, media_on: i64) -> Graph {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE node(id INTEGER PRIMARY KEY, kind TEXT, key TEXT, label TEXT,
                first_seen INTEGER, last_seen INTEGER, is_self INTEGER, is_bot INTEGER);
             CREATE TABLE edge(id INTEGER PRIMARY KEY, src INTEGER, dst INTEGER, kind TEXT,
                weight REAL, first_ts INTEGER, last_ts INTEGER);
             CREATE TABLE message(id INTEGER PRIMARY KEY, thread_id INTEGER, sender_id INTEGER,
                ts_ms INTEGER, content TEXT, media_count INTEGER, kind TEXT, system_kind TEXT);
             CREATE TABLE reaction(message_id INTEGER, actor_id INTEGER, emoji TEXT);
             CREATE TABLE media(id INTEGER PRIMARY KEY, owner_id INTEGER, message_id INTEGER,
                sender_id INTEGER, path TEXT, ts INTEGER, kind TEXT);
             CREATE TABLE thread(node_id INTEGER PRIMARY KEY, category TEXT, path TEXT);
             CREATE TABLE alias(node_id INTEGER, raw_name TEXT);
             INSERT INTO node VALUES (0,'Person','Person:sam','Sam',0,0,1,0);
             INSERT INTO node VALUES (1,'Thread','Thread:t','Chat',0,0,0,0);
             INSERT INTO thread VALUES (1,'inbox','inbox/t');",
        )
        .unwrap();
        for i in 1..=n {
            conn.execute(
                "INSERT INTO message VALUES (?1, 1, 0, ?2, ?3, 0, 'chat', NULL)",
                rusqlite::params![i, i * 1000, format!("msg {i}")],
            )
            .unwrap();
        }
        conn.execute("INSERT INTO reaction VALUES (?1, 0, '❤')", [media_on]).unwrap();
        conn.execute(
            "INSERT INTO media VALUES (1, 1, ?1, 0, 'photos/x.jpg', 55, 'image')",
            [media_on],
        )
        .unwrap();
        Graph::from_conn(conn).unwrap()
    }

    #[test]
    fn opens_on_the_newest_page_and_pages_backwards() {
        let g = fixture(700, 3);
        let mut t = Transcript::open(&g, 1, None, None);
        assert_eq!(t.rows.len(), PAGE);
        // Newest page: the last message in the thread is present, the first is not.
        assert_eq!(t.rows.last().unwrap().id, 700);
        assert!(t.at_newest);
        assert!(!t.at_oldest);

        t.load_older(&g);
        assert_eq!(t.rows.len(), PAGE * 2);
        // Still in ascending order after the merge.
        assert!(t.rows.windows(2).all(|w| w[0].ts_ms <= w[1].ts_ms));
        assert_eq!(t.rows.last().unwrap().id, 700);
    }

    #[test]
    fn opening_on_a_message_centres_and_focuses_it() {
        let g = fixture(700, 3);
        // Arriving from a photo backlink: anchor timestamp plus the exact message.
        let t = Transcript::open(&g, 1, Some(350_000), Some(350));
        assert_eq!(t.focus, Some(350));
        assert!(t.scroll_pending);
        // Context exists on both sides of the focused message.
        let pos = t.rows.iter().position(|r| r.id == 350).expect("focused row loaded");
        assert!(pos > 0, "should have earlier context");
        assert!(pos < t.rows.len() - 1, "should have later context");
    }

    #[test]
    fn a_timestamp_alone_still_resolves_to_a_message() {
        // Search hits know the moment but not the row id.
        let g = fixture(700, 3);
        let t = Transcript::open(&g, 1, Some(120_000), None);
        assert_eq!(t.focus, Some(120));
    }

    #[test]
    fn media_carries_the_backlink_to_its_message() {
        let g = fixture(20, 7);
        let items = g.media_list(MediaOwner::Thread(1), 100).unwrap();
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!(it.message_id, Some(7));
        assert_eq!(it.thread_id, Some(1));
        // The anchor must be the *message's* time, not the file's mtime.
        assert_eq!(it.message_ts, Some(7000));
        assert_ne!(it.ts, it.message_ts);
    }

    #[test]
    fn a_loaded_window_carries_its_reactions_and_media() {
        let g = fixture(20, 7);
        let t = Transcript::open(&g, 1, None, None);
        let row = t.rows.iter().find(|r| r.id == 7).unwrap();
        assert_eq!(row.reactions.len(), 1);
        assert_eq!(row.media.len(), 1);
        // Neighbouring rows are not accidentally given them.
        assert!(t.rows.iter().find(|r| r.id == 6).unwrap().reactions.is_empty());
    }

    fn row(reactions: &[(&str, &str)]) -> Row {
        Row {
            id: 1,
            sender_id: 0,
            sender: "A".into(),
            ts_ms: 0,
            content: None,
            kind: "chat".into(),
            media: Vec::new(),
            reactions: reactions
                .iter()
                .map(|(e, a)| ((*e).to_string(), (*a).to_string()))
                .collect(),
        }
    }

    #[test]
    fn groups_reactions_by_emoji_most_used_first() {
        let r = row(&[("❤", "Sam"), ("😆", "Dylan"), ("❤", "Omar"), ("❤", "Matt")]);
        let s = summarise_reactions(&r);
        assert_eq!(s[0].0, "❤");
        assert_eq!(s[0].1, 3);
        assert_eq!(s[0].2, "Sam, Omar, Matt");
        assert_eq!(s[1], ("😆".to_string(), 1, "Dylan".to_string()));
    }

    #[test]
    fn no_reactions_gives_nothing_to_draw() {
        assert!(summarise_reactions(&row(&[])).is_empty());
    }
}
