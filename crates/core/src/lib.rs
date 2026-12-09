//! Yul-Kern: plattformunabhängige Logik ohne GUI-Abhängigkeiten.
//!
//! Alles hier ist im Docker-Container (Linux) testbar; die Shell in `crates/app`
//! bindet es nur ein.

/// Seiten-Compiler (eigenes Crate, auch vom Servo-Prozess genutzt).
pub use yul_compiler as compiler;
pub mod ai;
pub mod category;
pub mod cookies;
pub mod dwell;
pub mod localai;
pub mod omnibox;
pub mod predict;
pub mod profile;
pub mod router;
pub mod search;
pub mod settings;
pub mod snapshot;
pub mod store;

pub use settings::{AiMode, Appearance, Settings};
pub use snapshot::Snapshot;
pub use store::{HistoryEntry, Store};
