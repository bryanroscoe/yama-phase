use engine::game::scenario::{GameRunner, GameScenario, P0};
use engine::types::events::GameEvent;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard, ManaType};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

const ADARKAR_WASTES_ORACLE: &str =
    "{T}: Add {C}.\n{T}: Add {W} or {U}. This land deals 1 damage to you.";
const MANA_CONFLUENCE_ORACLE: &str = "{T}, Pay 1 life: Add one mana of any color.";
const BOUNTIFUL_PROMENADE_ORACLE: &str =
    "This land enters tapped unless you have two or more opponents.\n{T}: Add {G} or {W}.";
const RAISE_THE_ALARM_ORACLE: &str = "Create two 1/1 white Soldier creature tokens.";

fn raise_the_alarm(scenario: &mut GameScenario) -> engine::types::identifiers::ObjectId {
    scenario
        .add_spell_to_hand_from_oracle(P0, "Raise the Alarm", true, RAISE_THE_ALARM_ORACLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::White],
            generic: 1,
        })
        .id()
}

#[test]
fn autotap_reserves_free_colorless_painland_mode_for_generic_payment() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let adarkar_wastes = scenario
        .add_land_from_oracle(P0, "Adarkar Wastes", ADARKAR_WASTES_ORACLE)
        .id();
    let mana_confluence = scenario
        .add_land_from_oracle(P0, "Mana Confluence", MANA_CONFLUENCE_ORACLE)
        .id();
    let spell = raise_the_alarm(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_life_delta(P0, -1);
    outcome.assert_zone(&[spell], Zone::Graveyard);
    assert!(outcome.state().objects[&adarkar_wastes].tapped);
    assert!(outcome.state().objects[&mana_confluence].tapped);
    assert!(outcome.events().iter().any(|event| {
        matches!(event, GameEvent::ManaAdded { source_id, mana_type: ManaType::Colorless, .. }
            if *source_id == adarkar_wastes)
    }));
    assert!(outcome.events().iter().any(|event| {
        matches!(event, GameEvent::ManaAdded { source_id, mana_type: ManaType::White, .. }
            if *source_id == mana_confluence)
    }));
    assert_eq!(outcome.state().battlefield.len(), 4);
}

#[test]
fn autotap_prefers_basic_lands_to_an_equivalent_free_dual_land() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let bountiful_promenade = scenario
        .add_land_from_oracle(P0, "Bountiful Promenade", BOUNTIFUL_PROMENADE_ORACLE)
        .id();
    let first_plains = scenario.add_basic_land(P0, ManaColor::White);
    let second_plains = scenario.add_basic_land(P0, ManaColor::White);
    let spell = raise_the_alarm(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_life_delta(P0, 0);
    outcome.assert_zone(&[spell], Zone::Graveyard);
    assert!(outcome.state().objects[&first_plains].tapped);
    assert!(outcome.state().objects[&second_plains].tapped);
    assert!(!outcome.state().objects[&bountiful_promenade].tapped);
    assert_eq!(outcome.state().battlefield.len(), 5);
}

#[test]
fn autotap_prefers_basic_lands_to_a_painland_when_both_cover_the_cost() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let adarkar_wastes = scenario
        .add_land_from_oracle(P0, "Adarkar Wastes", ADARKAR_WASTES_ORACLE)
        .id();
    let first_plains = scenario.add_basic_land(P0, ManaColor::White);
    let second_plains = scenario.add_basic_land(P0, ManaColor::White);
    let spell = raise_the_alarm(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_life_delta(P0, 0);
    outcome.assert_zone(&[spell], Zone::Graveyard);
    assert!(outcome.state().objects[&first_plains].tapped);
    assert!(outcome.state().objects[&second_plains].tapped);
    assert!(!outcome.state().objects[&adarkar_wastes].tapped);
}

const ANCIENT_TOMB_ORACLE: &str = "{T}: Add {C}{C}. This land deals 2 damage to you.";
const TARNISHED_CITADEL_ORACLE: &str =
    "{T}: Add {C}.\n{T}: Add one mana of any color. This land deals 3 damage to you.";
const HALL_OF_THE_BANDIT_LORD_ORACLE: &str = "Hall of the Bandit Lord enters tapped.\n\
{T}, Pay 3 life: Add {C}. If that mana is spent on a creature spell, it gains haste.";

/// A dual land whose only mana ability is intrinsic to its two basic land types.
fn add_dual_land(
    scenario: &mut GameScenario,
    name: &str,
    subtypes: [&str; 2],
    reminder: &str,
) -> ObjectId {
    scenario
        .add_land(P0, name)
        .with_subtypes(subtypes.to_vec())
        .from_oracle_text(reminder)
        .id()
}

fn add_tundra(scenario: &mut GameScenario) -> ObjectId {
    add_dual_land(
        scenario,
        "Tundra",
        ["Plains", "Island"],
        "({T}: Add {W} or {U}.)",
    )
}

fn add_plateau(scenario: &mut GameScenario) -> ObjectId {
    add_dual_land(
        scenario,
        "Plateau",
        ["Mountain", "Plains"],
        "({T}: Add {R} or {W}.)",
    )
}

fn raise_the_alarm_costing(scenario: &mut GameScenario, mana_cost: ManaCost) -> ObjectId {
    scenario
        .add_spell_to_hand_from_oracle(P0, "Raise the Alarm", true, RAISE_THE_ALARM_ORACLE)
        .with_mana_cost(mana_cost)
        .id()
}

fn generic(amount: u32) -> ManaCost {
    ManaCost::Cost {
        shards: vec![],
        generic: amount,
    }
}

/// Build the runner and untap `lands` (some printed lands enter tapped).
fn build_untapped(scenario: GameScenario, lands: &[ObjectId]) -> GameRunner {
    let mut runner = scenario.build();
    for land in lands {
        runner.state_mut().objects.get_mut(land).unwrap().tapped = false;
    }
    runner
}

/// Ancient Tomb's `{C}{C}` costs 2 life. A painless dual covers `{1}` on its
/// own, so auto-pay taps the dual and never activates the Tomb.
#[test]
fn autotap_prefers_painless_dual_to_ancient_tomb_for_one_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = scenario
        .add_land_from_oracle(P0, "Ancient Tomb", ANCIENT_TOMB_ORACLE)
        .id();
    let tundra = add_tundra(&mut scenario);
    let spell = raise_the_alarm_costing(&mut scenario, generic(1));

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&tundra].tapped);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// Two painless duals cover `{2}`, so auto-pay taps them rather than taking
/// 2 damage from Ancient Tomb.
#[test]
fn autotap_prefers_two_painless_duals_to_ancient_tomb_for_two_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = scenario
        .add_land_from_oracle(P0, "Ancient Tomb", ANCIENT_TOMB_ORACLE)
        .id();
    let tundra = add_tundra(&mut scenario);
    let plateau = add_plateau(&mut scenario);
    let spell = raise_the_alarm_costing(&mut scenario, generic(2));

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&tundra].tapped);
    assert!(outcome.state().objects[&plateau].tapped);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// One painless dual cannot cover `{2}`, so the Tomb's damage is unavoidable.
/// Its `{C}{C}` then pays the whole cost alone and the dual stays untapped.
#[test]
fn autotap_spends_ancient_tomb_alone_when_painless_lands_cannot_cover_the_cost() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = scenario
        .add_land_from_oracle(P0, "Ancient Tomb", ANCIENT_TOMB_ORACLE)
        .id();
    let tundra = add_tundra(&mut scenario);
    let spell = raise_the_alarm_costing(&mut scenario, generic(2));

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, -2);
    assert!(outcome.state().objects[&tomb].tapped);
    assert!(!outcome.state().objects[&tundra].tapped);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// Hall of the Bandit Lord's `{C}` costs 3 life to activate. A single-mana
/// colorless land row with a penalty is not a free generic filler, so a
/// painless dual pays `{1}` instead.
#[test]
fn autotap_prefers_painless_dual_to_a_pay_life_colorless_land() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let hall = scenario
        .add_land_from_oracle(
            P0,
            "Hall of the Bandit Lord",
            HALL_OF_THE_BANDIT_LORD_ORACLE,
        )
        .id();
    let tundra = add_tundra(&mut scenario);
    let spell = raise_the_alarm_costing(&mut scenario, generic(1));

    let outcome = build_untapped(scenario, &[hall]).cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&tundra].tapped);
    assert!(!outcome.state().objects[&hall].tapped);
}

/// Tarnished Citadel's `{C}` row is painless, so it stays the preferred
/// generic filler ahead of a painless dual.
#[test]
fn autotap_spends_tarnished_citadel_painless_colorless_row_on_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let citadel = scenario
        .add_land_from_oracle(P0, "Tarnished Citadel", TARNISHED_CITADEL_ORACLE)
        .id();
    let tundra = add_tundra(&mut scenario);
    let spell = raise_the_alarm_costing(&mut scenario, generic(1));

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&citadel].tapped);
    assert!(!outcome.state().objects[&tundra].tapped);
    assert!(outcome.events().iter().any(|event| {
        matches!(event, GameEvent::ManaAdded { source_id, mana_type: ManaType::Colorless, .. }
            if *source_id == citadel)
    }));
}

/// A `{W}` shard can come from Plateau or Tarnished Citadel's 3-damage
/// any-color row; auto-pay taps the painless Plateau.
#[test]
fn autotap_prefers_painless_dual_to_tarnished_citadel_colored_row() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let citadel = scenario
        .add_land_from_oracle(P0, "Tarnished Citadel", TARNISHED_CITADEL_ORACLE)
        .id();
    let plateau = add_plateau(&mut scenario);
    let spell = raise_the_alarm_costing(
        &mut scenario,
        ManaCost::Cost {
            shards: vec![ManaCostShard::White],
            generic: 0,
        },
    );

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&plateau].tapped);
    assert!(!outcome.state().objects[&citadel].tapped);
}
