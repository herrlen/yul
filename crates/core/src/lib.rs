//! Lenny-Kern: plattformunabhängige Logik ohne GUI-Abhängigkeiten.
//!
//! Alles hier ist im Docker-Container (Linux) testbar; die Shell in `crates/app`
//! bindet es nur ein.

pub mod compiler;
pub mod cookies;
pub mod omnibox;
pub mod router;
pub mod settings;
pub mod snapshot;
pub mod store;

pub use settings::{AiMode, Settings};
pub use snapshot::Snapshot;
pub use store::{HistoryEntry, Store};
