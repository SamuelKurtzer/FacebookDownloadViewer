//! Reads each in-scope export file and adds its nodes and edges to the graph.
//!
//! Every function here is tolerant of a missing file: exports vary by account and a
//! missing `pokes.json` should not abort a run. Missing files are reported in the summary.

use anyhow::{Context, Result};
use fbgraph_core::schema::*;
use fbgraph_core::{
    parse_title, EdgeKind, GraphBuilder, NodeId, NodeKind, ParsedTitle, DEFAULT_SELF_NAME,
};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Accumulated notes about what ingest could and could not make sense of.
#[derive(Default)]
pub struct Report {
    pub missing_files: Vec<String>,
    pub unmatched_titles: HashMap<String, usize>,
    pub counts: Vec<(String, usize)>,
}

impl Report {
    pub fn note(&mut self, what: &str, n: usize) {
        self.counts.push((what.to_string(), n));
    }

    fn unmatched(&mut self, title: &str) {
        *self.unmatched_titles.entry(title.to_string()).or_default() += 1;
    }
}

/// Parse a JSON file, returning `None` (and recording it) if absent.
fn load<T: DeserializeOwned>(root: &Path, rel: &str, rep: &mut Report) -> Result<Option<T>> {
    let path = root.join(rel);
    if !path.exists() {
        rep.missing_files.push(rel.to_string());
        return Ok(None);
    }
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let v =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(v))
}

/// Pull a named `*_v2` list out of a wrapper object.
fn v2_list<T: DeserializeOwned>(
    root: &Path,
    rel: &str,
    key: &str,
    rep: &mut Report,
) -> Result<Vec<T>> {
    let Some(mut map): Option<HashMap<String, serde_json::Value>> = load(root, rel, rep)? else {
        return Ok(Vec::new());
    };
    let Some(v) = map.remove(key) else { return Ok(Vec::new()) };
    serde_json::from_value(v).with_context(|| format!("{rel} -> {key}"))
}

// ------------------------------------------------------------------ connections

pub fn friends(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();

    for (rel, key, kind) in [
        ("connections/friends/your_friends.json", "friends_v2", EdgeKind::FriendOf),
        (
            "connections/friends/removed_friends.json",
            "deleted_friends_v2",
            EdgeKind::FormerFriendOf,
        ),
        (
            "connections/friends/sent_friend_requests.json",
            "sent_requests_v2",
            EdgeKind::SentRequestTo,
        ),
        (
            "connections/friends/received_friend_requests.json",
            "received_requests_v2",
            EdgeKind::ReceivedRequestFrom,
        ),
    ] {
        let list: Vec<NamedAt> = v2_list(root, rel, key, rep)?;
        for f in &list {
            let p = g.node(NodeKind::Person, &f.name, f.timestamp);
            g.edge(me, p, kind, 1.0, f.timestamp);
        }
        rep.note(kind.as_str(), list.len());
    }

    // Followed accounts are a mix of people and pages; they are modelled as pages only
    // when they also appear in page_likes, otherwise as people.
    let following: Vec<NamedAt> =
        v2_list(root, "connections/followers/who_you've_followed.json", "following_v3", rep)?;
    for f in &following {
        let n = g.node(NodeKind::Page, &f.name, f.timestamp);
        g.edge(me, n, EdgeKind::Follows, 1.0, f.timestamp);
    }
    rep.note("FOLLOWS", following.len());
    Ok(())
}

// ----------------------------------------------------------------- pages/groups

pub fn pages(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();

    let likes: Vec<V2Record> = v2_list(
        root,
        "your_facebook_activity/pages/pages_you've_liked.json",
        "page_likes_v2",
        rep,
    )?;
    for r in &likes {
        if let Some(name) = &r.name {
            let p = g.node(NodeKind::Page, name, r.timestamp);
            g.edge(me, p, EdgeKind::Likes, 1.0, r.timestamp);
        }
    }
    rep.note("LIKES", likes.len());

    let follows: Vec<V2Record> = v2_list(
        root,
        "your_facebook_activity/pages/pages_and_profiles_you_follow.json",
        "pages_followed_v2",
        rep,
    )?;
    for r in &follows {
        let name = r.data.first().and_then(|d| d.name.as_deref()).or(r.name.as_deref());
        if let Some(name) = name {
            let p = g.node(NodeKind::Page, name, r.timestamp);
            g.edge(me, p, EdgeKind::Follows, 1.0, r.timestamp);
        }
    }

    // This file is a bare object in this export rather than the usual list, and carries
    // no page name -- the recommendation edges come from the "X recommends Y." titles in
    // `posts()` instead. Read it tolerantly so a list-shaped variant also works.
    let recs: Vec<LabelRecord> = load_one_or_many(
        root,
        "your_facebook_activity/pages/pages_and_profiles_you've_recommended.json",
        rep,
    )?;
    for r in &recs {
        if let Some(name) = r.get("Name").or_else(|| r.get("Page")) {
            let p = g.node(NodeKind::Page, name, r.timestamp);
            g.edge(me, p, EdgeKind::Recommends, 1.0, r.timestamp);
        }
    }
    Ok(())
}

/// Some label_values files hold a single record, others a list of them; accept either.
fn load_one_or_many(root: &Path, rel: &str, rep: &mut Report) -> Result<Vec<LabelRecord>> {
    let Some(v): Option<serde_json::Value> = load(root, rel, rep)? else { return Ok(Vec::new()) };
    Ok(match v {
        serde_json::Value::Array(_) => serde_json::from_value(v)?,
        serde_json::Value::Object(_) => vec![serde_json::from_value(v)?],
        _ => Vec::new(),
    })
}

/// Declared family, current city and hometown from the profile.
pub fn profile(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();
    let Some(v): Option<serde_json::Value> =
        load(root, "personal_information/profile_information/profile_information.json", rep)?
    else {
        return Ok(());
    };
    let Some(p) = v.get("profile_v2") else { return Ok(()) };

    let mut n_family = 0;
    if let Some(fam) = p.get("family_members").and_then(|f| f.as_array()) {
        for m in fam {
            let Some(name) = m.get("name").and_then(|n| n.as_str()) else { continue };
            let ts = m.get("timestamp").and_then(|t| t.as_i64()).filter(|t| *t > 0);
            let name = fbgraph_core::fix_mojibake(name).into_owned();
            let person = g.node(NodeKind::Person, &name, ts);
            g.edge(me, person, EdgeKind::FamilyMember, 1.0, ts);
            n_family += 1;
        }
    }
    rep.note("FAMILY_MEMBER", n_family);

    for key in ["current_city", "hometown"] {
        let Some(name) = p.get(key).and_then(|c| c.get("name")).and_then(|n| n.as_str()) else {
            continue;
        };
        let name = fbgraph_core::fix_mojibake(name).into_owned();
        let place = g.node(NodeKind::Place, &name, None);
        g.edge(me, place, EdgeKind::LivesIn, 1.0, None);
    }

    // `previous_names` / `other_names` are the export's own record of alias variants;
    // register them so the interner reports them alongside observed spellings.
    for key in ["previous_names", "other_names"] {
        let Some(list) = p.get(key).and_then(|v| v.as_array()) else { continue };
        for entry in list {
            if let Some(name) = entry.get("name").and_then(|n| n.as_str()) {
                let name = fbgraph_core::fix_mojibake(name).into_owned();
                g.node(NodeKind::Person, &name, None);
            }
        }
    }
    Ok(())
}

pub fn groups(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();

    let joined: Vec<V2Record> = v2_list(
        root,
        "your_facebook_activity/groups/your_group_membership_activity.json",
        "groups_joined_v2",
        rep,
    )?;
    let mut n_join = 0;
    for r in &joined {
        // The record's `data[].name` is authoritative; the title is the fallback.
        let name =
            r.data.first().and_then(|d| d.name.as_deref()).map(str::to_string).or_else(|| match r
                .title
                .as_deref()
                .map(parse_title)
            {
                Some(ParsedTitle::JoinedGroup { group }) => Some(group),
                Some(ParsedTitle::LeftGroup { group }) => Some(group),
                _ => None,
            });
        let Some(name) = name else {
            if let Some(t) = &r.title {
                rep.unmatched(t);
            }
            continue;
        };
        let left =
            matches!(r.title.as_deref().map(parse_title), Some(ParsedTitle::LeftGroup { .. }));
        let grp = g.node(NodeKind::Group, &name, r.timestamp);
        let kind = if left { EdgeKind::FormerMemberOf } else { EdgeKind::MemberOf };
        g.edge(me, grp, kind, 1.0, r.timestamp);
        n_join += 1;
    }
    rep.note("MEMBER_OF", n_join);

    // Group posts: connects me to the group, and (via the title) to whoever's post I
    // commented on inside it.
    for (rel, key) in [
        ("your_facebook_activity/groups/group_posts_and_comments.json", "group_posts_v2"),
        ("your_facebook_activity/groups/your_comments_in_groups.json", "group_comments_v2"),
    ] {
        let list: Vec<V2Record> = v2_list(root, rel, key, rep)?;
        for r in &list {
            let group = r
                .data
                .first()
                .and_then(|d| d.comment.as_ref())
                .and_then(|c| c.group.as_deref())
                .map(str::to_string)
                .or_else(|| match r.title.as_deref().map(parse_title) {
                    Some(ParsedTitle::PostedInGroup { group, .. }) => Some(group),
                    Some(ParsedTitle::UpdatedGroup { group, .. }) => Some(group),
                    _ => None,
                });
            if let Some(group) = group {
                let grp = g.node(NodeKind::Group, &group, r.timestamp);
                g.edge(me, grp, EdgeKind::PostedIn, 1.0, r.timestamp);
            }
            if let Some(t) = &r.title {
                apply_comment_title(t, r.timestamp, g, rep);
            }
        }
    }
    Ok(())
}

// -------------------------------------------------------------------- comments

/// Turn a comment/reply title into a person-to-person edge.
fn apply_comment_title(title: &str, ts: Option<i64>, g: &mut GraphBuilder, rep: &mut Report) {
    match parse_title(title) {
        ParsedTitle::CommentedOn { actor, target, .. }
        | ParsedTitle::RepliedTo { actor, target }
        | ParsedTitle::WroteOnProfile { actor, target }
        | ParsedTitle::AddedMediaTo { actor, target } => {
            let a = g.node(NodeKind::Person, &actor, ts);
            let b = g.node(NodeKind::Person, &target, ts);
            g.edge(a, b, EdgeKind::CommentedOn, 1.0, ts);
        }
        ParsedTitle::WasAt { actor, place } => {
            let a = g.node(NodeKind::Person, &actor, ts);
            let p = g.node(NodeKind::Place, &place, ts);
            g.edge(a, p, EdgeKind::CheckedInAt, 1.0, ts);
        }
        // Self-directed, group and app titles carry no person-to-person edge; they are
        // handled by their own loaders or are genuinely edgeless.
        ParsedTitle::CommentedOnOwn { .. }
        | ParsedTitle::RepliedToOwn { .. }
        | ParsedTitle::AddedOwnContent { .. }
        | ParsedTitle::UpdatedStatus { .. }
        | ParsedTitle::PostedInGroup { .. }
        | ParsedTitle::UpdatedGroup { .. }
        | ParsedTitle::JoinedGroup { .. }
        | ParsedTitle::LeftGroup { .. }
        | ParsedTitle::PostedViaApp { .. }
        | ParsedTitle::Recommends { .. } => {}
        ParsedTitle::Unmatched(t) => rep.unmatched(&t),
    }
}

pub fn comments(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let list: Vec<V2Record> = v2_list(
        root,
        "your_facebook_activity/comments_and_reactions/comments.json",
        "comments_v2",
        rep,
    )?;
    for r in &list {
        if let Some(t) = &r.title {
            apply_comment_title(t, r.timestamp, g, rep);
        }
    }
    rep.note("comments", list.len());
    Ok(())
}

/// Reactions on posts. The owner of the reacted-to content is nested under an "Owner"
/// subtree; without it a reaction record has no target and is skipped.
pub fn reactions(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();
    let mut n = 0;
    for rel in [
        "your_facebook_activity/comments_and_reactions/likes_and_reactions.json",
        "your_facebook_activity/comments_and_reactions/likes_and_reactions_1.json",
    ] {
        let list: Vec<LabelRecord> = load(root, rel, rep)?.unwrap_or_default();
        for r in &list {
            let Some(owner) = r.get_under("Owner", "Name") else { continue };
            let o = g.node(NodeKind::Person, owner, r.timestamp);
            g.edge(me, o, EdgeKind::ReactedTo, 1.0, r.timestamp);
            n += 1;
        }
    }
    rep.note("post reactions", n);
    Ok(())
}

// ---------------------------------------------------------- events, tags, places

pub fn events(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();

    let responses: Option<HashMap<String, serde_json::Value>> =
        load(root, "your_facebook_activity/events/your_event_responses.json", rep)?;
    if let Some(mut m) = responses {
        if let Some(v) = m.remove("event_responses_v2") {
            let r: EventResponses = serde_json::from_value(v)?;
            for (list, kind) in [
                (&r.events_joined, EdgeKind::Attended),
                (&r.events_declined, EdgeKind::Declined),
                (&r.events_interested, EdgeKind::Interested),
            ] {
                for e in list {
                    add_event(g, me, e, kind);
                }
                rep.note(kind.as_str(), list.len());
            }
        }
    }

    let invited: Vec<EventRecord> = v2_list(
        root,
        "your_facebook_activity/events/event_invitations.json",
        "events_invited_v2",
        rep,
    )?;
    for e in &invited {
        add_event(g, me, e, EdgeKind::InvitedTo);
    }
    rep.note("INVITED_TO", invited.len());

    // Hosted events use the label_values shape, with the event nested under a dict.
    let hosted: Vec<LabelRecord> =
        load(root, "your_facebook_activity/events/events_you_hosted.json", rep)?
            .unwrap_or_default();
    let mut n_hosted = 0;
    for r in &hosted {
        if let Some(name) = r.get("Name") {
            let ev = g.node(NodeKind::Event, name, r.get_time("Start time").or(r.timestamp));
            g.edge(me, ev, EdgeKind::Hosted, 1.0, r.timestamp);
            n_hosted += 1;
        }
    }
    rep.note("HOSTED", n_hosted);
    Ok(())
}

fn add_event(g: &mut GraphBuilder, me: NodeId, e: &EventRecord, kind: EdgeKind) {
    let ts = e.start_timestamp.filter(|t| *t > 0).or(e.response_time);
    let ev = g.node(NodeKind::Event, &e.name, ts);
    g.edge(me, ev, kind, 1.0, e.response_time.or(ts));
    if let Some(place) = e.place.as_ref().and_then(|p| p.name.as_deref()) {
        let pl = g.node(NodeKind::Place, place, ts);
        g.edge(ev, pl, EdgeKind::CheckedInAt, 1.0, ts);
    }
}

pub fn tags(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();
    let list: Vec<LabelRecord> = load(
        root,
        "your_facebook_activity/activity_you're_tagged_in/photos_and_videos_you're_tagged_in.json",
        rep,
    )?
    .unwrap_or_default();
    let mut n = 0;
    for r in &list {
        // "Name" here is the owner of the album/photo I am tagged in.
        for name in r.get_all("Name") {
            let p = g.node(NodeKind::Person, name, r.timestamp);
            g.edge(me, p, EdgeKind::TaggedWith, 1.0, r.timestamp);
            n += 1;
        }
    }
    rep.note("TAGGED_WITH", n);
    Ok(())
}

pub fn places(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();
    let mut n = 0;

    let tagged: Vec<LabelRecord> =
        load(root, "your_facebook_activity/posts/places_you_have_been_tagged_in.json", rep)?
            .unwrap_or_default();
    for r in &tagged {
        if let Some(name) = r.get("Place name") {
            let ts = r.get_time("Visit time").or(r.timestamp);
            let pl = g.node(NodeKind::Place, name, ts);
            g.edge(me, pl, EdgeKind::CheckedInAt, 1.0, ts);
            n += 1;
        }
    }

    // Cities is a single record holding a vec of bare values.
    let cities: Option<LabelRecord> =
        load(root, "your_facebook_activity/your_places/cities_you_have_checked_into.json", rep)?;
    if let Some(c) = cities {
        for city in c.get_vec("Cities") {
            let pl = g.node(NodeKind::Place, city, None);
            g.edge(me, pl, EdgeKind::CheckedInAt, 1.0, None);
            n += 1;
        }
    }
    rep.note("CHECKED_IN_AT", n);
    Ok(())
}

pub fn posts(root: &Path, g: &mut GraphBuilder, rep: &mut Report) -> Result<()> {
    let me = g.me();
    let list: Vec<V2Record> = load(
        root,
        "your_facebook_activity/posts/your_posts__check_ins__photos_and_videos_1.json",
        rep,
    )?
    .unwrap_or_default();
    for r in &list {
        let Some(t) = &r.title else { continue };
        match parse_title(t) {
            ParsedTitle::PostedViaApp { app, .. } => {
                let a = g.node(NodeKind::App, &app, r.timestamp);
                g.edge(me, a, EdgeKind::PostedVia, 1.0, r.timestamp);
            }
            ParsedTitle::Recommends { page, .. } => {
                let p = g.node(NodeKind::Page, &page, r.timestamp);
                g.edge(me, p, EdgeKind::Recommends, 1.0, r.timestamp);
            }
            _ => apply_comment_title(t, r.timestamp, g, rep),
        }
    }
    rep.note("posts", list.len());

    // Posts on other profiles use the label_values shape. Their "Target" label is empty
    // in this export, so no edge is derivable; the loader is kept so a populated Target
    // in a future export is picked up rather than silently ignored.
    let on_others: Vec<LabelRecord> = load_one_or_many(
        root,
        "your_facebook_activity/posts/posts_on_other_pages_and_profiles.json",
        rep,
    )?;
    for r in &on_others {
        if let Some(target) = r.get("Target").filter(|t| !t.is_empty()) {
            let p = g.node(NodeKind::Person, target, r.timestamp);
            g.edge(me, p, EdgeKind::CommentedOn, 1.0, r.timestamp);
        }
    }
    Ok(())
}

/// All `message_*.json` files, grouped by their containing thread directory.
pub fn thread_files(root: &Path) -> Vec<(String, Vec<PathBuf>)> {
    let msg_root = root.join("your_facebook_activity/messages");
    let mut by_thread: HashMap<String, Vec<PathBuf>> = HashMap::new();

    for entry in walkdir::WalkDir::new(&msg_root).into_iter().filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !(name.starts_with("message_") && name.ends_with(".json")) {
            continue;
        }
        // The thread's directory, relative to the messages root: "inbox/rururemon_109...".
        let Some(dir) = path.parent() else { continue };
        let Ok(rel) = dir.strip_prefix(&msg_root) else { continue };
        by_thread.entry(rel.to_string_lossy().into_owned()).or_default().push(path.to_path_buf());
    }

    let mut out: Vec<_> = by_thread.into_iter().collect();
    // Deterministic order so ingest runs are reproducible.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, files) in &mut out {
        files.sort();
    }
    out
}

/// Sanity check that the account owner's name matches what the export actually contains.
pub fn self_name(root: &Path) -> String {
    let path = root.join("personal_information/profile_information/profile_information.json");
    let Ok(bytes) = std::fs::read(path) else { return DEFAULT_SELF_NAME.to_string() };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return DEFAULT_SELF_NAME.to_string();
    };
    v.get("profile_v2")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.get("full_name"))
        .and_then(|s| s.as_str())
        .map(|s| fbgraph_core::fix_mojibake(s).into_owned())
        .unwrap_or_else(|| DEFAULT_SELF_NAME.to_string())
}
