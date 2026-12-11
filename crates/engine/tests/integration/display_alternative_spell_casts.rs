//! Integration tests for `engine::game::casting::display_alternative_spell_casts`.

use crate::support::shared_card_db;
use engine::game::casting::display_alternative_spell_casts;
use engine::game::game_object::BackFaceData;
use engine::game::scenario::{GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::ability::{AbilityDefinition, AbilityKind, Effect, QuantityExpr, TargetFilter};
use engine::types::card::LayoutKind;
use engine::types::card_type::CoreType;
use engine::types::mana::{ManaCost, ManaCostShard};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

/// CR 601.2b + CR 601.2f + CR 702.37c + CR 702.74a + CR 702.119a + CR 702.160a +
/// CR 702.168b + CR 709.3 + CR 720.3a:
/// `display_alternative_spell_casts` prices Morph {3} (with cost increases and
/// face-down reductions like Dream Chisel), Prototype, Evoke, Emerge (including
/// minimum-cost floors like Trinisphere), Disguise, Omen, and Split back faces
/// without requiring mana in the pool.
#[test]
fn display_alternative_spell_casts_prices_face_down_and_prototype_with_modifiers() {
    // 1. Willbender Morph {3}: sorcery-speed, modified by Dream Chisel and Sphere of Resistance.
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let willbender = scenario
        .add_creature_to_hand_from_oracle(
            P0,
            "Willbender",
            1,
            2,
            "Morph {1}{U} (You may cast this card face down as a 2/2 creature for {3}. Turn it face up any time for its morph cost.)\nWhen this creature is turned face up, change the target of target spell or ability with a single target.",
        )
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 1,
        })
        .id();
    let runner = scenario.build();
    let casts = display_alternative_spell_casts(runner.state(), P0, willbender);
    assert_eq!(casts.len(), 1);
    assert_eq!(casts[0].mana_cost, ManaCost::generic(3));
    assert!(!casts[0].instant_speed);

    // Dream Chisel reduces face-down creature spells by {1}.
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let willbender = scenario
        .add_creature_to_hand_from_oracle(
            P0,
            "Willbender",
            1,
            2,
            "Morph {1}{U} (You may cast this card face down as a 2/2 creature for {3}. Turn it face up any time for its morph cost.)",
        )
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 1,
        })
        .id();
    scenario.add_artifact_from_oracle(
        P0,
        "Dream Chisel",
        "Face-down creature spells you cast cost {1} less to cast.",
    );
    let runner = scenario.build();
    let casts = display_alternative_spell_casts(runner.state(), P0, willbender);
    assert_eq!(casts[0].mana_cost, ManaCost::generic(2));

    // Sphere of Resistance increases face-down spells by {1}.
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let willbender = scenario
        .add_creature_to_hand_from_oracle(
            P0,
            "Willbender",
            1,
            2,
            "Morph {1}{U} (You may cast this card face down as a 2/2 creature for {3}. Turn it face up any time for its morph cost.)",
        )
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 1,
        })
        .id();
    scenario.add_artifact_from_oracle(P1, "Sphere of Resistance", "Spells cost {1} more to cast.");
    let runner = scenario.build();
    let casts = display_alternative_spell_casts(runner.state(), P0, willbender);
    assert_eq!(casts[0].mana_cost, ManaCost::generic(4));

    // 2. Prototype (Phyrexian Fleshgorger): prices Prototype {1}{B}{B}.
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let fleshgorger = scenario
        .add_creature_to_hand_from_oracle(
            P0,
            "Phyrexian Fleshgorger",
            7,
            5,
            "Prototype {1}{B}{B} — 3/3 (You may cast this spell with different mana cost, color, and size. It keeps its abilities and types.)\nMenace, lifelink",
        )
        .with_mana_cost(ManaCost::generic(7))
        .id();
    let runner = scenario.build();
    let casts = display_alternative_spell_casts(runner.state(), P0, fleshgorger);
    assert_eq!(casts.len(), 1);
    assert_eq!(
        casts[0].mana_cost,
        ManaCost::Cost {
            shards: vec![ManaCostShard::Black, ManaCostShard::Black],
            generic: 1,
        }
    );

    // 3. Unpayable vs payable non-mana Evoke (Fury).
    let fury_board = |with_red_card: bool| {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let fury = scenario
            .add_creature_to_hand_from_oracle(
                P0,
                "Fury",
                3,
                3,
                "Double strike\nEvoke—Exile a red card from your hand.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red, ManaCostShard::Red],
                generic: 3,
            })
            .id();
        if with_red_card {
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Lightning Bolt",
                    true,
                    "Lightning Bolt deals 3 damage to any target.",
                )
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 0,
                });
        }
        let runner = scenario.build();
        (runner.state().clone(), fury)
    };
    let (state_unpayable, fury) = fury_board(false);
    assert!(
        display_alternative_spell_casts(&state_unpayable, P0, fury).is_empty(),
        "Fury with no other red card in hand cannot pay Evoke"
    );
    let (state_payable, fury) = fury_board(true);
    let casts = display_alternative_spell_casts(&state_payable, P0, fury);
    assert_eq!(casts.len(), 1);
    assert_eq!(casts[0].mana_cost, ManaCost::NoCost);

    // 4. Emerge + Trinisphere cost floor (CR 702.119a + CR 601.2f): Elder Deep-Fiend
    //    ({8}, Emerge {5}{U}{U}) offers no Emerge cast with an empty board, prices
    //    sacrificing an MV-5 creature at {U}{U}, and applies Trinisphere's {3}
    //    minimum floor last to yield {1}{U}{U}.
    let db = shared_card_db().expect("integration card fixture must be available");
    let emerge_board = |with_fodder: bool, with_trinisphere: bool| {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let fiend = scenario.add_real_card(P0, "Elder Deep-Fiend", Zone::Hand, db);
        if with_fodder {
            scenario
                .add_creature(P0, "MV Five Fodder", 4, 4)
                .with_mana_cost(ManaCost::generic(5));
        }
        if with_trinisphere {
            scenario.add_real_card(P1, "Trinisphere", Zone::Battlefield, db);
        }
        let runner = scenario.build();
        (runner.state().clone(), fiend)
    };
    let (state_no_fodder, fiend) = emerge_board(false, false);
    assert!(
        display_alternative_spell_casts(&state_no_fodder, P0, fiend).is_empty(),
        "Emerge without an eligible creature offers no cast"
    );
    let (state_emerge, fiend) = emerge_board(true, false);
    let casts = display_alternative_spell_casts(&state_emerge, P0, fiend);
    assert_eq!(casts.len(), 1);
    assert_eq!(
        casts[0].mana_cost,
        ManaCost::Cost {
            shards: vec![ManaCostShard::Blue, ManaCostShard::Blue],
            generic: 0,
        }
    );
    assert!(casts[0].instant_speed);
    let (state_floor, fiend) = emerge_board(true, true);
    let casts = display_alternative_spell_casts(&state_floor, P0, fiend);
    assert_eq!(casts.len(), 1);
    assert_eq!(
        casts[0].mana_cost,
        ManaCost::Cost {
            shards: vec![ManaCostShard::Blue, ManaCostShard::Blue],
            generic: 1,
        },
        "Trinisphere floor must apply after Emerge reduction"
    );
    assert!(casts[0].instant_speed);

    // 5. Disguise (CR 702.168b): Printlifter Ooze offers face-down {3}.
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let ooze = scenario.add_real_card(P0, "Printlifter Ooze", Zone::Hand, db);
    let runner = scenario.build();
    let casts = display_alternative_spell_casts(runner.state(), P0, ooze);
    assert_eq!(casts.len(), 1);
    assert_eq!(casts[0].mana_cost, ManaCost::generic(3));
    assert!(!casts[0].instant_speed);

    // 6. Omen (CR 720.3a) & Split (CR 709.3) alternative faces.
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let omen_creature = scenario
        .add_creature_to_hand(P0, "Omen Dragon", 5, 5)
        .with_mana_cost(ManaCost::generic(5))
        .id();
    let split_card = scenario
        .add_spell_to_hand_from_oracle(P0, "Half A", false, "Draw a card.")
        .with_mana_cost(ManaCost::generic(4))
        .id();
    let mut state = scenario.build().state().clone();
    let mut omen_back = BackFaceData {
        name: "Dragon Omen".to_string(),
        mana_cost: ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        },
        layout_kind: Some(LayoutKind::Omen),
        ..BackFaceData::default()
    };
    omen_back.card_types.core_types.push(CoreType::Instant);
    omen_back.card_types.subtypes.push("Omen".to_string());
    omen_back.abilities.push(AbilityDefinition::new(
        AbilityKind::Spell,
        Effect::Draw {
            count: QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        },
    ));
    state.objects.get_mut(&omen_creature).unwrap().back_face = Some(omen_back);

    let mut split_back = BackFaceData {
        name: "Half B".to_string(),
        mana_cost: ManaCost::Cost {
            shards: vec![ManaCostShard::Black, ManaCostShard::Black],
            generic: 1,
        },
        layout_kind: Some(LayoutKind::Split),
        ..BackFaceData::default()
    };
    split_back.card_types.core_types.push(CoreType::Sorcery);
    split_back.abilities.push(AbilityDefinition::new(
        AbilityKind::Spell,
        Effect::Draw {
            count: QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        },
    ));
    state.objects.get_mut(&split_card).unwrap().back_face = Some(split_back);

    let omen_casts = display_alternative_spell_casts(&state, P0, omen_creature);
    assert_eq!(omen_casts.len(), 1);
    assert_eq!(
        omen_casts[0].mana_cost,
        ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        }
    );
    assert!(omen_casts[0].instant_speed);

    let split_casts = display_alternative_spell_casts(&state, P0, split_card);
    assert_eq!(split_casts.len(), 1);
    assert_eq!(
        split_casts[0].mana_cost,
        ManaCost::Cost {
            shards: vec![ManaCostShard::Black, ManaCostShard::Black],
            generic: 1,
        }
    );
    assert!(!split_casts[0].instant_speed);
}
