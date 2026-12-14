//! CR 701.17a + CR 603.2 + CR 614.6: a card leaves its library for a graveyard
//! inertly unless one of its own abilities observes the move (a self-mill
//! trigger) or diverts it (a graveyard-bound zone-change replacement).

use engine::ai_support::face_departs_library_inertly;
use engine::types::game_state::GameState;

use crate::support::shared_card_db;

fn verdict(name: &str) -> Option<bool> {
    let db = shared_card_db()?;
    let face = db
        .get_face_by_name(name)
        .unwrap_or_else(|| panic!("{name} is in the card fixture"));
    Some(face_departs_library_inertly(
        &GameState::new_two_player(7),
        face,
    ))
}

/// No self-observing ability: a basic land, an instant, and a creature whose
/// only trigger is an enters trigger.
#[test]
fn face_departs_library_inertly_for_ordinary_cards() {
    for name in ["Wastes", "Lightning Bolt", "Thassa's Oracle"] {
        let Some(inert) = verdict(name) else { return };
        assert!(inert, "{name} leaves its library inertly");
    }
}

/// Library-to-graveyard triggers (Gaea's Blessing, Narcomoeba), a "put into a
/// graveyard from anywhere" trigger beside unrelated cast and attack triggers
/// (Emrakul), and graveyard-bound self-replacements functioning from the
/// library (Progenitus, Blightsteel Colossus).
#[test]
fn face_departs_library_inertly_refuses_self_observers() {
    for name in [
        "Gaea's Blessing",
        "Narcomoeba",
        "Emrakul, the Aeons Torn",
        "Progenitus",
        "Blightsteel Colossus",
    ] {
        let Some(inert) = verdict(name) else { return };
        assert!(!inert, "{name} observes its own library departure");
    }
}
