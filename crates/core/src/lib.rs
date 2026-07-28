//! Shared types for reading a Facebook data export and building a knowledge graph from it.

pub mod model;
pub mod schema;
pub mod system;
pub mod text;
pub mod titles;

pub use model::{co_participation_weight, Edge, EdgeKind, GraphBuilder, Node, NodeId, NodeKind};
pub use system::{classify as classify_system, SystemKind, SystemMessage};
pub use text::{fix_mojibake, looks_mojibake, normalise_name};
pub use titles::{parse as parse_title, ParsedTitle};

/// Fallback label for the account owner.
///
/// The real name is read from `profile_information.json` at ingest time — see
/// `fbgraph-ingest`'s `sources::self_name`. This is only used when that file is absent
/// or unreadable, so the graph still has a coherent centre.
pub const DEFAULT_SELF_NAME: &str = "You";
