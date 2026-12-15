//! Combo-recognition layer for cEDH difficulty.
//!
//! - `line.rs` — pure types (`ComboLine`, `ComboPiece`, `ComboReachability`, ...)
//! - `detection.rs` — `ComboDetector` trait + structural impl over `GameState`
//! - `registry.rs` — hand-authored `ComboRegistry`
//!
//! `ComboLinePolicy` (in `policies/combo_line.rs`) wires this layer into the
//! existing planner via `TacticalPolicy::activation()` keyed on
//! `DeckFeatures::effective_bracket_tier`.
//!
//! Beside it, for any deck:
//!
//! - `catalog.rs` — a host-supplied `ComboCatalog` and its join against a deck
//! - `certify.rs` — the search that finds a winning line for a catalogued combo
//!   on copies of the game, and the playing-out of a line the engine confirmed
//! - `drive.rs` — an Escape + Storm engine played forward without branching, as
//!   one step of a certified line
//! - `plan.rs` — rehearsing each combo once a game to learn which the seat can
//!   win with, and the cards it then looks for
//! - `payoff.rs` — which of a deck's permanents may spend what a combo makes
//!   from the battlefield, for the rehearsal to try
//! - `progress.rs` — how close the deciding seat stands to playing a combo it
//!   rehearsed and won with, for the search's position score
//! - `timing.rs` — whether a found line is played now or held back a turn while
//!   an opponent is likely to answer it

pub mod catalog;
pub(crate) mod certify;
pub mod detection;
pub(crate) mod drive;
pub mod line;
pub(crate) mod payoff;
pub mod plan;
pub(crate) mod progress;
pub mod registry;
pub(crate) mod timing;

pub use catalog::{CatalogCombo, ComboCatalog};
pub use detection::{ComboDetector, StructuralComboDetector};
pub use line::{
    CardPredicate, ComboLine, ComboLineId, ComboPiece, ComboReachability, ComboStep, WinKind,
};
pub use plan::{combo_work_due, rehearse, Rehearsal};
pub use registry::ComboRegistry;
