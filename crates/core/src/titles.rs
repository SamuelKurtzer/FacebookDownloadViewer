//! Parsing the English sentences in `title` fields.
//!
//! Much of the person-to-person structure in the export exists nowhere else: a comment
//! record names its author, but the person commented *on* appears only inside
//! `"Alex Morgan commented on Dana Okonkwo's post."`. The patterns below were derived
//! from a census of every title in the export; `Unmatched` carries anything unrecognised
//! so ingest can report gaps rather than silently dropping edges.

use regex::Regex;
use std::sync::OnceLock;

/// What a title sentence asserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTitle {
    /// "X commented on Y's post." — `object` is post/photo/album/link/reel.
    CommentedOn {
        actor: String,
        target: String,
        object: String,
    },
    /// "X commented on his own post." / "X commented on a post."
    CommentedOnOwn {
        actor: String,
        object: String,
    },
    /// "X replied to Y's comment."
    RepliedTo {
        actor: String,
        target: String,
    },
    /// "X replied to his own comment." / "X replied to a comment."
    RepliedToOwn {
        actor: String,
    },
    /// "X wrote on Y's profile."
    WroteOnProfile {
        actor: String,
        target: String,
    },
    /// "X posted in <group>."
    PostedInGroup {
        actor: String,
        group: String,
    },
    /// "X updated the description of the group <group>."
    UpdatedGroup {
        actor: String,
        group: String,
    },
    /// "You became a member of <group>."
    JoinedGroup {
        group: String,
    },
    /// "You stopped being a member of <group>."
    LeftGroup {
        group: String,
    },
    /// "X posted something via <app>."
    PostedViaApp {
        actor: String,
        app: String,
    },
    /// "X recommends <page>."
    Recommends {
        actor: String,
        page: String,
    },
    /// "X updated his status."
    UpdatedStatus {
        actor: String,
    },
    /// "X added a new photo to Y's timeline."
    AddedMediaTo {
        actor: String,
        target: String,
    },
    /// "X was at <place>."
    WasAt {
        actor: String,
        place: String,
    },
    /// "X added a new photo." / "X added 23 photos and a video." / life events —
    /// self-directed activity with no second party.
    AddedOwnContent {
        actor: String,
    },
    Unmatched(String),
}

/// Object nouns seen after "commented on"; kept in one place so the two patterns agree.
const OBJECTS: &str = r"(post|photo|album|link|reel|video|story|note)";

struct Patterns {
    commented_on: Regex,
    commented_own: Regex,
    replied_to: Regex,
    replied_own: Regex,
    wrote_profile: Regex,
    posted_in: Regex,
    updated_group: Regex,
    joined: Regex,
    left: Regex,
    via_app: Regex,
    recommends: Regex,
    status: Regex,
    added_to: Regex,
    was_at: Regex,
    added_own: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| Patterns {
        // The name capture is greedy so that possessives inside names survive:
        // "Dana O'Brien's post" must yield "Dana O'Brien", not "Andrew O".
        commented_on: Regex::new(&format!(r"^(.+?) commented on (.+)'s {OBJECTS}\.?$")).unwrap(),
        commented_own: Regex::new(&format!(
            r"^(.+?) commented on (?:his|her|their) own {OBJECTS}\.?$|^(.+?) commented on an? {OBJECTS}\.?$"
        ))
        .unwrap(),
        replied_to: Regex::new(r"^(.+?) replied to (.+)'s comment\.?$").unwrap(),
        replied_own: Regex::new(
            r"^(.+?) replied to (?:(?:his|her|their) own|an?) comment\.?$",
        )
        .unwrap(),
        wrote_profile: Regex::new(r"^(.+?) wrote on (.+)'s (?:profile|timeline|wall)\.?$").unwrap(),
        // Group names contain prepositions ("Overheard at The University of Northbridge"),
        // so this must run to the end of the string.
        posted_in: Regex::new(r"^(.+?) posted in (.+?)\.?$").unwrap(),
        updated_group: Regex::new(r"^(.+?) updated the description of the group (.+?)\.?$").unwrap(),
        joined: Regex::new(r"^You became a member of (.+?)\.?$").unwrap(),
        left: Regex::new(r"^You stopped being a member of (.+?)\.?$").unwrap(),
        via_app: Regex::new(r"^(.+?) posted something via (.+?)\.?$").unwrap(),
        recommends: Regex::new(r"^(.+?)\s+recommends (.+?)\.?$").unwrap(),
        status: Regex::new(r"^(.+?) updated (?:his|her|their) status\.?$").unwrap(),
        // "added a new photo to Kai Nakamura's timeline."
        added_to: Regex::new(r"^(.+?) added .+? to (.+)'s (?:timeline|profile|wall)\.?$").unwrap(),
        // Check-in shorthand used by posts: "Alex Morgan was at Riverside Aquatic & Leisure Centre."
        was_at: Regex::new(r"^(.+?) was at (.+?)\.?$").unwrap(),
        // "added a new photo.", "added 23 photos and a video.", "added a life event ...".
        added_own: Regex::new(r"^(.+?) added (?:a |an |\d+ ).+$").unwrap(),
    })
}

/// Parse one title sentence. Order matters: the "own" variants must be tried before the
/// generic ones, which would otherwise capture "his own" as a person's name.
pub fn parse(title: &str) -> ParsedTitle {
    let t = title.trim();
    let p = patterns();

    if let Some(c) = p.commented_own.captures(t) {
        // The alternation puts the two branches in different capture slots.
        let (actor, object) = match (c.get(1), c.get(3)) {
            (Some(a), _) => (a.as_str(), c.get(2).map(|m| m.as_str()).unwrap_or("post")),
            (None, Some(a)) => (a.as_str(), c.get(4).map(|m| m.as_str()).unwrap_or("post")),
            _ => return ParsedTitle::Unmatched(t.to_string()),
        };
        return ParsedTitle::CommentedOnOwn { actor: actor.into(), object: object.into() };
    }
    if let Some(c) = p.commented_on.captures(t) {
        return ParsedTitle::CommentedOn {
            actor: c[1].into(),
            target: c[2].into(),
            object: c[3].into(),
        };
    }
    if let Some(c) = p.replied_own.captures(t) {
        return ParsedTitle::RepliedToOwn { actor: c[1].into() };
    }
    if let Some(c) = p.replied_to.captures(t) {
        return ParsedTitle::RepliedTo { actor: c[1].into(), target: c[2].into() };
    }
    if let Some(c) = p.wrote_profile.captures(t) {
        return ParsedTitle::WroteOnProfile { actor: c[1].into(), target: c[2].into() };
    }
    if let Some(c) = p.joined.captures(t) {
        return ParsedTitle::JoinedGroup { group: c[1].into() };
    }
    if let Some(c) = p.left.captures(t) {
        return ParsedTitle::LeftGroup { group: c[1].into() };
    }
    if let Some(c) = p.updated_group.captures(t) {
        return ParsedTitle::UpdatedGroup { actor: c[1].into(), group: c[2].into() };
    }
    if let Some(c) = p.status.captures(t) {
        return ParsedTitle::UpdatedStatus { actor: c[1].into() };
    }
    if let Some(c) = p.via_app.captures(t) {
        return ParsedTitle::PostedViaApp { actor: c[1].into(), app: c[2].into() };
    }
    if let Some(c) = p.posted_in.captures(t) {
        return ParsedTitle::PostedInGroup { actor: c[1].into(), group: c[2].into() };
    }
    if let Some(c) = p.recommends.captures(t) {
        return ParsedTitle::Recommends { actor: c[1].into(), page: c[2].into() };
    }
    // "added ... to Y's timeline" must be tried before the generic "added ..." catch-all,
    // which would otherwise swallow the target.
    if let Some(c) = p.added_to.captures(t) {
        return ParsedTitle::AddedMediaTo { actor: c[1].into(), target: c[2].into() };
    }
    if let Some(c) = p.was_at.captures(t) {
        return ParsedTitle::WasAt { actor: c[1].into(), place: c[2].into() };
    }
    if let Some(c) = p.added_own.captures(t) {
        return ParsedTitle::AddedOwnContent { actor: c[1].into() };
    }
    ParsedTitle::Unmatched(t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commented(t: &str) -> (String, String, String) {
        match parse(t) {
            ParsedTitle::CommentedOn { actor, target, object } => (actor, target, object),
            other => panic!("expected CommentedOn, got {other:?}"),
        }
    }

    #[test]
    fn parses_comment_on_post() {
        assert_eq!(
            commented("Alex Morgan commented on Dana Okonkwo's post."),
            ("Alex Morgan".into(), "Dana Okonkwo".into(), "post".into())
        );
    }

    #[test]
    fn keeps_apostrophes_inside_names() {
        // The greedy target capture must not stop at the apostrophe in O'Brien.
        assert_eq!(commented("Alex Morgan commented on Dana O'Brien's post.").1, "Dana O'Brien");
    }

    #[test]
    fn parses_other_object_nouns() {
        assert_eq!(commented("Alex Morgan commented on Priya Raman's photo.").2, "photo");
        assert_eq!(commented("Alex Morgan commented on Sam Morgan's album.").2, "album");
        assert_eq!(commented("Alex Morgan commented on Aleksander Nowakowski's link.").2, "link");
    }

    #[test]
    fn own_content_does_not_become_a_person() {
        assert_eq!(
            parse("Alex Morgan commented on his own post."),
            ParsedTitle::CommentedOnOwn { actor: "Alex Morgan".into(), object: "post".into() }
        );
        assert_eq!(
            parse("Alex Morgan commented on a link."),
            ParsedTitle::CommentedOnOwn { actor: "Alex Morgan".into(), object: "link".into() }
        );
    }

    #[test]
    fn parses_replies() {
        assert_eq!(
            parse("Alex Morgan replied to Lena Fischer's comment."),
            ParsedTitle::RepliedTo { actor: "Alex Morgan".into(), target: "Lena Fischer".into() }
        );
        assert_eq!(
            parse("Alex Morgan replied to a comment."),
            ParsedTitle::RepliedToOwn { actor: "Alex Morgan".into() }
        );
        assert_eq!(
            parse("Alex Morgan replied to his own comment."),
            ParsedTitle::RepliedToOwn { actor: "Alex Morgan".into() }
        );
    }

    #[test]
    fn group_names_may_contain_prepositions() {
        assert_eq!(
            parse("Alex Morgan posted in Overheard at The University of Northbridge."),
            ParsedTitle::PostedInGroup {
                actor: "Alex Morgan".into(),
                group: "Overheard at The University of Northbridge".into()
            }
        );
    }

    #[test]
    fn parses_membership() {
        assert_eq!(
            parse("You became a member of Bouldering (Holidays Week 2)."),
            ParsedTitle::JoinedGroup { group: "Bouldering (Holidays Week 2)".into() }
        );
        assert_eq!(
            parse("You stopped being a member of wgrp."),
            ParsedTitle::LeftGroup { group: "wgrp".into() }
        );
    }

    #[test]
    fn parses_app_posts_and_recommendations() {
        assert_eq!(
            parse("Alex Morgan posted something via 21 questions."),
            ParsedTitle::PostedViaApp { actor: "Alex Morgan".into(), app: "21 questions".into() }
        );
        // Facebook emits a double space before "recommends".
        assert_eq!(
            parse("Alex Morgan  recommends Northwind Telecom."),
            ParsedTitle::Recommends {
                actor: "Alex Morgan".into(),
                page: "Northwind Telecom".into()
            }
        );
    }

    #[test]
    fn parses_status_and_profile_writes() {
        assert_eq!(
            parse("Alex Morgan updated his status."),
            ParsedTitle::UpdatedStatus { actor: "Alex Morgan".into() }
        );
        assert_eq!(
            parse("Alex Morgan wrote on Ravi Patel's profile."),
            ParsedTitle::WroteOnProfile {
                actor: "Alex Morgan".into(),
                target: "Ravi Patel".into()
            }
        );
    }

    #[test]
    fn parses_added_media_and_checkins() {
        assert_eq!(
            parse("Alex Morgan added a new photo to Kai Nakamura's timeline."),
            ParsedTitle::AddedMediaTo {
                actor: "Alex Morgan".into(),
                target: "Kai Nakamura".into()
            }
        );
        assert_eq!(
            parse("Alex Morgan was at Riverside Aquatic & Leisure Centre."),
            ParsedTitle::WasAt {
                actor: "Alex Morgan".into(),
                place: "Riverside Aquatic & Leisure Centre".into()
            }
        );
    }

    #[test]
    fn own_media_additions_have_no_second_party() {
        // The generic "added ..." catch-all must not run before the "to Y's timeline"
        // pattern, or these would be indistinguishable.
        for t in [
            "Alex Morgan added a new photo.",
            "Alex Morgan added 23 photos and a video.",
            "Alex Morgan added 4 photos and 5 videos.",
            "Alex Morgan added a life event from June 2017: Started new job at Woolworths.",
        ] {
            assert_eq!(
                parse(t),
                ParsedTitle::AddedOwnContent { actor: "Alex Morgan".into() },
                "for {t}"
            );
        }
    }

    #[test]
    fn unknown_sentences_are_reported_not_dropped() {
        assert!(matches!(parse("Something entirely new happened"), ParsedTitle::Unmatched(_)));
    }
}
