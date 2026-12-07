//! CR 201.4: the names a certified combo line tries at an open "choose a card
//! name" prompt.
//!
//! The engine's candidate sample offers a few names the search can afford to
//! score, and the decision contract admits any name in the Oracle card reference
//! (`AiDecisionContract::contains_action`). In ordinary play
//! `policies::reveal_until_name_choice` scores the sample: a tutor's name should
//! be found, and a name with an empty-library win set up should miss. Inside a
//! certified line ([`crate::combo::certify`]) the search does not score, it
//! plays: the same prompt may be how the line empties the library on purpose
//! (Thassa's Oracle, Laboratory Maniac) or how it finds its next card, so the
//! line tries a name the seat owns no card of first (only where the name feeds
//! a reveal of the seat's own library, the engine's
//! `ai_support::name_reveals_own_library`), then the combo's cards still in its
//! library, then its best library card, and the reducer decides which one wins.
//!
//! The chooser reads only its own library, by name and never by order: a player
//! knows the cards in its own deck (CR 400.3 puts every card into its owner's
//! library), not where they lie in a hidden zone (CR 400.2).

use engine::ai_support::{absent_card_name, name_reveals_own_library, revealed_library_may_hold};
use engine::types::ability::ChoiceType;
use engine::types::format::ZoneScope;
use engine::types::game_state::{GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

/// Whether the game waits on an open card-name prompt `player` owes.
fn owes_open_name_prompt(state: &GameState, player: PlayerId) -> bool {
    matches!(
        &state.waiting_for,
        WaitingFor::NamedChoice {
            player: chooser,
            choice_type: ChoiceType::CardName { options, .. },
            ..
        } if *chooser == player && options.is_empty()
    )
}

/// The cards in `player`'s own library. Empty where the library is one pile
/// every seat shares (CR 400.1): no seat knows which of its cards are still in
/// it rather than in another player's hand, so the line keeps to the absent
/// name and the engine's registered-pool sample there.
fn own_library(state: &GameState, player: PlayerId) -> impl Iterator<Item = ObjectId> + '_ {
    let per_player = state.format_config.format.shared_zones().library == ZoneScope::PerPlayer;
    state.library_of(player).iter().copied().filter(move |id| {
        per_player
            && state
                .objects
                .get(id)
                .is_some_and(|object| object.owner == player && object.zone == Zone::Library)
    })
}

/// The name of the card in `player`'s library it would most like in hand, by the
/// card value the AI keeps cards by; ties go to the first name in order, so the
/// answer does not depend on where cards lie in the library.
fn best_library_name(state: &GameState, player: PlayerId) -> Option<String> {
    own_library(state, player)
        .filter_map(|id| {
            let object = state.objects.get(&id)?;
            Some((crate::card_value::intrinsic_value(state, id), &object.name))
        })
        .max_by(|(left_value, left_name), (right_value, right_name)| {
            left_value
                .total_cmp(right_value)
                .then_with(|| right_name.cmp(left_name))
        })
        .map(|(_, name)| name.clone())
}

/// Whether `player`'s library holds a card named `name`.
fn library_holds(state: &GameState, player: PlayerId, name: &str) -> bool {
    own_library(state, player).any(|id| {
        state
            .objects
            .get(&id)
            .is_some_and(|object| object.name.eq_ignore_ascii_case(name))
    })
}

/// Whether a certified line may answer `choice` at the prompt `player` owes
/// without resting on hidden library order. Where the name feeds a reveal of
/// `player`'s own library until it (Demonic Consultation), only a name with no
/// copy in that library is: the reveal then exiles the whole library in any
/// order, while a copy is found or exiled first depending on where it lies
/// (CR 401.2). Any other prompt is unaffected.
pub(crate) fn order_free(state: &GameState, player: PlayerId, choice: &str) -> bool {
    !name_reveals_own_library(state, player) || !revealed_library_may_hold(state, player, choice)
}

/// The names a certified combo line tries at an open card-name prompt `player`
/// owes, best first: where the name feeds a reveal of `player`'s library until
/// it, a name `player` owns no card of (the reveal then exiles all of it); the
/// combo's cards still in its library; and its best library card. Only names
/// [`order_free`] admits: at a reveal of the library, the names with a copy in
/// it are dropped. Empty when the game is not at such a prompt.
pub(crate) fn line_answers(state: &GameState, player: PlayerId, pieces: &[String]) -> Vec<String> {
    if !owes_open_name_prompt(state, player) {
        return Vec::new();
    }
    let mut answers: Vec<String> = Vec::new();
    let mut push = |name: String| {
        if !answers
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&name))
        {
            answers.push(name);
        }
    };
    // A miss is worth trying only where the name feeds a reveal of the seat's
    // own library until it (Demonic Consultation): there it empties the library.
    if name_reveals_own_library(state, player) {
        if let Some(name) = absent_card_name(state, player) {
            push(name);
        }
    }
    for piece in pieces {
        if library_holds(state, player, piece) {
            push(piece.clone());
        }
    }
    if let Some(name) = best_library_name(state, player) {
        push(name);
    }
    answers.retain(|name| order_free(state, player, name));
    answers
}
