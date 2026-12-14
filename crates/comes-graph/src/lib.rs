//! Pamięć grafowa COMES.
//!
//! Reszta systemu zna wyłącznie trait [`GraphStore`] (ADR-003). Domyślna
//! implementacja to [`SqliteGraph`]: `petgraph` w pamięci do odczytów,
//! SQLite jako trwałość. Własny silnik grafowy wystarczy podpiąć pod ten
//! sam trait.

mod activation;
mod model;
mod render;
mod sessions;
mod sqlite;
mod store;

pub use activation::{activate, activate_from, Activated, ActivationParams, Subgraph};
pub use model::{Edge, GraphDiff, GraphSnapshot, Node, NodeId, Space};
pub use render::render;
pub use sessions::{SessionInfo, SessionLog, SessionRecord};
pub use sqlite::{unix_now, SqliteGraph};
pub use store::{match_score, tokenize, GraphError, GraphStore, Result};
