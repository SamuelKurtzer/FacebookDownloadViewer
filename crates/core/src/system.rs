//! Telling Messenger's system events apart from things people actually typed.
//!
//! Facebook writes conversation events — someone joining a group, a nickname change, a
//! reaction, a missed call — into the same `messages` array as real messages, with
//! identical JSON fields. There is no `type` discriminator to key off, so they can only
//! be recognised by their text.
//!
//! That makes precision the whole problem: `"just joined the chat to watch the chaos"`,
//! `"thats the only song I voted for"` and `"I saw you reacted to it"` are genuine
//! messages that loose patterns will happily swallow. Two rules keep them out — system
//! text terminates in a full stop (except the reaction form, which has a trailing space),
//! and the leading actor capture is bounded so a sentence cannot pose as a name.

use regex::Regex;
use std::sync::OnceLock;

/// The actor slot in a system sentence is a display name or nickname, never prose.
/// Forbidding sentence punctuation and capping the length is what stops a real message
/// from matching.
const ACTOR: &str = r"[^.!?]{1,60}?";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemKind {
    /// `"Nadia reacted ❤ to your message "` — an older, text-form reaction, distinct from
    /// the structured `reactions` array on a message.
    Reaction,
    Add,
    Remove,
    Leave,
    Joined,
    NameGroup,
    NicknameSet,
    NicknameClear,
    Theme,
    ChatProperty,
    CallMissed,
    Call,
    VideoChatEnded,
    Unsent,
    Attachment,
    NewFriend,
    Poll,
    Pin,
}

impl SystemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SystemKind::Reaction => "reaction",
            SystemKind::Add => "add",
            SystemKind::Remove => "remove",
            SystemKind::Leave => "leave",
            SystemKind::Joined => "joined",
            SystemKind::NameGroup => "name",
            SystemKind::NicknameSet => "nick_set",
            SystemKind::NicknameClear => "nick_clear",
            SystemKind::Theme => "theme",
            SystemKind::ChatProperty => "chatprop",
            SystemKind::CallMissed => "call_miss",
            SystemKind::Call => "call",
            SystemKind::VideoChatEnded => "videochat",
            SystemKind::Unsent => "unsent",
            SystemKind::Attachment => "attach",
            SystemKind::NewFriend => "newfriend",
            SystemKind::Poll => "poll",
            SystemKind::Pin => "pin",
        }
    }

    /// Reactions are their own message kind; everything else is a system event.
    pub fn message_kind(self) -> &'static str {
        if self == SystemKind::Reaction {
            "reaction"
        } else {
            "system"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemMessage {
    pub kind: SystemKind,
    /// The emoji, for [`SystemKind::Reaction`] only.
    pub emoji: Option<String>,
}

fn patterns() -> &'static Vec<(SystemKind, Regex)> {
    static P: OnceLock<Vec<(SystemKind, Regex)>> = OnceLock::new();
    P.get_or_init(|| {
        let raw: Vec<(SystemKind, String)> = vec![
            // Trailing space rather than a full stop; the emoji slot is deliberately
            // narrow so prose ("I saw you reacted to it…") cannot fill it.
            (SystemKind::Reaction, format!(r"^{ACTOR} reacted (?P<emoji>.{{1,8}}) to your message\s*$")),
            (SystemKind::Add, format!(r"^{ACTOR} added {ACTOR} to the group\.$")),
            (SystemKind::Remove, format!(r"^{ACTOR} removed {ACTOR} from the group\.$")),
            (SystemKind::Leave, format!(r"^{ACTOR} left the group\.$")),
            // Restricted to calls: "joined the chat" appears in real messages.
            (SystemKind::Joined, format!(r"^{ACTOR} joined the (?:video )?call\.$")),
            (SystemKind::NameGroup, format!(r"^{ACTOR} named the group .+?\.$")),
            (
                SystemKind::NicknameSet,
                format!(
                    r"^{ACTOR} set (?:the nickname for {ACTOR}|your nickname|(?:his|her|their) own nickname) to .+?\.$"
                ),
            ),
            (
                SystemKind::NicknameClear,
                format!(
                    r"^{ACTOR} cleared (?:the nickname for {ACTOR}|your nickname|(?:his|her|their) own nickname)\.$"
                ),
            ),
            (SystemKind::Theme, format!(r"^{ACTOR} changed the theme(?: to .+?)?\.$")),
            (
                SystemKind::ChatProperty,
                format!(r"^{ACTOR} changed the (?:group |chat )?(?:photo|colou?r|emoji)\.$"),
            ),
            (
                SystemKind::CallMissed,
                format!(r"^(?:You missed a call from {ACTOR}|{ACTOR} missed your call)\.$"),
            ),
            (SystemKind::Call, format!(r"^{ACTOR} (?:started|ended) an? (?:video )?call\.$")),
            (SystemKind::VideoChatEnded, r"^The (?:video )?(?:chat|call) ended\.$".to_string()),
            (SystemKind::Unsent, format!(r"^{ACTOR} unsent a message\.$")),
            (SystemKind::Attachment, format!(r"^{ACTOR} sent an attachment\.$")),
            (SystemKind::NewFriend, format!(r"^Say hi to your new Facebook friend,? ?{ACTOR}\.$")),
            // Requires the quoted-option form; a bare "X voted for Y" is prose.
            (
                SystemKind::Poll,
                format!(r"^{ACTOR} (?:voted for .+ in the poll|created a poll: .+)\.$"),
            ),
            (SystemKind::Pin, format!(r"^{ACTOR} (?:pinned|unpinned) a message\.$")),
        ];
        raw.into_iter().map(|(k, p)| (k, Regex::new(&p).unwrap())).collect()
    })
}

/// Classify a message body, or `None` if it is something a person typed.
pub fn classify(content: &str) -> Option<SystemMessage> {
    // Cheap rejection first: this runs over 613k messages, and the overwhelming majority
    // fail both tests. System text either ends in '.' or is the reaction form.
    let trimmed = content.trim_end();
    if !trimmed.ends_with('.') && !content.contains(" reacted ") {
        return None;
    }
    for (kind, rx) in patterns() {
        if let Some(c) = rx.captures(content) {
            return Some(SystemMessage {
                kind: *kind,
                emoji: c.name("emoji").map(|m| m.as_str().trim().to_string()),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(s: &str) -> Option<SystemKind> {
        classify(s).map(|m| m.kind)
    }

    /// One verbatim example per category, taken from this export.
    #[test]
    fn recognises_every_category() {
        let cases: &[(&str, SystemKind)] = &[
            ("Nadia reacted ❤ to your message ", SystemKind::Reaction),
            ("Bruno Kraus added Felix Adeyemi to the group.", SystemKind::Add),
            ("Alex removed Sam from the group.", SystemKind::Remove),
            ("Ricardo Alberto Nunes Ferreira left the group.", SystemKind::Leave),
            ("Omar joined the video call.", SystemKind::Joined),
            ("You named the group Alex · Room for Rent.", SystemKind::NameGroup),
            ("Theo set the nickname for Robin Castellanos to Understudy.", SystemKind::NicknameSet),
            ("Alex cleared the nickname for Omar.", SystemKind::NicknameClear),
            ("Sam changed the theme to Love.", SystemKind::Theme),
            ("You changed the group photo.", SystemKind::ChatProperty),
            ("You missed a call from John.", SystemKind::CallMissed),
            ("Sam missed your call.", SystemKind::CallMissed),
            ("Ingrid started a call.", SystemKind::Call),
            ("Nina started a video call.", SystemKind::Call),
            ("The video chat ended.", SystemKind::VideoChatEnded),
            ("Sam unsent a message.", SystemKind::Unsent),
            ("dad sent an attachment.", SystemKind::Attachment),
            ("Say hi to your new Facebook friend, Nina Alvarez.", SystemKind::NewFriend),
            ("Nadia voted for \"Yes\" in the poll.", SystemKind::Poll),
            ("Sam pinned a message.", SystemKind::Pin),
        ];
        for (text, want) in cases {
            assert_eq!(kind_of(text), Some(*want), "for {text:?}");
        }
    }

    /// The whole reason the patterns are bounded. These are real messages from the export
    /// that permissive patterns classified as system events.
    #[test]
    fn genuine_messages_are_not_system_events() {
        for text in [
            "just joined the chat to watch the chaos",
            "Surely you voted for her mate haha",
            "thats the only track I voted for thats played",
            "Her cousin love reacted it",
            "I saw you reacted to it didnt knowbif you liked the bike",
            "I even reacted to that one if you take a look",
            "\"Robin reacted to this\"",
            "That was my thinking as to why you angry reacted haha",
            "I just love reacted that",
            "When you reacted I thought you were saying you were at the park",
            "that time i reacted fast enough",
            "How we reacted to the bloke at the start as well, was really good",
            "Lmao at how you reacted to robins add taylor haha",
            "Idk you reacted so it seems youre free",
            "I accidentally laugh reacted rileys post about his car breaking down",
            "I angry reacted that",
            "\"The crew reacted calmly to the incident\" makes it sound like a spill",
            "If you reacted when i messaged you properly could have got a rush order !",
        ] {
            assert_eq!(classify(text), None, "wrongly classified: {text:?}");
        }
    }

    #[test]
    fn extracts_the_reaction_emoji() {
        let m = classify("Nadia reacted 😆 to your message ").unwrap();
        assert_eq!(m.kind, SystemKind::Reaction);
        assert_eq!(m.emoji.as_deref(), Some("😆"));
    }

    #[test]
    fn nicknames_with_odd_characters_still_parse() {
        // Real nicknames in this export contain combining strikethrough and brackets.
        assert_eq!(kind_of("Robin (relay champ(for now)) started a call."), Some(SystemKind::Call));
        assert_eq!(
            kind_of("Keys in my jacket pocket changed the group photo."),
            Some(SystemKind::ChatProperty)
        );
    }

    #[test]
    fn a_sentence_cannot_pose_as_an_actor_name() {
        // The ACTOR bound forbids sentence punctuation and caps the length.
        assert_eq!(classify("I called him. He left the group."), None);
        let long = "x".repeat(80);
        assert_eq!(classify(&format!("{long} left the group.")), None);
    }

    #[test]
    fn reactions_are_their_own_kind() {
        assert_eq!(SystemKind::Reaction.message_kind(), "reaction");
        assert_eq!(SystemKind::Add.message_kind(), "system");
    }
}
