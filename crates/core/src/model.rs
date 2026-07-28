//! The graph model: node/edge kinds, and the name interner that gives people identity.

use crate::text::normalise_name;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NodeKind {
    Person,
    Thread,
    Group,
    Event,
    Page,
    Place,
    App,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::Person => "Person",
            NodeKind::Thread => "Thread",
            NodeKind::Group => "Group",
            NodeKind::Event => "Event",
            NodeKind::Page => "Page",
            NodeKind::Place => "Place",
            NodeKind::App => "App",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "Person" => NodeKind::Person,
            "Thread" => NodeKind::Thread,
            "Group" => NodeKind::Group,
            "Event" => NodeKind::Event,
            "Page" => NodeKind::Page,
            "Place" => NodeKind::Place,
            "App" => NodeKind::App,
            _ => return None,
        })
    }

    pub const ALL: [NodeKind; 7] = [
        NodeKind::Person,
        NodeKind::Thread,
        NodeKind::Group,
        NodeKind::Event,
        NodeKind::Page,
        NodeKind::Place,
        NodeKind::App,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EdgeKind {
    ParticipatesIn,
    MessagedIn,
    ReactedTo,
    FriendOf,
    FormerFriendOf,
    SentRequestTo,
    ReceivedRequestFrom,
    CommentedOn,
    TaggedWith,
    /// Declared family relation from `profile_information.json`.
    FamilyMember,
    /// Current city / hometown.
    LivesIn,
    MemberOf,
    FormerMemberOf,
    PostedIn,
    Attended,
    Declined,
    Interested,
    Hosted,
    InvitedTo,
    Likes,
    Follows,
    Recommends,
    CheckedInAt,
    PostedVia,
    /// Derived: two people sharing message threads. The edge that reveals clusters.
    CoParticipant,
}

impl EdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::ParticipatesIn => "PARTICIPATES_IN",
            EdgeKind::MessagedIn => "MESSAGED_IN",
            EdgeKind::ReactedTo => "REACTED_TO",
            EdgeKind::FriendOf => "FRIEND_OF",
            EdgeKind::FormerFriendOf => "FORMER_FRIEND_OF",
            EdgeKind::SentRequestTo => "SENT_REQUEST_TO",
            EdgeKind::ReceivedRequestFrom => "RECEIVED_REQUEST_FROM",
            EdgeKind::CommentedOn => "COMMENTED_ON",
            EdgeKind::TaggedWith => "TAGGED_WITH",
            EdgeKind::FamilyMember => "FAMILY_MEMBER",
            EdgeKind::LivesIn => "LIVES_IN",
            EdgeKind::MemberOf => "MEMBER_OF",
            EdgeKind::FormerMemberOf => "FORMER_MEMBER_OF",
            EdgeKind::PostedIn => "POSTED_IN",
            EdgeKind::Attended => "ATTENDED",
            EdgeKind::Declined => "DECLINED",
            EdgeKind::Interested => "INTERESTED",
            EdgeKind::Hosted => "HOSTED",
            EdgeKind::InvitedTo => "INVITED_TO",
            EdgeKind::Likes => "LIKES",
            EdgeKind::Follows => "FOLLOWS",
            EdgeKind::Recommends => "RECOMMENDS",
            EdgeKind::CheckedInAt => "CHECKED_IN_AT",
            EdgeKind::PostedVia => "POSTED_VIA",
            EdgeKind::CoParticipant => "CO_PARTICIPANT",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == s)
    }

    pub const ALL: [EdgeKind; 25] = [
        EdgeKind::ParticipatesIn,
        EdgeKind::MessagedIn,
        EdgeKind::ReactedTo,
        EdgeKind::FriendOf,
        EdgeKind::FormerFriendOf,
        EdgeKind::SentRequestTo,
        EdgeKind::ReceivedRequestFrom,
        EdgeKind::CommentedOn,
        EdgeKind::TaggedWith,
        EdgeKind::FamilyMember,
        EdgeKind::LivesIn,
        EdgeKind::MemberOf,
        EdgeKind::FormerMemberOf,
        EdgeKind::PostedIn,
        EdgeKind::Attended,
        EdgeKind::Declined,
        EdgeKind::Interested,
        EdgeKind::Hosted,
        EdgeKind::InvitedTo,
        EdgeKind::Likes,
        EdgeKind::Follows,
        EdgeKind::Recommends,
        EdgeKind::CheckedInAt,
        EdgeKind::PostedVia,
        EdgeKind::CoParticipant,
    ];
}

pub type NodeId = u32;

#[derive(Debug, Clone)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    /// Stable identity: `"Person:alex morgan"`, `"Thread:inbox/weekendcrew_109..."`.
    pub key: String,
    /// Human-readable label (the best-known spelling).
    pub label: String,
    pub first_seen: Option<i64>,
    pub last_seen: Option<i64>,
    pub is_self: bool,
    pub is_bot: bool,
}

#[derive(Debug, Clone)]
pub struct Edge {
    pub src: NodeId,
    pub dst: NodeId,
    pub kind: EdgeKind,
    pub weight: f64,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
}

/// Senders that are automated rather than people. Flagged so they can be filtered out;
/// they are still stored, because their messages are part of thread history.
const BOTS: [&str; 3] = ["meta ai", "facebook user", "messenger"];

/// Builds the node/edge sets, interning people by normalised name.
///
/// Identity is name-based because the export carries no user IDs outside thread
/// directory names. `alias` retains every raw spelling seen for a person so that
/// name-variant collapsing can be reviewed after the fact.
#[derive(Default)]
pub struct GraphBuilder {
    pub nodes: Vec<Node>,
    index: HashMap<String, NodeId>,
    /// person id -> every distinct raw spelling encountered.
    pub aliases: HashMap<NodeId, Vec<String>>,
    /// Edges accumulated with (src, dst, kind) collapsed and weights summed.
    agg: HashMap<(NodeId, NodeId, EdgeKind), Edge>,
    /// The owner's name as it should be displayed, and case-folded for matching.
    self_display: String,
    self_folded: String,
}

impl GraphBuilder {
    pub fn new(self_name: &str) -> Self {
        let display = normalise_name(self_name);
        Self { self_folded: display.to_lowercase(), self_display: display, ..Default::default() }
    }

    /// Intern a node, returning its id. Repeated calls with the same kind+name widen the
    /// node's first/last-seen window rather than creating a duplicate.
    pub fn node(&mut self, kind: NodeKind, name: &str, ts: Option<i64>) -> NodeId {
        self.node_keyed(kind, name, name, ts)
    }

    /// Intern a node whose identity is not its display name.
    ///
    /// Message threads need this: two distinct conversations can share a title (unnamed
    /// group chats especially), so they are keyed on their unique `thread_path` while
    /// still displaying the human-readable title.
    pub fn node_keyed(
        &mut self,
        kind: NodeKind,
        identity: &str,
        display: &str,
        ts: Option<i64>,
    ) -> NodeId {
        let label = normalise_name(display);
        let folded = normalise_name(identity).to_lowercase();
        let key = format!("{}:{}", kind.as_str(), folded);

        let id = match self.index.get(&key) {
            Some(&id) => id,
            None => {
                let id = self.nodes.len() as NodeId;
                let is_self = kind == NodeKind::Person && folded == self.self_folded;
                let is_bot = kind == NodeKind::Person && BOTS.contains(&folded.as_str());
                self.nodes.push(Node {
                    id,
                    kind,
                    key: key.clone(),
                    label: label.clone(),
                    first_seen: ts,
                    last_seen: ts,
                    is_self,
                    is_bot,
                });
                self.index.insert(key, id);
                id
            }
        };

        let node = &mut self.nodes[id as usize];
        if let Some(t) = ts {
            node.first_seen = Some(node.first_seen.map_or(t, |c| c.min(t)));
            node.last_seen = Some(node.last_seen.map_or(t, |c| c.max(t)));
        }
        let raws = self.aliases.entry(id).or_default();
        if !raws.iter().any(|r| r == display) {
            raws.push(display.to_string());
        }
        id
    }

    /// Convenience for the account owner.
    pub fn me(&mut self) -> NodeId {
        let name = self.self_display.clone();
        self.node(NodeKind::Person, &name, None)
    }

    /// Add `weight` to the (src, dst, kind) edge, creating it if new. Self-loops are
    /// dropped: "commented on his own post" must not become an edge from a node to itself.
    pub fn edge(&mut self, src: NodeId, dst: NodeId, kind: EdgeKind, weight: f64, ts: Option<i64>) {
        self.edge_span(src, dst, kind, weight, ts, ts);
    }

    /// As [`GraphBuilder::edge`], but for an edge covering a known time range — a sender's
    /// first and last message in a thread, rather than a single instant.
    pub fn edge_span(
        &mut self,
        src: NodeId,
        dst: NodeId,
        kind: EdgeKind,
        weight: f64,
        first: Option<i64>,
        last: Option<i64>,
    ) {
        if src == dst {
            return;
        }
        let e = self.agg.entry((src, dst, kind)).or_insert(Edge {
            src,
            dst,
            kind,
            weight: 0.0,
            first_ts: first,
            last_ts: last,
        });
        e.weight += weight;
        if let Some(t) = first {
            e.first_ts = Some(e.first_ts.map_or(t, |c| c.min(t)));
            e.last_ts = Some(e.last_ts.map_or(t, |c| c.max(t)));
        }
        if let Some(t) = last {
            e.first_ts = Some(e.first_ts.map_or(t, |c| c.min(t)));
            e.last_ts = Some(e.last_ts.map_or(t, |c| c.max(t)));
        }
    }

    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        self.agg.values()
    }

    pub fn edge_count(&self) -> usize {
        self.agg.len()
    }

    pub fn label(&self, id: NodeId) -> &str {
        &self.nodes[id as usize].label
    }
}

/// Weight contributed to a co-participation edge by one shared thread.
///
/// Two people alone in a thread are strongly connected; two people in a 200-member group
/// chat barely are. `1 / ln(n + 1)` decays with thread size without collapsing to zero.
pub fn co_participation_weight(participant_count: usize) -> f64 {
    1.0 / ((participant_count as f64) + 1.0).ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_case_and_whitespace_insensitive() {
        let mut g = GraphBuilder::new("Alex Morgan");
        let a = g.node(NodeKind::Person, "Kai Nakamura", Some(10));
        let b = g.node(NodeKind::Person, "kai  nakamura", Some(20));
        assert_eq!(a, b);
        assert_eq!(g.nodes.len(), 1);
        // Both spellings retained for review.
        assert_eq!(g.aliases[&a].len(), 2);
    }

    #[test]
    fn same_name_different_kind_stays_separate() {
        // "Nova Atelier" is both a followed profile and a liked page in this export.
        let mut g = GraphBuilder::new("Alex Morgan");
        let p = g.node(NodeKind::Person, "Nova Atelier", None);
        let pg = g.node(NodeKind::Page, "Nova Atelier", None);
        assert_ne!(p, pg);
    }

    #[test]
    fn threads_sharing_a_title_stay_distinct() {
        // Unnamed group chats routinely share a display title; identity is the path.
        let mut g = GraphBuilder::new("Alex Morgan");
        let a = g.node_keyed(NodeKind::Thread, "inbox/chat_111", "Sunday Crew", None);
        let b = g.node_keyed(NodeKind::Thread, "inbox/chat_222", "Sunday Crew", None);
        assert_ne!(a, b);
        assert_eq!(g.label(a), "Sunday Crew");
        assert_eq!(g.label(b), "Sunday Crew");
    }

    #[test]
    fn first_and_last_seen_widen() {
        let mut g = GraphBuilder::new("Alex Morgan");
        let a = g.node(NodeKind::Person, "A", Some(100));
        g.node(NodeKind::Person, "A", Some(50));
        g.node(NodeKind::Person, "A", Some(200));
        assert_eq!(g.nodes[a as usize].first_seen, Some(50));
        assert_eq!(g.nodes[a as usize].last_seen, Some(200));
    }

    #[test]
    fn self_and_bots_are_flagged() {
        let mut g = GraphBuilder::new("Alex Morgan");
        let me = g.node(NodeKind::Person, "Alex Morgan", None);
        let bot = g.node(NodeKind::Person, "Meta AI", None);
        assert!(g.nodes[me as usize].is_self);
        assert!(g.nodes[bot as usize].is_bot);
        assert!(!g.nodes[me as usize].is_bot);
    }

    #[test]
    fn self_node_keeps_its_display_casing() {
        // `me()` is usually the first call to create the node, so it must not seed the
        // label from the case-folded matching key.
        let mut g = GraphBuilder::new("Alex Morgan");
        let me = g.me();
        assert_eq!(g.label(me), "Alex Morgan");
        assert_eq!(g.node(NodeKind::Person, "alex morgan", None), me);
    }

    #[test]
    fn edge_weights_accumulate_and_self_loops_are_dropped() {
        let mut g = GraphBuilder::new("Me");
        let a = g.node(NodeKind::Person, "A", None);
        let b = g.node(NodeKind::Person, "B", None);
        g.edge(a, b, EdgeKind::MessagedIn, 1.0, Some(10));
        g.edge(a, b, EdgeKind::MessagedIn, 2.0, Some(5));
        g.edge(a, a, EdgeKind::CommentedOn, 1.0, None);
        assert_eq!(g.edge_count(), 1);
        let e = g.edges().next().unwrap();
        assert_eq!(e.weight, 3.0);
        assert_eq!(e.first_ts, Some(5));
        assert_eq!(e.last_ts, Some(10));
    }

    #[test]
    fn co_participation_decays_with_thread_size() {
        let pair = co_participation_weight(2);
        let big = co_participation_weight(200);
        assert!(pair > big);
        assert!(big > 0.0);
    }
}
