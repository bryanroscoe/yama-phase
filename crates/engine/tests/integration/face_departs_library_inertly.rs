//! CR 701.17a + CR 603.2 + CR 614.6: a card leaves its library for a graveyard
//! inertly unless one of its own abilities observes the move (a self-mill
//! trigger or a static the move switches on) or diverts it (a graveyard-bound
//! zone-change replacement).

use engine::ai_support::face_departs_library_inertly;
use engine::types::game_state::GameState;
use engine::types::player::PlayerId;

use crate::support::shared_card_db;

fn verdict_in(state: &GameState, name: &str) -> Option<bool> {
    let db = shared_card_db()?;
    let face = db
        .get_face_by_name(name)
        .unwrap_or_else(|| panic!("{name} is in the card fixture"));
    Some(face_departs_library_inertly(state, face))
}

fn verdict(name: &str) -> Option<bool> {
    verdict_in(&GameState::new_two_player(7), name)
}

/// No self-observing ability: a basic land, an instant, a creature whose only
/// trigger is an enters trigger, characteristic-defining abilities, which
/// function in every zone whether or not they list the graveyard (Tarmogoyf,
/// Ghostfire), a self cost reducer that functions from the library as well as
/// the graveyard (Blasphemous Act), and the card's own permission to be cast
/// from the graveyard (Gravecrawler, CR 113.6f).
#[test]
fn face_departs_library_inertly_for_ordinary_cards() {
    for name in [
        "Wastes",
        "Lightning Bolt",
        "Thassa's Oracle",
        "Tarmogoyf",
        "Ghostfire",
        "Blasphemous Act",
        "Gravecrawler",
    ] {
        let Some(inert) = verdict(name) else { return };
        assert!(inert, "{name} leaves its library inertly");
    }
}

/// Library-to-graveyard triggers (Gaea's Blessing, Narcomoeba), a "put into a
/// graveyard from anywhere" trigger beside unrelated cast and attack triggers
/// (Emrakul), graveyard-bound self-replacements functioning from the library
/// (Progenitus, Blightsteel Colossus), and statics that function from the
/// graveyard but not the library (Anger, and Viral Spawning's flashback grant).
#[test]
fn face_departs_library_inertly_refuses_self_observers() {
    for name in [
        "Gaea's Blessing",
        "Narcomoeba",
        "Emrakul, the Aeons Torn",
        "Progenitus",
        "Blightsteel Colossus",
        "Anger",
        "Viral Spawning",
    ] {
        let Some(inert) = verdict(name) else { return };
        assert!(!inert, "{name} observes its own library departure");
    }
}

/// CR 800.4a: an eliminated first seat owns nothing, so the card is printed for
/// a living player and its self-mill trigger is still seen.
#[test]
fn face_departs_library_inertly_skips_an_eliminated_first_seat() {
    let mut state = GameState::new_two_player(7);
    let first = state
        .players
        .iter_mut()
        .find(|player| player.id == PlayerId(0))
        .expect("seat 0 exists");
    first.is_eliminated = true;
    let Some(inert) = verdict_in(&state, "Narcomoeba") else {
        return;
    };
    assert!(!inert, "Narcomoeba observes its own library departure");
}
