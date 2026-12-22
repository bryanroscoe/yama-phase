//! A practice position: a copy of a game in which one player already has some of
//! their own cards out, for analysis that asks "what could I do if I had these".
//!
//! This is not a game action and never touches the game it is given. An AI uses
//! it to rehearse a combination of cards before it has drawn them, so it knows
//! which of its deck's combinations it can actually play.

use crate::game::zone_pipeline::{move_object, ZoneMoveRequest, ZoneMoveResult};
use crate::types::ability::{Effect, ThisWayCause};
use crate::types::card_type::{CoreType, Supertype};
use crate::types::game_state::{GameRng, GameState};
use crate::types::identifiers::ObjectId;
use crate::types::player::PlayerId;
use crate::types::zones::Zone;

/// A copy of `state` holding only what `viewer` may know: every object whose
/// identity `viewer` may not look at is blanked, as a loop-shortcut proposal's
/// view is (CR 732.2a). That covers the cards of every library and of other
/// players' hands (CR 400.2, CR 401.2), cards exiled face down that `viewer`
/// may not examine (CR 406.3), and face-down permanents and spells another
/// player controls (CR 708.5). The copy can be played on, so an analysis that
/// starts from it cannot read a hidden card even by playing into it: a card it
/// draws or finds there is blank.
///
/// Nor can it read what the game's next random result will be (a coin flip,
/// CR 705.1; a die roll, CR 706.1; a shuffle): no player knows that. The copy's
/// generator is a fresh one with a fixed seed, so it is the same in two games
/// that differ only in their generators, and an analysis that wants to know
/// whether it relied on a random result compares
/// [`GameRng::uncertain_outcome_draws`](crate::types::game_state::GameRng::uncertain_outcome_draws)
/// before and after.
///
/// A blank card carries no commander designation either. CR 903.3 makes the
/// designation an attribute of the card that it keeps as it changes zones, but
/// a commander's owner may let it go into a library or a hand (CR 903.9b only
/// lets them put it into the command zone instead), and a shuffle or a draw
/// then moves it where no player may follow it (CR 401.2). Its designation on
/// a blank card would say which hidden card it is, so the copy keeps none of
/// it there: not the flag, not the tax shown on it, and no record the game
/// keys by that card (casts from the command zone, a declined return, the
/// combat damage it dealt).
pub fn known_position(state: &GameState, viewer: PlayerId) -> GameState {
    use crate::game::visibility::{identity_projection_for_viewer, IdentityProjection};
    let mut view = crate::game::visibility::proposer_hidden_view(state, viewer);
    view.rng_seed = KNOWN_POSITION_SEED;
    view.rng_word_pos = 0;
    view.rng = GameRng::seed_from_u64(KNOWN_POSITION_SEED);
    for (id, projection) in identity_projection_for_viewer(state, viewer) {
        if matches!(
            projection,
            IdentityProjection::Hidden | IdentityProjection::FaceDownRedacted
        ) {
            forget_commander(&mut view, id);
        }
    }
    view
}

/// Remove every commander attribute of the blank card `id` in `view`
/// ([`known_position`]).
fn forget_commander(view: &mut GameState, id: ObjectId) {
    if let Some(object) = view.objects.get_mut(&id) {
        object.is_commander = false;
        object.commander_tax = None;
        object.signature_spell = None;
    }
    view.commander_cast_count.remove(&id);
    view.commander_cast_owners.remove(&id);
    view.commander_declined_zone_return.remove(&id);
    view.commander_damage.retain(|entry| entry.commander != id);
}

/// The seed of every [`known_position`]'s generator.
const KNOWN_POSITION_SEED: u64 = 0;

/// CR 608.2c: the producer action a resolving `effect` stamps on the objects it
/// moves into its resolution's tracked set ("exiled this way"), as the resolver
/// reads it, for an analysis that follows a card through an ability's
/// instructions.
pub fn this_way_cause(effect: &Effect) -> Option<ThisWayCause> {
    crate::game::effects::this_way_cause_for_effect(effect)
}

/// What a practice position holds beyond the game it was copied from.
#[derive(Debug, Clone, Copy)]
pub struct PracticeSetup<'a> {
    /// Cards put onto the battlefield untapped, as though they had entered on an
    /// earlier turn: nothing triggers on their entering.
    pub battlefield: &'a [ObjectId],
    /// The player's hand: these cards. Anything else in it is put into the
    /// library, so what the player happens to hold doesn't change what the
    /// position shows; a card that can't go there without a choice being made
    /// for it (a commander, CR 903.9b) stays in hand.
    pub hand: &'a [ObjectId],
    /// How many lands from the player's library are put onto the battlefield
    /// untapped beside them, one of each name before a second of any, basic
    /// lands first, and a land that adds mana with nothing watching it tap
    /// before one that doesn't. A land that cannot enter without a choice is
    /// passed over.
    pub lands: usize,
}

/// A copy of `state` with `setup` applied for `player`, or `None` when it cannot
/// be built: a card is not `player`'s, is somewhere other than their library or
/// hand, or cannot enter without a choice being made for it (an "as this enters"
/// choice, an Aura with nothing chosen to enchant), or a card for the hand
/// cannot be put there.
///
/// Every move goes through the zone-change pipeline, so replacement effects on
/// entering apply. The events of the moves are dropped, which is what makes the
/// cards "already there": no enters trigger is put on the stack.
pub fn practice_position(
    state: &GameState,
    player: PlayerId,
    setup: &PracticeSetup<'_>,
) -> Option<GameState> {
    let mut copy = state.clone();
    let movable = |copy: &GameState, id: ObjectId| {
        copy.objects.get(&id).is_some_and(|object| {
            object.owner == player && matches!(object.zone, Zone::Library | Zone::Hand)
        })
    };
    if !setup
        .battlefield
        .iter()
        .chain(setup.hand)
        .all(|id| movable(&copy, *id))
    {
        return None;
    }

    for id in setup.battlefield {
        if !enter_ahead(&mut copy, *id) {
            return None;
        }
    }
    // A land that asks something as it enters (a land that may be paid for, one
    // that names a type) is passed over for the next: the position needs mana,
    // not that land. Each is tried on a copy, since a move that stops for a
    // choice leaves that choice pending.
    let mut placed = 0;
    for id in practice_lands(&copy, player, setup) {
        if placed == setup.lands {
            break;
        }
        let mut trial = copy.clone();
        if enter_ahead(&mut trial, id) {
            copy = trial;
            placed += 1;
        }
    }
    let mut events = Vec::new();
    let held: Vec<ObjectId> = copy
        .players
        .iter()
        .find(|seat| seat.id == player)
        .map(|seat| seat.hand.iter().copied().collect())
        .unwrap_or_default();
    for id in held {
        if setup.hand.contains(&id) {
            continue;
        }
        // Tried on a copy: a move that stops for a choice leaves it pending.
        let mut trial = copy.clone();
        let request = ZoneMoveRequest::effect(id, Zone::Library, id);
        if matches!(
            move_object(&mut trial, request, &mut events),
            ZoneMoveResult::Done
        ) {
            copy = trial;
        }
    }
    for id in setup.hand {
        if copy.objects.get(id)?.zone == Zone::Hand {
            continue;
        }
        let request = ZoneMoveRequest::effect(*id, Zone::Hand, *id);
        if !matches!(
            move_object(&mut copy, request, &mut events),
            ZoneMoveResult::Done
        ) || copy.objects.get(id)?.zone != Zone::Hand
        {
            return None;
        }
    }
    Some(copy)
}

/// Put `id` onto the battlefield of `copy` untapped, as though it had entered
/// on an earlier turn. `false` when the move stopped for a choice or a
/// replacement sent the card somewhere else; `copy` is then not to be used.
fn enter_ahead(copy: &mut GameState, id: ObjectId) -> bool {
    let mut events = Vec::new();
    let request = ZoneMoveRequest::effect(id, Zone::Battlefield, id);
    if !matches!(
        move_object(copy, request, &mut events),
        ZoneMoveResult::Done
    ) {
        return false;
    }
    let entered = copy.turn_number.saturating_sub(1);
    let Some(object) = copy.objects.get_mut(&id) else {
        return false;
    };
    if object.zone != Zone::Battlefield {
        return false;
    }
    object.entered_battlefield_turn = Some(entered);
    object.summoning_sick = false;
    object.tapped = false;
    crate::game::trigger_index::reindex_object_triggers(copy, id);
    true
}

/// The lands a practice position may take from `player`'s library, in the
/// order it takes them: one of each name before a second of any, basic lands
/// first, so a deck of several colors gets each of them. Within each of those
/// tiers a clean land ([`clean_practice_land`]) comes before one that is not,
/// which is taken only once the clean ones run out. Cards the setup already
/// places are left alone.
fn practice_lands(state: &GameState, player: PlayerId, setup: &PracticeSetup<'_>) -> Vec<ObjectId> {
    let Some(seat) = state.players.iter().find(|seat| seat.id == player) else {
        return Vec::new();
    };
    // (copies of this name already listed, not basic, not clean, library position)
    let mut lands: Vec<((usize, bool, bool, usize), ObjectId)> = Vec::new();
    let mut seen: Vec<(&str, usize)> = Vec::new();
    for (position, id) in seat.library.iter().enumerate() {
        let Some(object) = state.objects.get(id) else {
            continue;
        };
        if !object.card_types.core_types.contains(&CoreType::Land)
            || setup.battlefield.contains(id)
            || setup.hand.contains(id)
        {
            continue;
        }
        let basic = object.card_types.supertypes.contains(&Supertype::Basic);
        let copies = match seen.iter_mut().find(|(name, _)| *name == object.name) {
            Some((_, count)) => {
                *count += 1;
                *count - 1
            }
            None => {
                seen.push((object.name.as_str(), 1));
                0
            }
        };
        let clean = clean_practice_land(state, object, player);
        lands.push(((copies, !basic, !clean, position), *id));
    }
    lands.sort_unstable_by_key(|(key, _)| *key);
    lands.into_iter().map(|(_, id)| id).collect()
}

/// A land the practice position can tap for mana and nothing else: one that
/// would add mana by tapping alone in `state` as it is now (no other cost, no
/// unmet condition or restriction; CR 106.5 + CR 106.7: a land that adds what
/// an opponent's lands could produce adds nothing while no opponent controls a
/// land), and that has no trigger watching it tap or make mana
/// (CR 106.12a + CR 605.1b + CR 701.26a), which would put an ability on the
/// stack or change a life total in the middle of a rehearsal.
fn clean_practice_land(
    state: &GameState,
    land: &crate::game::game_object::GameObject,
    player: PlayerId,
) -> bool {
    crate::game::mana_sources::object_taps_for_mana_now(state, land, player)
        && !land.trigger_definitions.iter_all().any(|entry| {
            crate::game::mana_sources::trigger_mode_observes_mana_activation(
                &entry.definition().mode,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::scenario::{GameScenario, P0, P1};
    use crate::types::mana::ManaColor;

    const CITY_OF_BRASS: &str = "Whenever City of Brass becomes tapped, it deals 1 damage to you.\n{T}: Add one mana of any color.";
    const EXOTIC_ORCHARD: &str =
        "{T}: Add one mana of any color that a land an opponent controls could produce.";
    const DUAL: &str = "({T}: Add {U} or {R}.)";

    fn no_setup() -> PracticeSetup<'static> {
        PracticeSetup {
            battlefield: &[],
            hand: &[],
            lands: 3,
        }
    }

    /// Library lands placed top first in the given order: the tap-damage land
    /// and the opponent-land land precede the dual in deck order.
    fn library(
        scenario: &mut GameScenario,
        with_dual: bool,
    ) -> (ObjectId, ObjectId, Option<ObjectId>) {
        let dual = with_dual.then(|| {
            scenario
                .add_land_to_library_top(P0, "Volcanic Island")
                .with_subtypes(vec!["Island", "Mountain"])
                .from_oracle_text(DUAL)
                .id()
        });
        let orchard = scenario
            .add_land_to_library_top(P0, "Exotic Orchard")
            .from_oracle_text(EXOTIC_ORCHARD)
            .id();
        let city = scenario
            .add_land_to_library_top(P0, "City of Brass")
            .from_oracle_text(CITY_OF_BRASS)
            .id();
        (city, orchard, dual)
    }

    /// A land whose mana ability has an unmet activation restriction, or costs
    /// mana besides `{T}`, can't add mana by tapping alone: the clean dual comes
    /// first though both precede it in the library.
    #[test]
    fn practice_lands_take_a_clean_dual_before_restricted_and_mana_costed_lands() {
        const TEMPLE_OF_THE_FALSE_GOD: &str =
            "{T}: Add {C}{C}. Activate only if you control five or more lands.";
        const DARKWATER_CATACOMBS: &str = "{1}, {T}: Add {U}{B}.";
        let mut scenario = GameScenario::new();
        let dual = scenario
            .add_land_to_library_top(P0, "Volcanic Island")
            .with_subtypes(vec!["Island", "Mountain"])
            .from_oracle_text(DUAL)
            .id();
        let catacombs = scenario
            .add_land_to_library_top(P0, "Darkwater Catacombs")
            .from_oracle_text(DARKWATER_CATACOMBS)
            .id();
        let temple = scenario
            .add_land_to_library_top(P0, "Temple of the False God")
            .from_oracle_text(TEMPLE_OF_THE_FALSE_GOD)
            .id();
        let runner = scenario.build();
        let order = practice_lands(runner.state(), P0, &no_setup());
        assert_eq!(order, vec![dual, temple, catacombs]);
    }

    #[test]
    fn practice_lands_take_a_clean_dual_before_tap_damage_and_opponent_land_lands() {
        let mut scenario = GameScenario::new();
        let (city, orchard, dual) = library(&mut scenario, true);
        let runner = scenario.build();
        let order = practice_lands(runner.state(), P0, &no_setup());
        assert_eq!(order, vec![dual.unwrap(), city, orchard]);
    }

    #[test]
    fn practice_lands_fall_back_to_unclean_lands_when_no_clean_land_remains() {
        let mut scenario = GameScenario::new();
        let (city, orchard, _) = library(&mut scenario, false);
        let runner = scenario.build();
        let order = practice_lands(runner.state(), P0, &no_setup());
        assert_eq!(order, vec![city, orchard]);
    }

    #[test]
    fn practice_lands_take_an_opponent_land_land_once_an_opponent_controls_a_land() {
        let mut scenario = GameScenario::new();
        let (city, orchard, _) = library(&mut scenario, false);
        scenario.add_basic_land(P1, ManaColor::Black);
        let runner = scenario.build();
        let order = practice_lands(runner.state(), P0, &no_setup());
        assert_eq!(order, vec![orchard, city]);
    }

    #[test]
    fn practice_lands_keep_basic_lands_first() {
        let mut scenario = GameScenario::new();
        let (city, orchard, dual) = library(&mut scenario, true);
        let mountain = scenario
            .add_land_to_library_top(P0, "Mountain")
            .as_basic()
            .with_subtypes(vec!["Mountain"])
            .id();
        let runner = scenario.build();
        let order = practice_lands(runner.state(), P0, &no_setup());
        assert_eq!(order, vec![mountain, dual.unwrap(), city, orchard]);
    }
}
