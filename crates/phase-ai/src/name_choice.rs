//! CR 201.4: answers to an open "choose a card name" prompt, for a reason.
//!
//! The engine's candidate sample offers a few names the search can afford to
//! score, and the decision contract admits any name in the Oracle card reference
//! (`AiDecisionContract::contains_action`). Which name to choose is tactics, and
//! lives here:
//!
//! - A name that feeds a reveal of the chooser's own library until that name is
//!   found (Demonic Consultation, Spoils of the Vault) is a tutor's answer. In
//!   ordinary play the seat names a card that is still in its library: the one a
//!   combo it pursues is missing, else its best library card. A name with no copy
//!   in the library would exile the whole library for nothing.
//! - Inside a certified combo line ([`crate::combo::certify`]) the same prompt is
//!   also how a library is emptied on purpose (Thassa's Oracle, Laboratory
//!   Maniac), so the line tries a name the seat owns no card of first, then the
//!   combo's cards still in the library, then the best library card, and the
//!   reducer decides which one wins.
//! - Any other use (a Pithing Needle's or a Meddling Mage's name, aimed at other
//!   players) is left to the search, which scores the engine's sample.
//!
//! The chooser reads only its own library, by name and never by order: a player
//! knows the cards in its own deck (CR 400.3 puts every card into its owner's
//! library), not where they lie in a hidden zone (CR 400.2).

use engine::ai_support::absent_card_name;
use engine::types::ability::{
    AbilityDefinition, ChoiceType, Effect, StaticDefinition, TargetFilter,
};
use engine::types::actions::GameAction;
use engine::types::game_state::{GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::player::PlayerId;
use engine::types::statics::StaticMode;
use engine::types::zones::Zone;

use crate::session::AiSession;

/// What the name chosen at a prompt is for, read from the abilities of the
/// prompt's source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameUse {
    /// The name feeds a reveal of the chooser's own library until a card with
    /// that name is found (CR 701.20a): Demonic Consultation, Spoils of the
    /// Vault.
    FindInOwnLibrary,
    /// The name restricts the sources or spells that have it (CR 602.5,
    /// CR 101.2): Pithing Needle, Meddling Mage.
    StopOpponents,
    /// No reading of the source settles it.
    Unknown,
}

/// What the name `source` asks for is for: the first use its abilities show.
pub fn name_use(state: &GameState, source: ObjectId) -> NameUse {
    let Some(object) = state.objects.get(&source) else {
        return NameUse::Unknown;
    };
    name_use_of(&object.abilities, object.static_definitions.as_slice())
}

/// [`name_use`] over a card's ability and static definitions.
pub fn name_use_of(abilities: &[AbilityDefinition], statics: &[StaticDefinition]) -> NameUse {
    if abilities.iter().any(reveals_own_library_for_the_name) {
        return NameUse::FindInOwnLibrary;
    }
    if statics.iter().any(restricts_the_name) {
        return NameUse::StopOpponents;
    }
    NameUse::Unknown
}

/// Whether an ability chooses a card name and then reveals its controller's
/// library until it reveals a card with that name.
fn reveals_own_library_for_the_name(ability: &AbilityDefinition) -> bool {
    let mut chose_name = false;
    let mut step = Some(ability);
    while let Some(current) = step {
        match current.effect.as_ref() {
            Effect::Choose {
                choice_type: ChoiceType::CardName { .. },
                ..
            } => chose_name = true,
            Effect::RevealUntil {
                player: TargetFilter::Controller,
                filter: TargetFilter::HasChosenName,
                ..
            } if chose_name => return true,
            _ => {}
        }
        step = current.sub_ability.as_deref();
    }
    false
}

/// Whether a static ability restricts what has the chosen name.
fn restricts_the_name(definition: &StaticDefinition) -> bool {
    matches!(
        &definition.mode,
        StaticMode::CantBeActivated {
            source_filter: TargetFilter::HasChosenName,
            ..
        }
    ) || matches!(definition.affected, Some(TargetFilter::HasChosenName))
}

/// The open card-name prompt `player` owes, with its source, if that is what the
/// game waits for.
fn open_name_prompt(state: &GameState, player: PlayerId) -> Option<ObjectId> {
    match &state.waiting_for {
        WaitingFor::NamedChoice {
            player: chooser,
            choice_type: ChoiceType::CardName { options, .. },
            source: Some(source),
            ..
        } if *chooser == player && options.is_empty() => {
            Some(source.prompt.identity.reference.object_id)
        }
        _ => None,
    }
}

/// The cards in `player`'s own library. Empty where the library is a pile the
/// players share: no card in it is `player`'s own deck.
fn own_library(state: &GameState, player: PlayerId) -> impl Iterator<Item = ObjectId> + '_ {
    state.library_of(player).iter().copied().filter(move |id| {
        state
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

/// The ordinary-play answer to an open card-name prompt `player` owes, where a
/// rule settles it: a tutor's name names a card still in the library, the one a
/// pursued combo most wants, else the best one. `None` leaves the prompt to the
/// search.
pub fn decide(state: &GameState, player: PlayerId, session: &AiSession) -> Option<GameAction> {
    let source = open_name_prompt(state, player)?;
    match name_use(state, source) {
        NameUse::FindInOwnLibrary => {
            let wanted = crate::combo::plan::wanted_cards(state, session, player);
            let mut wanted: Vec<(&String, &f64)> = wanted
                .iter()
                .filter(|(name, _)| library_holds(state, player, name))
                .collect();
            wanted.sort_by(|(left_name, left), (right_name, right)| {
                right
                    .total_cmp(left)
                    .then_with(|| left_name.cmp(right_name))
            });
            // The wanted map is keyed by lowercased name; answer with the card's
            // own spelling.
            let choice = wanted
                .first()
                .and_then(|(name, _)| {
                    own_library(state, player)
                        .filter_map(|id| state.objects.get(&id))
                        .find(|object| object.name.eq_ignore_ascii_case(name))
                        .map(|object| object.name.clone())
                })
                .or_else(|| best_library_name(state, player))?;
            Some(GameAction::ChooseOption { choice })
        }
        NameUse::StopOpponents | NameUse::Unknown => None,
    }
}

/// The names a certified combo line tries at an open card-name prompt `player`
/// owes, best first: a name `player` owns no card of (a "reveal until" over its
/// library then reveals all of it), the combo's cards still in its library, and
/// its best library card. Empty when the game is not at such a prompt.
pub(crate) fn line_answers(state: &GameState, player: PlayerId, pieces: &[String]) -> Vec<String> {
    if open_name_prompt(state, player).is_none() {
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
    if let Some(name) = absent_card_name(state, player) {
        push(name);
    }
    for piece in pieces {
        if library_holds(state, player, piece) {
            push(piece.clone());
        }
    }
    if let Some(name) = best_library_name(state, player) {
        push(name);
    }
    answers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn use_of(name: &str) -> NameUse {
        let face = crate::test_support::shared_integration_card_db()
            .get_face_by_name(name)
            .unwrap_or_else(|| panic!("{name} is in the integration fixture"));
        name_use_of(&face.abilities, &face.static_abilities)
    }

    #[test]
    fn a_name_reads_its_use_from_the_cards_abilities() {
        // "Choose a card name. … reveal cards from the top of your library until you reveal a
        // card with the chosen name."
        assert_eq!(use_of("Demonic Consultation"), NameUse::FindInOwnLibrary);
        // "Activated abilities of sources with the chosen name can't be activated unless
        // they're mana abilities."
        assert_eq!(use_of("Pithing Needle"), NameUse::StopOpponents);
        // A reveal of a target player's hand is not a reveal of the chooser's library.
        assert_eq!(use_of("Cabal Therapy"), NameUse::Unknown);
    }
}
