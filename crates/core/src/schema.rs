//! Deserialisation for the two competing shapes Facebook uses across the export.
//!
//! 1. *v2 wrappers* — `{"friends_v2": [{name, timestamp}]}`, `{"groups_joined_v2": [...]}`.
//!    A named key holding a list of records, each with `timestamp`, an optional `data`
//!    payload and an English `title` sentence.
//! 2. *label_values bags* — `[{timestamp, media, label_values: [...], fbid}]`, a recursive
//!    key/value tree used by reactions, tags, hosted events and check-ins.
//!
//! Rather than a bespoke struct per file, the bag is modelled once and queried by label.

use crate::text::de_fixed_opt;
use serde::Deserialize;

// ---------------------------------------------------------------- v2 wrappers

/// A record inside a `*_v2` list. Every field is optional because the same shape is
/// reused for friends, groups, pages and posts, and each populates a different subset.
#[derive(Debug, Deserialize, Default)]
pub struct V2Record {
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub name: Option<String>,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub title: Option<String>,
    #[serde(default)]
    pub data: Vec<V2Data>,
    #[serde(default)]
    pub attachments: Vec<serde_json::Value>,
    /// Present on page likes.
    #[serde(default)]
    pub url: Option<String>,
}

/// The `data` array holds heterogeneous, frequently empty, objects.
#[derive(Debug, Deserialize, Default)]
pub struct V2Data {
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub post: Option<String>,
    #[serde(default)]
    pub comment: Option<CommentBody>,
}

#[derive(Debug, Deserialize)]
pub struct CommentBody {
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub comment: Option<String>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub author: Option<String>,
    /// Only present in `your_comments_in_groups.json`.
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub group: Option<String>,
}

/// Named-timestamp pair, the simplest v2 record: friends, requests, follows.
#[derive(Debug, Deserialize)]
pub struct NamedAt {
    #[serde(deserialize_with = "crate::text::de_fixed")]
    pub name: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
}

/// An event as it appears in `your_event_responses.json` / `event_invitations.json`.
#[derive(Debug, Deserialize)]
pub struct EventRecord {
    #[serde(deserialize_with = "crate::text::de_fixed")]
    pub name: String,
    #[serde(default)]
    pub start_timestamp: Option<i64>,
    #[serde(default)]
    pub end_timestamp: Option<i64>,
    #[serde(default)]
    pub response_time: Option<i64>,
    #[serde(default)]
    pub place: Option<PlaceRef>,
}

#[derive(Debug, Deserialize)]
pub struct PlaceRef {
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct EventResponses {
    #[serde(default)]
    pub events_joined: Vec<EventRecord>,
    #[serde(default)]
    pub events_declined: Vec<EventRecord>,
    #[serde(default)]
    pub events_interested: Vec<EventRecord>,
}

// ----------------------------------------------------------- label_values bag

/// One entry in a `label_values` tree. Entries carry a scalar (`value`,
/// `timestamp_value`), a nested tree (`dict`, `vec`), or both, and the label may live on
/// the entry or on its parent's `title`.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct LabelValue {
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub label: Option<String>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub value: Option<String>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub title: Option<String>,
    #[serde(default)]
    pub href: Option<String>,
    #[serde(default)]
    pub timestamp_value: Option<i64>,
    #[serde(default)]
    pub dict: Vec<LabelValue>,
    #[serde(default)]
    pub vec: Vec<LabelValue>,
}

/// A top-level record in a label_values file.
#[derive(Debug, Deserialize, Default)]
pub struct LabelRecord {
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub label_values: Vec<LabelValue>,
    #[serde(default)]
    pub fbid: Option<String>,
    #[serde(default)]
    pub media: Vec<serde_json::Value>,
}

impl LabelRecord {
    /// First string value carrying `label`, searched depth-first through nested
    /// `dict`/`vec` trees. Reactions bury the content owner's name two levels deep under
    /// a `title: "Owner"` node, so a shallow scan is not enough.
    pub fn get(&self, label: &str) -> Option<&str> {
        find_label(&self.label_values, label).and_then(|lv| lv.value.as_deref())
    }

    /// Every string value carrying `label`, in document order.
    pub fn get_all(&self, label: &str) -> Vec<&str> {
        let mut out = Vec::new();
        collect_label(&self.label_values, label, &mut out);
        out
    }

    /// Timestamp carried as `timestamp_value` on a labelled entry (check-in visit times,
    /// hosted-event start times) rather than the record's own `timestamp`.
    pub fn get_time(&self, label: &str) -> Option<i64> {
        find_label(&self.label_values, label).and_then(|lv| lv.timestamp_value)
    }

    /// Values nested under a subtree whose `title` (or `label`) matches `title`. Used to
    /// pull the `Owner` block out of a reaction record.
    pub fn get_under(&self, title: &str, label: &str) -> Option<&str> {
        let subtree = find_titled(&self.label_values, title)?;
        let mut out = Vec::new();
        collect_label(subtree.dict.as_slice(), label, &mut out);
        if out.is_empty() {
            collect_label(subtree.vec.as_slice(), label, &mut out);
        }
        out.first().copied()
    }

    /// All bare `value` strings under a labelled `vec` — the shape used by
    /// `cities_you_have_checked_into.json`.
    pub fn get_vec(&self, label: &str) -> Vec<&str> {
        find_label(&self.label_values, label)
            .map(|lv| lv.vec.iter().filter_map(|e| e.value.as_deref()).collect())
            .unwrap_or_default()
    }
}

fn find_label<'a>(entries: &'a [LabelValue], label: &str) -> Option<&'a LabelValue> {
    for e in entries {
        if e.label.as_deref() == Some(label)
            && (e.value.is_some() || e.timestamp_value.is_some() || !e.vec.is_empty())
        {
            return Some(e);
        }
        if let Some(found) = find_label(&e.dict, label).or_else(|| find_label(&e.vec, label)) {
            return Some(found);
        }
    }
    None
}

fn find_titled<'a>(entries: &'a [LabelValue], title: &str) -> Option<&'a LabelValue> {
    for e in entries {
        if e.title.as_deref() == Some(title) || e.label.as_deref() == Some(title) {
            return Some(e);
        }
        if let Some(found) = find_titled(&e.dict, title).or_else(|| find_titled(&e.vec, title)) {
            return Some(found);
        }
    }
    None
}

fn collect_label<'a>(entries: &'a [LabelValue], label: &str, out: &mut Vec<&'a str>) {
    for e in entries {
        if e.label.as_deref() == Some(label) {
            if let Some(v) = e.value.as_deref() {
                out.push(v);
            }
        }
        collect_label(&e.dict, label, out);
        collect_label(&e.vec, label, out);
    }
}

// ------------------------------------------------------------------- messages

/// A single `message_N.json` file. Threads split across several files are merged by
/// `thread_path` during ingest.
#[derive(Debug, Deserialize)]
pub struct MessageFile {
    #[serde(default)]
    pub participants: Vec<Participant>,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub title: Option<String>,
    #[serde(default)]
    pub thread_path: Option<String>,
    #[serde(default)]
    pub is_still_participant: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct Participant {
    #[serde(deserialize_with = "crate::text::de_fixed")]
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Message {
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub sender_name: Option<String>,
    #[serde(default)]
    pub timestamp_ms: Option<i64>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub content: Option<String>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub photos: Vec<MediaRef>,
    #[serde(default)]
    pub videos: Vec<MediaRef>,
    #[serde(default)]
    pub audio_files: Vec<MediaRef>,
    #[serde(default)]
    pub gifs: Vec<MediaRef>,
    #[serde(default)]
    pub files: Vec<MediaRef>,
}

impl Message {
    pub fn media_count(&self) -> usize {
        self.photos.len()
            + self.videos.len()
            + self.audio_files.len()
            + self.gifs.len()
            + self.files.len()
    }

    pub fn media(&self) -> impl Iterator<Item = &MediaRef> {
        self.photos
            .iter()
            .chain(&self.videos)
            .chain(&self.audio_files)
            .chain(&self.gifs)
            .chain(&self.files)
    }
}

#[derive(Debug, Deserialize)]
pub struct Reaction {
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub reaction: Option<String>,
    #[serde(default, deserialize_with = "de_fixed_opt")]
    pub actor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MediaRef {
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub creation_timestamp: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_owner_name_nested_two_levels_deep() {
        // Verbatim shape from likes_and_reactions.json.
        let json = r#"{
          "timestamp": 1784375032,
          "media": [],
          "label_values": [
            {"label": "Reaction", "value": "Haha"},
            {"label": "URL", "value": "https://example.com", "href": "https://example.com"},
            {"dict": [{"dict": [{"label": "Name", "value": "Lena Fischer"}], "title": ""}],
             "title": "Owner"}
          ],
          "fbid": "1012195354947785"
        }"#;
        let rec: LabelRecord = serde_json::from_str(json).unwrap();
        assert_eq!(rec.get("Reaction"), Some("Haha"));
        assert_eq!(rec.get_under("Owner", "Name"), Some("Lena Fischer"));
    }

    #[test]
    fn reads_tagged_photo_name() {
        let json = r#"{"timestamp": 1618625972, "media": [], "label_values": [
            {"label": "URL", "value": "https://example.com"},
            {"label": "Name", "value": "Nadia O'Brien Hale"}], "fbid": "37"}"#;
        let rec: LabelRecord = serde_json::from_str(json).unwrap();
        assert_eq!(rec.get("Name"), Some("Nadia O'Brien Hale"));
    }

    #[test]
    fn reads_vec_of_cities() {
        let json = r#"{"media": [], "label_values": [{"label": "Cities", "vec": [
            {"value": "Elmwood Park"}, {"value": "Northbridge, Riverina"}]}],
            "fbid": "1"}"#;
        let rec: LabelRecord = serde_json::from_str(json).unwrap();
        assert_eq!(rec.get_vec("Cities"), vec!["Elmwood Park", "Northbridge, Riverina"]);
    }

    #[test]
    fn message_repairs_mojibake_content() {
        // The `content` below holds four literal codepoints U+00F0 U+009F U+0096 U+0095 --
        // the UTF-8 bytes of a single 🖕, each escaped separately by Facebook. They render
        // as mojibake in an editor; that is the point of the test.
        let json = r#"{"participants": [{"name": "A"}], "messages": [
            {"sender_name": "Kai Nakamura", "timestamp_ms": 1784955490347,
             "content": "ð"}], "title": "t"}"#;
        let f: MessageFile = serde_json::from_str(json).unwrap();
        assert_eq!(f.messages[0].content.as_deref(), Some("🖕"));
    }

    #[test]
    fn missing_optional_fields_do_not_break_parsing() {
        // Many comment records carry only a timestamp and a title.
        let rec: V2Record =
            serde_json::from_str(r#"{"timestamp": 1289621096, "title": "x commented."}"#).unwrap();
        assert!(rec.data.is_empty());
        assert_eq!(rec.timestamp, Some(1289621096));
    }
}
