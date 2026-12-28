use engine::game::effects::token::predefined_token_abilities;
use engine::game::scenario::{GameScenario, P0};
use engine::types::events::GameEvent;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard, ManaType, ManaUnit};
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
const WASTES_ORACLE: &str = "{T}: Add {C}.";
const SOL_RING_ORACLE: &str = "{T}: Add {C}{C}.";
const MIND_STONE_ORACLE: &str = "{T}: Add {C}.\n{1}, {T}, Sacrifice this artifact: Draw a card.";
const WORN_POWERSTONE_ORACLE: &str = "This artifact enters tapped.\n{T}: Add {C}{C}.";
const ELIXIR_OF_IMMORTALITY_ORACLE: &str = "{2}, {T}: You gain 5 life. \
Shuffle this artifact and your graveyard into their owner's library.";
const AETHER_SPELLBOMB_ORACLE: &str = "{U}, Sacrifice this artifact: Return target creature \
to its owner's hand.\n{1}, Sacrifice this artifact: Draw a card.";
const ELDRAZI_SPAWN_ORACLE: &str = "Sacrifice this creature: Add {C}.";
const AZORIUS_SIGNET_ORACLE: &str = "{1}, {T}: Add {W}{U}.";
const BOROS_SIGNET_ORACLE: &str = "{1}, {T}: Add {R}{W}.";
const GLITTERING_STOCKPILE_ORACLE: &str = "{T}: Add {R}. Put a stash counter on this artifact.\n\
    {T}, Sacrifice this artifact: Add X mana of any one color, where X is the number of stash \
    counters on this artifact.";
const FURNACE_OF_RATH_ORACLE: &str = "If a source would deal damage to a permanent or player, \
    it deals double that damage to that permanent or player instead.";
const MYSTIC_GATE_ORACLE: &str = "{T}: Add {C}.\n{W/U}, {T}: Add {W}{W}, {W}{U}, or {U}{U}.";
const ENDLESS_ONE_ORACLE: &str = "This creature enters with X +1/+1 counters on it.";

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

fn add_ancient_tomb(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_land_from_oracle(P0, "Ancient Tomb", ANCIENT_TOMB_ORACLE)
        .id()
}

/// `add_land` seeds Hall of the Bandit Lord directly onto the battlefield
/// untapped, without running its enters-tapped replacement.
fn add_hall_of_the_bandit_lord(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_land_from_oracle(
            P0,
            "Hall of the Bandit Lord",
            HALL_OF_THE_BANDIT_LORD_ORACLE,
        )
        .as_legendary()
        .id()
}

fn add_eldrazi_spawn(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_creature_from_oracle(P0, "Eldrazi Spawn", 0, 1, ELDRAZI_SPAWN_ORACLE)
        .with_subtypes(vec!["Eldrazi", "Spawn"])
        .id()
}

/// Sol Ring, a `{1}` artifact spell.
fn sol_ring_in_hand(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_artifact_to_hand_from_oracle(P0, "Sol Ring", SOL_RING_ORACLE)
        .with_mana_cost(ManaCost::generic(1))
        .id()
}

/// Mind Stone, a `{2}` artifact spell.
fn mind_stone_in_hand(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_artifact_to_hand_from_oracle(P0, "Mind Stone", MIND_STONE_ORACLE)
        .with_mana_cost(ManaCost::generic(2))
        .id()
}

/// Worn Powerstone, a `{3}` artifact spell.
fn worn_powerstone_in_hand(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_artifact_to_hand_from_oracle(P0, "Worn Powerstone", WORN_POWERSTONE_ORACLE)
        .with_mana_cost(ManaCost::generic(3))
        .id()
}

/// Reflector Mage as a `{1}{W}{U}` creature spell, without its ability.
fn reflector_mage_in_hand(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_creature_to_hand(P0, "Reflector Mage", 2, 3)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::White, ManaCostShard::Blue],
            generic: 1,
        })
        .id()
}

fn floating_mana(mana_type: ManaType) -> ManaUnit {
    ManaUnit::new(mana_type, ObjectId(9_999), false, vec![])
}

/// Flickerwisp as a `{1}{W}{W}` creature spell, without its ability.
fn flickerwisp_in_hand(scenario: &mut GameScenario) -> ObjectId {
    scenario
        .add_creature_to_hand(P0, "Flickerwisp", 3, 1)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::White, ManaCostShard::White],
            generic: 1,
        })
        .id()
}

/// Ancient Tomb's `{C}{C}` costs 2 life. A painless dual covers `{1}` on its
/// own, so auto-pay taps the dual and never activates the Tomb.
#[test]
fn autotap_prefers_painless_dual_to_ancient_tomb_for_one_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = add_ancient_tomb(&mut scenario);
    let tundra = add_tundra(&mut scenario);
    let sol_ring = sol_ring_in_hand(&mut scenario);

    let outcome = scenario.build().cast(sol_ring).resolve();

    outcome.assert_zone(&[sol_ring], Zone::Battlefield);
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
    let tomb = add_ancient_tomb(&mut scenario);
    let tundra = add_tundra(&mut scenario);
    let plateau = add_plateau(&mut scenario);
    let mind_stone = mind_stone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mind_stone).resolve();

    outcome.assert_zone(&[mind_stone], Zone::Battlefield);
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
    let tomb = add_ancient_tomb(&mut scenario);
    let tundra = add_tundra(&mut scenario);
    let mind_stone = mind_stone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mind_stone).resolve();

    outcome.assert_zone(&[mind_stone], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
    assert!(outcome.state().objects[&tomb].tapped);
    assert!(!outcome.state().objects[&tundra].tapped);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// `{3}` needs Ancient Tomb, but the Tomb and Tundra cover it. Hall of the
/// Bandit Lord's single `{C}` costs 3 life and is never spent first, so it
/// stays untapped.
#[test]
fn autotap_pairs_ancient_tomb_with_a_painless_dual_before_a_pay_life_land() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tundra = add_tundra(&mut scenario);
    let tomb = add_ancient_tomb(&mut scenario);
    let hall = add_hall_of_the_bandit_lord(&mut scenario);
    let worn_powerstone = worn_powerstone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(worn_powerstone).resolve();

    outcome.assert_zone(&[worn_powerstone], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
    assert!(outcome.state().objects[&tomb].tapped);
    assert!(outcome.state().objects[&tundra].tapped);
    assert!(!outcome.state().objects[&hall].tapped);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// `{3}` with a Forest and two Ancient Tombs: one Tomb plus the Forest pays it
/// exactly, so the second Tomb stays untapped.
#[test]
fn autotap_spends_one_ancient_tomb_and_a_forest_for_three_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let first_tomb = add_ancient_tomb(&mut scenario);
    let second_tomb = add_ancient_tomb(&mut scenario);
    let worn_powerstone = worn_powerstone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(worn_powerstone).resolve();

    outcome.assert_zone(&[worn_powerstone], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
    assert!(outcome.state().objects[&forest].tapped);
    let tapped_tombs = [first_tomb, second_tomb]
        .iter()
        .filter(|tomb| outcome.state().objects[tomb].tapped)
        .count();
    assert_eq!(tapped_tombs, 1);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// A large board: Endless One with X = 399 and a Forest plus 200 Ancient
/// Tombs. The Forest and 199 Tombs pay it exactly and one Tomb stays untapped.
#[test]
fn autotap_spends_the_fewest_ancient_tombs_on_a_large_board() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, 1000);
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let tombs: Vec<ObjectId> = (0..200).map(|_| add_ancient_tomb(&mut scenario)).collect();
    let endless_one = scenario
        .add_creature_to_hand_from_oracle(P0, "Endless One", 0, 0, ENDLESS_ONE_ORACLE)
        .with_subtypes(vec!["Eldrazi"])
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::X],
            generic: 0,
        })
        .id();

    let outcome = scenario.build().cast(endless_one).x(399).resolve();

    outcome.assert_zone(&[endless_one], Zone::Battlefield);
    outcome.assert_life_delta(P0, -398);
    assert!(outcome.state().objects[&forest].tapped);
    let untapped_tombs = tombs
        .iter()
        .filter(|tomb| !outcome.state().objects[tomb].tapped)
        .count();
    assert_eq!(untapped_tombs, 1);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// Azorius Signet makes two mana but spends one to activate, so the Forest and
/// the Signet make only two of Worn Powerstone's `{3}`. Ancient Tomb and the
/// Forest pay it, and the Signet stays untapped.
#[test]
fn autotap_does_not_count_a_signet_activation_cost_as_generic_mana() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let tomb = add_ancient_tomb(&mut scenario);
    let signet = scenario
        .add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE)
        .id();
    let worn_powerstone = worn_powerstone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(worn_powerstone).resolve();

    outcome.assert_zone(&[worn_powerstone], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
    assert!(outcome.state().objects[&tomb].tapped);
    assert!(outcome.state().objects[&forest].tapped);
    assert!(!outcome.state().objects[&signet].tapped);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// Azorius Signet pays `{W}{U}` and needs `{1}` of its own, so a `{1}{W}{U}`
/// spell needs three mana from the lands and the Signet together. Ancient Tomb's
/// `{C}{C}` pays one generic mana and helps fund the Signet.
#[test]
fn autotap_leaves_mana_for_a_signet_activation_cost_that_pays_colored_mana() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    add_ancient_tomb(&mut scenario);
    scenario
        .add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE)
        .id();
    let mage = reflector_mage_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mage).resolve();

    outcome.assert_zone(&[mage], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
}

/// CR 605.3a + CR 601.2g: Azorius Signet and any two basics pay `{1}{W}{U}`: one
/// basic pays the Signet's `{1}`, and its `{W}{U}` and the other basic pay the
/// spell, whichever colours the basics make and whichever permanent came first.
#[test]
fn autotap_pays_with_a_signet_and_any_two_basics() {
    use ManaColor::{Blue, Green, White};
    let mut unpaid = Vec::new();
    for basics in [
        [Green, Green],
        [White, Blue],
        [Blue, White],
        [White, White],
        [Blue, Blue],
        [White, Green],
        [Green, White],
        [Blue, Green],
        [Green, Blue],
    ] {
        for signet_first in [false, true] {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            let add_signet = |scenario: &mut GameScenario| {
                scenario.add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE);
            };
            if signet_first {
                add_signet(&mut scenario);
            }
            for color in basics {
                scenario.add_basic_land(P0, color);
            }
            if !signet_first {
                add_signet(&mut scenario);
            }
            let mage = reflector_mage_in_hand(&mut scenario);
            let paid = scenario
                .build()
                .cast(mage)
                .try_resolve()
                .is_ok_and(|outcome| outcome.state().objects[&mage].zone == Zone::Battlefield);
            if !paid {
                unpaid.push((basics, signet_first));
            }
        }
    }
    assert!(unpaid.is_empty(), "auto-pay fails with {unpaid:?}");
}

/// Two Forests fund a `{1}{W}{U}` spell with the Signet: one pays the Signet's
/// `{1}`, the other the spell's. Ancient Tomb is not needed.
#[test]
fn autotap_funds_a_signet_from_basics_before_ancient_tomb() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    scenario.add_basic_land(P0, ManaColor::Green);
    let tomb = add_ancient_tomb(&mut scenario);
    scenario.add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE);
    let mage = reflector_mage_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mage).resolve();

    outcome.assert_zone(&[mage], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// With `{W}` floating, the Forest and the Signet pay the rest of Reflector Mage.
#[test]
fn autotap_funds_a_signet_from_a_basic_when_white_mana_is_floating() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    let tomb = add_ancient_tomb(&mut scenario);
    scenario.add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE);
    let mage = reflector_mage_in_hand(&mut scenario);
    scenario.with_mana_pool(P0, vec![floating_mana(ManaType::White)]);

    let outcome = scenario.build().cast(mage).resolve();

    outcome.assert_zone(&[mage], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// With `{G}` floating, a `{2}{W}{U}` spell needs both of the Signet's mana and
/// one more, so the Forest cannot also cover the Signet's `{1}`. Ancient Tomb can.
#[test]
fn autotap_leaves_mana_for_a_signet_activation_cost_when_green_mana_is_floating() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    add_ancient_tomb(&mut scenario);
    scenario.add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE);
    let spell = scenario
        .add_creature_to_hand(P0, "Four-Mana Creature", 2, 3)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::White, ManaCostShard::Blue],
            generic: 2,
        })
        .id();
    scenario.with_mana_pool(P0, vec![floating_mana(ManaType::Green)]);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
}

/// Two Forests fund both Signets, whose four mana pay Ral Zarek's `{2}{U}{R}`.
#[test]
fn autotap_funds_two_signets_from_basics_before_ancient_tomb() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    scenario.add_basic_land(P0, ManaColor::Green);
    let tomb = add_ancient_tomb(&mut scenario);
    scenario.add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE);
    scenario.add_artifact_from_oracle(P0, "Boros Signet", BOROS_SIGNET_ORACLE);
    let spell = scenario
        .add_creature_to_hand(P0, "Four-Mana Creature", 2, 3)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue, ManaCostShard::Red],
            generic: 2,
        })
        .id();

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// The Forests pay for the Signet, and the Signet's mana pays for Mystic Gate.
#[test]
fn autotap_funds_a_filter_land_through_a_signet_before_ancient_tomb() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    scenario.add_basic_land(P0, ManaColor::Green);
    let tomb = add_ancient_tomb(&mut scenario);
    scenario.add_artifact_from_oracle(P0, "Azorius Signet", AZORIUS_SIGNET_ORACLE);
    scenario.add_land_from_oracle(P0, "Mystic Gate", MYSTIC_GATE_ORACLE);
    let spell = flickerwisp_in_hand(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// Mystic Gate and two basics pay `{1}{W}{W}` without Ancient Tomb: the Island
/// pays the Gate's `{W/U}` and the Forest the generic mana.
#[test]
fn autotap_funds_a_filter_land_from_basics_before_ancient_tomb() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    scenario.add_basic_land(P0, ManaColor::Blue);
    let tomb = add_ancient_tomb(&mut scenario);
    scenario.add_land_from_oracle(P0, "Mystic Gate", MYSTIC_GATE_ORACLE);
    let spell = flickerwisp_in_hand(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// Mystic Gate makes `{W}{W}` for `{W/U}`, which only the Island can pay, so
/// Ancient Tomb pays the generic mana and the Island stays free for the Gate.
#[test]
fn autotap_leaves_the_island_for_a_filter_land_activation_cost() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Blue);
    add_ancient_tomb(&mut scenario);
    scenario.add_land_from_oracle(P0, "Mystic Gate", MYSTIC_GATE_ORACLE);
    let spell = flickerwisp_in_hand(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
}

/// Two pay-life lands cost the same 2 life as one Ancient Tomb. The Tomb pays
/// Mind Stone's `{2}` alone and leaves both five-color lands untapped.
#[test]
fn autotap_spends_ancient_tomb_before_two_pay_life_lands_for_the_same_life() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = add_ancient_tomb(&mut scenario);
    let confluences = [(); 2].map(|()| {
        scenario
            .add_land_from_oracle(P0, "Mana Confluence", MANA_CONFLUENCE_ORACLE)
            .id()
    });
    let mind_stone = mind_stone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mind_stone).resolve();

    outcome.assert_zone(&[mind_stone], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
    assert!(outcome.state().objects[&tomb].tapped);
    for confluence in confluences {
        assert!(!outcome.state().objects[&confluence].tapped);
    }
}

/// Furnace of Rath doubles Ancient Tomb's damage but not the life Mana
/// Confluence costs, so the Confluences pay `{2}` for less life.
#[test]
fn autotap_spends_pay_life_lands_when_ancient_tomb_damage_is_doubled() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_enchantment_from_oracle(P0, "Furnace of Rath", FURNACE_OF_RATH_ORACLE);
    let tomb = add_ancient_tomb(&mut scenario);
    for _ in 0..2 {
        scenario.add_land_from_oracle(P0, "Mana Confluence", MANA_CONFLUENCE_ORACLE);
    }
    let mind_stone = mind_stone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mind_stone).resolve();

    outcome.assert_zone(&[mind_stone], Zone::Battlefield);
    outcome.assert_life_delta(P0, -2);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// Glittering Stockpile's stash counter is no life cost, so it and a Forest pay
/// `{2}` before Ancient Tomb deals 2 damage.
#[test]
fn autotap_spends_a_counter_adding_artifact_before_ancient_tomb() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_basic_land(P0, ManaColor::Green);
    scenario.add_artifact_from_oracle(P0, "Glittering Stockpile", GLITTERING_STOCKPILE_ORACLE);
    let tomb = add_ancient_tomb(&mut scenario);
    let mind_stone = mind_stone_in_hand(&mut scenario);

    let outcome = scenario.build().cast(mind_stone).resolve();

    outcome.assert_zone(&[mind_stone], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// One pay-life land costs 1 life for `{1}`, less than Ancient Tomb's 2.
#[test]
fn autotap_spends_a_pay_life_land_before_ancient_tomb_for_one_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = add_ancient_tomb(&mut scenario);
    scenario.add_land_from_oracle(P0, "Mana Confluence", MANA_CONFLUENCE_ORACLE);
    let sol_ring = sol_ring_in_hand(&mut scenario);

    let outcome = scenario.build().cast(sol_ring).resolve();

    outcome.assert_zone(&[sol_ring], Zone::Battlefield);
    outcome.assert_life_delta(P0, -1);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// Hall of the Bandit Lord's `{C}` costs 3 life to activate. A single-mana
/// colorless land row with a penalty is not a free generic filler, so a
/// painless dual pays `{1}` instead.
#[test]
fn autotap_prefers_painless_dual_to_a_pay_life_colorless_land() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let hall = add_hall_of_the_bandit_lord(&mut scenario);
    let tundra = add_tundra(&mut scenario);
    let sol_ring = sol_ring_in_hand(&mut scenario);

    let outcome = scenario.build().cast(sol_ring).resolve();

    outcome.assert_zone(&[sol_ring], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&tundra].tapped);
    assert!(!outcome.state().objects[&hall].tapped);
}

/// Raise the Alarm's `{1}{W}`: one dual pays `{W}` and the other pays `{1}`,
/// so Ancient Tomb is not activated.
#[test]
fn autotap_prefers_painless_duals_to_ancient_tomb_for_raise_the_alarm() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tomb = add_ancient_tomb(&mut scenario);
    let tundra = add_tundra(&mut scenario);
    let plateau = add_plateau(&mut scenario);
    let spell = raise_the_alarm(&mut scenario);

    let outcome = scenario.build().cast(spell).resolve();

    outcome.assert_zone(&[spell], Zone::Graveyard);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&tundra].tapped);
    assert!(outcome.state().objects[&plateau].tapped);
    assert!(!outcome.state().objects[&tomb].tapped);
}

/// Wastes' `{C}` is a painless color-locked source, so it still pays `{1}`
/// ahead of a dual that could make colored mana.
#[test]
fn autotap_spends_wastes_before_a_painless_dual_for_generic() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let tundra = add_tundra(&mut scenario);
    let wastes = scenario
        .add_land_from_oracle(P0, "Wastes", WASTES_ORACLE)
        .as_basic()
        .id();
    let sol_ring = sol_ring_in_hand(&mut scenario);

    let outcome = scenario.build().cast(sol_ring).resolve();

    outcome.assert_zone(&[sol_ring], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&wastes].tapped);
    assert!(!outcome.state().objects[&tundra].tapped);
}

/// An activated ability's cost is paid from every mana row, sacrifice rows
/// included. Elixir of Immortality's `{2}` taps the Forest and sacrifices one
/// Eldrazi Spawn, not both.
#[test]
fn autotap_taps_a_forest_before_sacrificing_a_second_eldrazi_spawn() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let first_spawn = add_eldrazi_spawn(&mut scenario);
    let second_spawn = add_eldrazi_spawn(&mut scenario);
    let elixir = scenario
        .add_artifact_from_oracle(P0, "Elixir of Immortality", ELIXIR_OF_IMMORTALITY_ORACLE)
        .id();
    let mut runner = scenario.build();

    let outcome = runner.activate(elixir, 0).resolve();

    outcome.assert_life_delta(P0, 5);
    assert!(outcome.state().objects[&forest].tapped);
    let surviving_spawns = [first_spawn, second_spawn]
        .iter()
        .filter(|spawn| outcome.state().battlefield.contains(spawn))
        .count();
    assert_eq!(surviving_spawns, 1);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// A Treasure (`{T}, Sacrifice this token: Add one mana of any color.`) never
/// comes back once sacrificed. Elixir of Immortality's `{2}` is paid by
/// Ancient Tomb alone rather than by the Forest and the Treasure.
#[test]
fn autotap_spends_ancient_tomb_before_sacrificing_a_treasure() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let treasure = {
        let mut builder = scenario.add_artifact_from_oracle(P0, "Treasure", "");
        builder.with_subtypes(vec!["Treasure"]);
        for ability in predefined_token_abilities("Treasure") {
            builder.with_ability_definition(ability);
        }
        builder.id()
    };
    let tomb = add_ancient_tomb(&mut scenario);
    let elixir = scenario
        .add_artifact_from_oracle(P0, "Elixir of Immortality", ELIXIR_OF_IMMORTALITY_ORACLE)
        .id();
    let mut runner = scenario.build();

    let outcome = runner.activate(elixir, 0).resolve();

    // Elixir gains 5 life; the Tomb deals 2.
    outcome.assert_life_delta(P0, 3);
    assert!(outcome.state().objects[&tomb].tapped);
    assert!(!outcome.state().objects[&forest].tapped);
    outcome.assert_zone(&[treasure], Zone::Battlefield);
    assert_eq!(outcome.state().players[0].mana_pool.total(), 0);
}

/// Aether Spellbomb's `{1}` draw ability is paid by the Forest, so the
/// Eldrazi Spawn survives.
#[test]
fn autotap_taps_a_forest_before_sacrificing_an_eldrazi_spawn() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_card_to_library_top(P0, "Plains");
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let spawn = add_eldrazi_spawn(&mut scenario);
    let spellbomb = scenario
        .add_artifact_from_oracle(P0, "Aether Spellbomb", AETHER_SPELLBOMB_ORACLE)
        .id();
    let mut runner = scenario.build();

    let outcome = runner.activate(spellbomb, 1).resolve();

    outcome.assert_hand_drawn(P0, 1);
    assert!(outcome.state().objects[&forest].tapped);
    outcome.assert_zone(&[spawn], Zone::Battlefield);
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
    let sol_ring = sol_ring_in_hand(&mut scenario);

    let outcome = scenario.build().cast(sol_ring).resolve();

    outcome.assert_zone(&[sol_ring], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&citadel].tapped);
    assert!(!outcome.state().objects[&tundra].tapped);
    assert!(outcome.events().iter().any(|event| {
        matches!(event, GameEvent::ManaAdded { source_id, mana_type: ManaType::Colorless, .. }
            if *source_id == citadel)
    }));
}

/// Savannah Lions' `{W}` can come from Plateau or Tarnished Citadel's 3-damage
/// any-color row; auto-pay taps the painless Plateau.
#[test]
fn autotap_prefers_painless_dual_to_tarnished_citadel_colored_row() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let citadel = scenario
        .add_land_from_oracle(P0, "Tarnished Citadel", TARNISHED_CITADEL_ORACLE)
        .id();
    let plateau = add_plateau(&mut scenario);
    let savannah_lions = scenario
        .add_creature_to_hand(P0, "Savannah Lions", 2, 1)
        .with_subtypes(vec!["Cat"])
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::White],
            generic: 0,
        })
        .id();

    let outcome = scenario.build().cast(savannah_lions).resolve();

    outcome.assert_zone(&[savannah_lions], Zone::Battlefield);
    outcome.assert_life_delta(P0, 0);
    assert!(outcome.state().objects[&plateau].tapped);
    assert!(!outcome.state().objects[&citadel].tapped);
}
