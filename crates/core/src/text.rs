//! Repair for Facebook's double-encoded UTF-8, plus name normalisation.

use serde::{Deserialize, Deserializer};
use std::borrow::Cow;

/// Facebook escapes each byte of a UTF-8 sequence as its own `\u00XX` codepoint, so
/// `’` (bytes E2 80 99) arrives as three chars U+00E2 U+0080 U+0099. If every char is
/// below U+0100 the string may be such a sequence: reinterpret the chars as bytes and
/// decode. Pure ASCII round-trips to itself, so it is left alone up front.
pub fn fix_mojibake(s: &str) -> Cow<'_, str> {
    if s.is_ascii() || !s.chars().all(|c| (c as u32) < 0x100) {
        return Cow::Borrowed(s);
    }
    let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
    match String::from_utf8(bytes) {
        // Only accept the reinterpretation if it actually changed something; a string of
        // genuine Latin-1 letters that happens to be valid UTF-8 as bytes is left as-is.
        Ok(fixed) if fixed != s => Cow::Owned(fixed),
        _ => Cow::Borrowed(s),
    }
}

/// Canonical form used to decide whether two name spellings are the same person:
/// mojibake-repaired, trimmed, with internal whitespace runs collapsed to one space.
/// Facebook emits stray double spaces (`"Alex Morgan  recommends ..."`).
pub fn normalise_name(s: &str) -> String {
    let fixed = fix_mojibake(s);
    let mut out = String::with_capacity(fixed.len());
    for word in fixed.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// `#[serde(deserialize_with = "de_fixed")]` — repairs a string as it is parsed, so no
/// call site can forget to.
pub fn de_fixed<'de, D>(d: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(d)?;
    Ok(fix_mojibake(&raw).into_owned())
}

/// Same, for `Option<String>`.
pub fn de_fixed_opt<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(d)?;
    Ok(raw.map(|s| fix_mojibake(&s).into_owned()))
}

/// True if a string still looks mojibake-damaged. Used by the ingest self-check.
pub fn looks_mojibake(s: &str) -> bool {
    const MARKERS: [&str; 5] = ["Ã", "â€", "ð\u{9f}", "Â ", "\u{c2}\u{a0}"];
    MARKERS.iter().any(|m| s.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_right_single_quote() {
        // As it appears in your_event_responses.json: "Priyaâs 21st".
        assert_eq!(fix_mojibake("Priya\u{e2}\u{80}\u{99}s 21st"), "Priya’s 21st");
    }

    #[test]
    fn repairs_four_byte_emoji() {
        // F0 9F 96 95 -> U+1F595. From a message body in the Weekend Crew thread.
        assert_eq!(fix_mojibake("\u{f0}\u{9f}\u{96}\u{95}"), "🖕");
        // F0 9F 98 86 -> U+1F606, from a message reaction.
        assert_eq!(fix_mojibake("\u{f0}\u{9f}\u{98}\u{86}"), "😆");
    }

    #[test]
    fn ascii_passes_through_untouched() {
        assert_eq!(fix_mojibake("Alex Morgan"), "Alex Morgan");
        assert!(matches!(fix_mojibake("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn already_decoded_text_is_left_alone() {
        // Real emoji are above U+00FF, so the fast path rejects them.
        assert_eq!(fix_mojibake("already 🖕 fine"), "already 🖕 fine");
    }

    #[test]
    fn lone_high_char_that_is_not_valid_utf8_is_left_alone() {
        // U+00E9 alone is not a valid UTF-8 lead byte sequence; must not be mangled.
        assert_eq!(fix_mojibake("caf\u{e9}"), "caf\u{e9}");
    }

    #[test]
    fn normalise_collapses_facebook_double_spaces() {
        assert_eq!(normalise_name("  Alex   Morgan "), "Alex Morgan");
    }

    #[test]
    fn normalise_repairs_before_collapsing() {
        assert_eq!(normalise_name("Priya\u{e2}\u{80}\u{99}s"), "Priya’s");
    }

    #[test]
    fn detects_damaged_text() {
        assert!(looks_mojibake("Priyaâ€™s"));
        assert!(!looks_mojibake("Priya’s"));
    }
}
