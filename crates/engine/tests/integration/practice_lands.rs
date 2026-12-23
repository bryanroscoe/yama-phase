//! A practice position takes library lands one of each name first, basic lands
//! first, and within each tier a land that adds mana by tapping alone, with
//! nothing else happening, before one that doesn't.

use engine::ai_support::{practice_position, PracticeSetup};
use engine::game::scenario::{GameScenario, P0, P1};
use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::mana::ManaColor;
use engine::types::zones::Zone;

const CITY_OF_BRASS: &str = "Whenever City of Brass becomes tapped, it deals 1 damage to you.\n{T}: Add one mana of any color.";
const EXOTIC_ORCHARD: &str =
    "{T}: Add one mana of any color that a land an opponent controls could produce.";
const DUAL: &str = "({T}: Add {U} or {R}.)";

/// The library lands a practice position for P0 takes, in the order it takes
/// them: the land the `n`th position adds beyond the `n - 1`th, for each `n`
/// up to `candidates.len()`.
fn practice_order(state: &GameState, candidates: &[ObjectId]) -> Vec<ObjectId> {
    let placed = |lands: usize| -> Vec<ObjectId> {
        let position = practice_position(
            state,
            P0,
            &PracticeSetup {
                battlefield: &[],
                hand: &[],
                lands,
            },
        )
        .expect("the practice position builds");
        candidates
            .iter()
            .copied()
            .filter(|id| position.objects[id].zone == Zone::Battlefield)
            .collect()
    };
    (1..=candidates.len())
        .map(|lands| {
            let before = placed(lands - 1);
            let mut added: Vec<ObjectId> = placed(lands)
                .into_iter()
                .filter(|id| !before.contains(id))
                .collect();
            assert_eq!(added.len(), 1, "position {lands} adds one land");
            added.remove(0)
        })
        .collect()
}

fn add_dual(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_land_to_library_top(P0, "Volcanic Island")
        .with_subtypes(vec!["Island", "Mountain"])
        .from_oracle_text(DUAL)
        .id()
}

/// Library lands placed top first in the given order: the tap-damage land and
/// the opponent-land land precede the dual in deck order.
fn library(scenario: &mut GameScenario, with_dual: bool) -> (ObjectId, ObjectId, Option<ObjectId>) {
    let dual = with_dual.then(|| add_dual(scenario));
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
fn a_clean_dual_comes_before_restricted_and_mana_costed_lands() {
    let mut scenario = GameScenario::new();
    let dual = add_dual(&mut scenario);
    let catacombs = scenario
        .add_land_to_library_top(P0, "Darkwater Catacombs")
        .from_oracle_text("{1}, {T}: Add {U}{B}.")
        .id();
    let temple = scenario
        .add_land_to_library_top(P0, "Temple of the False God")
        .from_oracle_text("{T}: Add {C}{C}. Activate only if you control five or more lands.")
        .id();
    let runner = scenario.build();
    let order = practice_order(runner.state(), &[dual, temple, catacombs]);
    assert_eq!(order, vec![dual, temple, catacombs]);
}

#[test]
fn a_clean_dual_comes_before_tap_damage_and_opponent_land_lands() {
    let mut scenario = GameScenario::new();
    let (city, orchard, dual) = library(&mut scenario, true);
    let dual = dual.expect("the dual is in the library");
    let runner = scenario.build();
    let order = practice_order(runner.state(), &[dual, city, orchard]);
    assert_eq!(order, vec![dual, city, orchard]);
}

#[test]
fn unclean_lands_are_taken_when_no_clean_land_remains() {
    let mut scenario = GameScenario::new();
    let (city, orchard, _) = library(&mut scenario, false);
    let runner = scenario.build();
    assert_eq!(
        practice_order(runner.state(), &[city, orchard]),
        vec![city, orchard]
    );
}

#[test]
fn an_opponent_land_land_is_clean_once_an_opponent_controls_a_land() {
    let mut scenario = GameScenario::new();
    let (city, orchard, _) = library(&mut scenario, false);
    scenario.add_basic_land(P1, ManaColor::Black);
    let runner = scenario.build();
    assert_eq!(
        practice_order(runner.state(), &[city, orchard]),
        vec![orchard, city]
    );
}

#[test]
fn basic_lands_come_first() {
    let mut scenario = GameScenario::new();
    let (city, orchard, dual) = library(&mut scenario, true);
    let dual = dual.expect("the dual is in the library");
    let mountain = scenario
        .add_land_to_library_top(P0, "Mountain")
        .as_basic()
        .with_subtypes(vec!["Mountain"])
        .id();
    let runner = scenario.build();
    let order = practice_order(runner.state(), &[mountain, dual, city, orchard]);
    assert_eq!(order, vec![mountain, dual, city, orchard]);
}

const ANCIENT_TOMB: &str = "{T}: Add {C}{C}. Ancient Tomb deals 2 damage to you.";

/// CR 605.3b: a land whose mana ability deals damage to its
/// controller as it resolves does more than add mana, so a painless land comes
/// first though the damaging one precedes it in the library; with no other
/// land, the damaging one is still taken.
#[test]
fn a_painless_land_comes_before_one_that_deals_damage_as_it_adds_mana() {
    let mut scenario = GameScenario::new();
    let dual = add_dual(&mut scenario);
    let tomb = scenario
        .add_land_to_library_top(P0, "Ancient Tomb")
        .from_oracle_text(ANCIENT_TOMB)
        .id();
    let runner = scenario.build();
    assert_eq!(
        runner.state().players[0].library.front(),
        Some(&tomb),
        "reach: the damaging land is on top"
    );
    assert_eq!(
        practice_order(runner.state(), &[tomb, dual]),
        vec![dual, tomb]
    );

    let mut scenario = GameScenario::new();
    let tomb = scenario
        .add_land_to_library_top(P0, "Ancient Tomb")
        .from_oracle_text(ANCIENT_TOMB)
        .id();
    let runner = scenario.build();
    assert_eq!(practice_order(runner.state(), &[tomb]), vec![tomb]);
}
