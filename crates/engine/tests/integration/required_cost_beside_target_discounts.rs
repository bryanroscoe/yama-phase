//! CR 601.2f-h + CR 118.3 + CR 119.4: a spell's total is locked in with the
//! target-dependent discounts of its chosen targets (Killian, Ink Duelist's
//! "Spells you cast that target a creature cost {2} less to cast"), but its
//! required additional cost is still paid beside that total: the life it pays
//! and the permanent it sacrifices can't also pay for the mana.
//!
//! Each board is judged through the offer (`legal_actions`) and the
//! castability authority behind it (`can_cast_object_now`), which must agree,
//! beside a control one resource away.
//!
//! Oracle text verified against Scryfall: Fling, Fumarole, Killian, Ink
//! Duelist, K'rrik, Son of Yawgmoth, Phyrexian Altar, Festival of Embers,
//! Songcrafter Mage, Water Whip, Sphere of Resistance and Terror of the Peaks.

use engine::ai_support::legal_actions;
use engine::game::casting::can_cast_object_now;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::types::ability::{ContinuousModification, Duration, TargetFilter};
use engine::types::actions::GameAction;
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
use engine::types::phase::Phase;

const FLING: &str = "As an additional cost to cast this spell, sacrifice a creature.\nFling deals damage equal to the sacrificed creature's power to any target.";
const FUMAROLE: &str =
    "As an additional cost to cast this spell, pay 3 life.\nDestroy target creature and target land.";
const KILLIAN: &str = "Lifelink\nMenace (This creature can't be blocked except by two or more creatures.)\nSpells you cast that target a creature cost {2} less to cast.";
const KRRIK: &str = "({B/P} can be paid with either {B} or 2 life.)\nLifelink\nFor each {B} in a cost, you may pay 2 life rather than pay that mana.\nWhenever you cast a black spell, put a +1/+1 counter on K'rrik.";
const PHYREXIAN_ALTAR: &str = "Sacrifice a creature: Add one mana of any color.";
const WATER_WHIP: &str = "As an additional cost to cast this spell, waterbend {5}. (While paying a waterbend cost, you can tap your artifacts and creatures to help. Each one pays for {1}.)\nReturn up to two target creatures to their owners' hands. Draw two cards.";
const SPHERE_OF_RESISTANCE: &str = "Spells cost {1} more to cast.";
const TERROR_OF_THE_PEAKS: &str = "Flying\nSpells your opponents cast that target this creature cost an additional 3 life to cast.\nWhenever another creature you control enters, this creature deals damage equal to that creature's power to any target.";
const FESTIVAL_OF_EMBERS: &str = "During your turn, you may cast instant and sorcery spells from your graveyard by paying 1 life in addition to their other costs.\nIf a card or token would be put into your graveyard from anywhere, exile it instead.\n{1}{R}: Sacrifice this enchantment.";

/// The offer and the castability authority agree on `spell`, and that answer
/// is returned.
fn castable(runner: &GameRunner, spell: ObjectId) -> bool {
    let offered = legal_actions(runner.state())
        .iter()
        .any(|a| matches!(a, GameAction::CastSpell { object_id, .. } if *object_id == spell));
    assert_eq!(
        offered,
        can_cast_object_now(runner.state(), P0, spell),
        "the offer and the castability authority must agree"
    );
    offered
}

/// Fling under Killian, Killian the only creature, Phyrexian Altar beside it,
/// and `mountains` Mountains; an opposing creature to aim at.
fn fling_board(mountains: usize) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let fling = scenario
        .add_spell_to_hand_from_oracle(P0, "Fling", true, FLING)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        })
        .id();
    scenario.add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN);
    scenario.add_artifact_from_oracle(P0, "Phyrexian Altar", PHYREXIAN_ALTAR);
    for _ in 0..mountains {
        scenario.add_basic_land(P0, ManaColor::Red);
    }
    scenario.add_creature(P1, "Grizzly Bears", 2, 2);
    (scenario.build(), fling)
}

/// CR 118.3 + CR 601.2g-h: Killian is the only creature, so it is both Fling's
/// sacrifice and the only creature Phyrexian Altar could turn into the {R}
/// Killian's discount leaves. It can't be both.
#[test]
fn fling_cant_sacrifice_killian_twice() {
    let (runner, fling) = fling_board(0);
    assert!(!castable(&runner, fling));
}

/// Control: a Mountain pays the {R}, and Killian is the sacrifice.
#[test]
fn fling_with_a_mountain_sacrifices_killian_once() {
    let (runner, fling) = fling_board(1);
    assert!(castable(&runner, fling));
}

/// Fumarole under Killian (aimed at a creature: {1}{B}{R}) with K'rrik's
/// permission to pay its {B} with 2 life, two Mountains and `life` life; an
/// opposing creature and land to aim at, and `crowd` more of each.
fn fumarole_board(life: i32, crowd: usize) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let fumarole = scenario
        .add_spell_to_hand_from_oracle(P0, "Fumarole", false, FUMAROLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Black, ManaCostShard::Red],
            generic: 3,
        })
        .id();
    scenario.add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN);
    scenario.add_creature_from_oracle(P0, "K'rrik, Son of Yawgmoth", 2, 2, KRRIK);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_basic_land(P0, ManaColor::Red);
    for _ in 0..=crowd {
        scenario.add_creature(P1, "Grizzly Bears", 2, 2);
        scenario.add_basic_land(P1, ManaColor::Green);
    }
    (scenario.build(), fumarole)
}

/// CR 119.4 + CR 601.2h: the required 3 life and K'rrik's 2 life for the {B}
/// come out of one total: 5, more than 4.
#[test]
fn fumarole_cant_pay_its_life_and_krriks_from_four() {
    let (runner, fumarole) = fumarole_board(4, 0);
    assert!(!castable(&runner, fumarole));
}

/// Control: at 5 life both are paid, down to exactly 0 (CR 119.4).
#[test]
fn fumarole_pays_its_life_and_krriks_from_five() {
    let (runner, fumarole) = fumarole_board(5, 0);
    assert!(castable(&runner, fumarole));
}

/// Fumarole in the graveyard under Festival of Embers, which adds 1 life to its
/// cost, with Killian, K'rrik, two Mountains and `life` life; an opposing
/// creature and land to aim at.
fn festival_board(life: i32) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let mut builder = scenario.add_spell_to_graveyard(P0, "Fumarole", false);
    builder.from_oracle_text(FUMAROLE);
    builder.with_mana_cost(ManaCost::Cost {
        shards: vec![ManaCostShard::Black, ManaCostShard::Red],
        generic: 3,
    });
    let fumarole = builder.id();
    scenario.add_enchantment_from_oracle(P0, "Festival of Embers", FESTIVAL_OF_EMBERS);
    scenario.add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN);
    scenario.add_creature_from_oracle(P0, "K'rrik, Son of Yawgmoth", 2, 2, KRRIK);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_creature(P1, "Grizzly Bears", 2, 2);
    scenario.add_basic_land(P1, ManaColor::Green);
    (scenario.build(), fumarole)
}

/// CR 601.2f + CR 119.4: cast from the graveyard, Fumarole commits 3 life,
/// Festival's 1 and K'rrik's 2 for the {B}: 6, more than 5.
#[test]
fn a_permissions_life_is_reserved_with_the_spells() {
    let (runner, fumarole) = festival_board(5);
    assert!(!castable(&runner, fumarole));
}

/// Control: at 6 life all three are paid.
#[test]
fn a_permissions_life_is_paid_from_six() {
    let (runner, fumarole) = festival_board(6);
    assert!(castable(&runner, fumarole));
}

/// CR 119.4 + CR 601.2f-h: with 65 opposing creatures and 65 opposing lands,
/// more target assignments than the pricing judges one by one, the spell is
/// judged at its best total with the required cost's life still reserved: not
/// castable at 4 life.
#[test]
fn a_crowded_board_still_reserves_the_required_life() {
    let (runner, fumarole) = fumarole_board(4, 64);
    assert!(!castable(&runner, fumarole));
}

/// Control: the same crowd at 5 life.
#[test]
fn a_crowded_board_pays_the_required_life_from_five() {
    let (runner, fumarole) = fumarole_board(5, 64);
    assert!(castable(&runner, fumarole));
}

/// Fumarole in the graveyard with harmonize at its mana cost (as Songcrafter
/// Mage grants it), Killian tapped, a Swamp, a Mountain and an untapped 1/1;
/// an opposing creature and land to aim at. `life` life.
fn harmonize_board(life: i32) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let mut builder = scenario.add_spell_to_graveyard(P0, "Fumarole", false);
    builder.from_oracle_text(FUMAROLE);
    builder.with_mana_cost(ManaCost::Cost {
        shards: vec![ManaCostShard::Black, ManaCostShard::Red],
        generic: 3,
    });
    let fumarole = builder.id();
    let mage = scenario.add_creature(P0, "Songcrafter Mage", 3, 3).id();
    let killian = scenario
        .add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN)
        .id();
    scenario.add_vanilla(P0, 1, 1);
    scenario.add_basic_land(P0, ManaColor::Black);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_creature(P1, "Grizzly Bears", 2, 2);
    scenario.add_basic_land(P1, ManaColor::Green);
    let mut runner = scenario.build();
    let state = runner.state_mut();
    state.objects.get_mut(&killian).expect("Killian").tapped = true;
    state.objects.get_mut(&mage).expect("the Mage").tapped = true;
    // CR 702.180a: harmonize granted at the card's mana cost.
    state.add_transient_continuous_effect(
        mage,
        P0,
        Duration::UntilEndOfTurn,
        TargetFilter::SpecificObject { id: fumarole },
        vec![ContinuousModification::AddKeyword {
            keyword: Keyword::Harmonize(ManaCost::SelfManaCost),
        }],
        None,
    );
    state.layers_dirty.mark_full();
    (runner, fumarole)
}

/// CR 702.180a + CR 601.2f: Killian's discount leaves {1}{B}{R}; the Swamp and
/// Mountain pay the colors and harmonize taps the 1/1 for the {1}. The
/// required 3 life is paid from 20.
#[test]
fn harmonize_pays_the_generic_a_target_discount_leaves() {
    let (runner, fumarole) = harmonize_board(20);
    assert!(castable(&runner, fumarole));
}

/// Water Whip under Killian (tapped, with shroud, so never one of its own
/// targets) and an opposing Sphere of Resistance,
/// with `islands` Islands and `life` life, against 100 opposing creatures
/// (each a Terror of the Peaks when `taxed`): more assignments of its "up to
/// two target creatures" than the pricing judges one by one.
fn water_whip_board(islands: usize, life: i32, taxed: bool) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let whip = scenario
        .add_spell_to_hand_from_oracle(P0, "Water Whip", false, WATER_WHIP)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue, ManaCostShard::Blue],
            generic: 0,
        })
        .id();
    let killian = scenario
        .add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN)
        .with_keyword(Keyword::Shroud)
        .id();
    scenario.add_artifact_from_oracle(P1, "Sphere of Resistance", SPHERE_OF_RESISTANCE);
    for _ in 0..islands {
        scenario.add_basic_land(P0, ManaColor::Blue);
    }
    for _ in 0..100 {
        if taxed {
            scenario.add_creature_from_oracle(P1, "Terror of the Peaks", 5, 4, TERROR_OF_THE_PEAKS);
        } else {
            scenario.add_creature(P1, "Grizzly Bears", 2, 2);
        }
    }
    let mut runner = scenario.build();
    runner
        .state_mut()
        .objects
        .get_mut(&killian)
        .expect("Killian")
        .tapped = true;
    (runner, whip)
}

/// CR 601.2f-h: past the assignment budget the lower bound still prices the
/// required waterbend {5} and the Sphere's tax: {4}{U}{U} at best, beyond two
/// Islands.
#[test]
fn past_the_cap_the_required_addition_and_tax_are_priced() {
    let (runner, whip) = water_whip_board(2, 20, false);
    assert!(!castable(&runner, whip));
}

/// Control, reaching the fallback: every creature Water Whip can target is a
/// Terror of the Peaks (Killian has shroud) and the caster has 2 life, so no
/// assignment is payable one by one (a target costs 3 life, and with no
/// target the {6}{U}{U} is beyond six Islands). Only the fallback's lower bound, which leaves out the life a
/// target imposes, finds {4}{U}{U} payable on six Islands, so the cast is
/// offered: past the budget the gate leans toward offering, and the payment
/// decides.
#[test]
fn past_the_cap_six_islands_pay_the_best_total() {
    let (runner, whip) = water_whip_board(6, 2, true);
    assert!(castable(&runner, whip));
}

/// Fumarole under Killian with K'rrik, two Mountains and `life` life, whose
/// only legal creature target is an opposing Terror of the Peaks (the caster's
/// own creatures have shroud); an opposing land to aim at.
fn terror_board(life: i32) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let fumarole = scenario
        .add_spell_to_hand_from_oracle(P0, "Fumarole", false, FUMAROLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Black, ManaCostShard::Red],
            generic: 3,
        })
        .id();
    scenario
        .add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN)
        .with_keyword(Keyword::Shroud);
    scenario
        .add_creature_from_oracle(P0, "K'rrik, Son of Yawgmoth", 2, 2, KRRIK)
        .with_keyword(Keyword::Shroud);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_creature_from_oracle(P1, "Terror of the Peaks", 5, 4, TERROR_OF_THE_PEAKS);
    scenario.add_basic_land(P1, ManaColor::Green);
    (scenario.build(), fumarole)
}

/// CR 601.2f + CR 119.4: aiming at Terror of the Peaks adds 3 life to the
/// required 3 and K'rrik's 2 for the {B}: 8, more than 5.
#[test]
fn a_targets_imposed_life_is_reserved() {
    let (runner, fumarole) = terror_board(5);
    assert!(!castable(&runner, fumarole));
}

/// Control: at 8 life all three are paid.
#[test]
fn a_targets_imposed_life_is_paid_from_eight() {
    let (runner, fumarole) = terror_board(8);
    assert!(castable(&runner, fumarole));
}
