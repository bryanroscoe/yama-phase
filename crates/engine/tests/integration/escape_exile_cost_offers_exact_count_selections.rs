//! CR 702.138a + CR 601.2h: escape's "exile N other cards from your graveyard"
//! is a fixed-count cost. Partial payments are not allowed, so the prompt
//! advertises exactly N, the AI decision contract offers only N-card
//! selections, and it admits every distinct N-card subset of the eligible
//! cards — including cards beyond the candidate sample's capped pool.

use engine::ai_support::AiDecisionContract;
use engine::game::scenario::{GameRunner, GameScenario, P0};
use engine::types::actions::GameAction;
use engine::types::game_state::{CastPaymentMode, PayCostKind, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaCost, ManaCostShard, ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::zones::{ExileCostSourceZone, Zone};

const UNDERWORLD_BREACH: &str = "Each nonland card in your graveyard has escape. The escape cost is equal to the card's mana cost plus exile three other cards from your graveyard. (You may cast cards from your graveyard for their escape cost.)\nAt the beginning of the end step, sacrifice this enchantment.";

const PAINBRINGER: &str = "{T}, Exile any number of cards from your graveyard: Target creature gets -X/-X until end of turn, where X is the number of cards exiled this way.";

/// Underworld Breach, a {B} creature card in the graveyard beside `fodder`
/// other cards, and one black mana.
fn breach_board(fodder: usize) -> (GameRunner, ObjectId, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let breach = scenario
        .add_enchantment_from_oracle(P0, "Underworld Breach", UNDERWORLD_BREACH)
        .id();
    let escapee = scenario
        .add_creature_to_graveyard(P0, "Escapee", 1, 1)
        .with_mana_cost(ManaCost::Cost {
            generic: 0,
            shards: vec![ManaCostShard::Black],
        })
        .id();
    for i in 0..fodder {
        scenario.add_creature_to_graveyard(P0, &format!("Fodder {i}"), 1, 1);
    }
    let mut runner = scenario.build();
    runner.state_mut().players[0].mana_pool.add(ManaUnit::new(
        ManaType::Black,
        ObjectId(0),
        false,
        vec![],
    ));
    (runner, breach, escapee)
}

/// Starts the escape cast and returns the graveyard exile prompt. CR 601.2b: a
/// card whose only graveyard cast mode is escape announces no casting-mode
/// choice and goes straight to its cost.
fn escape_exile_prompt(runner: &mut GameRunner, escapee: ObjectId) -> WaitingFor {
    let card_id = runner.state().objects[&escapee].card_id;
    let waiting = runner
        .act(GameAction::CastSpell {
            object_id: escapee,
            card_id,
            targets: vec![],
            payment_mode: CastPaymentMode::Auto,
        })
        .expect("the escape cast starts")
        .waiting_for;
    assert!(
        matches!(
            waiting,
            WaitingFor::PayCost {
                kind: PayCostKind::ExileFromZone {
                    zone: ExileCostSourceZone::Graveyard
                },
                ..
            }
        ),
        "expected escape's graveyard exile cost, got {waiting:?}"
    );
    waiting
}

fn select(cards: &[ObjectId]) -> GameAction {
    GameAction::SelectCards {
        cards: cards.to_vec(),
    }
}

fn offered_selection_sizes(contract: &AiDecisionContract) -> Vec<usize> {
    contract
        .candidates
        .iter()
        .filter_map(|candidate| match &candidate.action {
            GameAction::SelectCards { cards } => Some(cards.len()),
            _ => None,
        })
        .collect()
}

#[test]
fn escape_exile_cost_offers_exact_count_selections() {
    let (mut runner, breach, escapee) = breach_board(14);
    let WaitingFor::PayCost {
        choices,
        count,
        min_count,
        ..
    } = escape_exile_prompt(&mut runner, escapee)
    else {
        unreachable!("escape_exile_prompt asserts the prompt shape");
    };
    assert_eq!(count, 3);
    assert_eq!(
        min_count, 3,
        "a fixed-count exile cost admits no partial payment"
    );
    assert_eq!(choices.len(), 14);
    assert!(!choices.contains(&escapee));

    let state = runner.state();
    let contract = AiDecisionContract::issue(state, P0);
    let sizes = offered_selection_sizes(&contract);
    assert!(!sizes.is_empty(), "the contract offers exile selections");
    assert!(
        sizes.iter().all(|&size| size == 3),
        "only 3-card selections are offered, got sizes {sizes:?}"
    );

    // Cards past the capped candidate pool are never in the sample, but a
    // selection of them is still a legal payment.
    let beyond_pool = [choices[11], choices[12], choices[13]];
    assert!(!contract.candidates.iter().any(|candidate| matches!(
        &candidate.action,
        GameAction::SelectCards { cards } if cards.contains(&choices[13])
    )));
    assert!(contract.contains_action(state, &select(&beyond_pool)));
    assert!(contract.contains_action(state, &select(&[choices[13], choices[0], choices[7]])));

    let rejected: [(&str, Vec<ObjectId>); 6] = [
        ("empty", vec![]),
        ("too few", vec![choices[12], choices[13]]),
        (
            "too many",
            vec![choices[10], choices[11], choices[12], choices[13]],
        ),
        ("duplicate", vec![choices[12], choices[12], choices[13]]),
        ("the escaping card", vec![escapee, choices[12], choices[13]]),
        ("a battlefield card", vec![breach, choices[12], choices[13]]),
    ];
    for (label, cards) in rejected {
        assert!(
            !contract.contains_action(state, &select(&cards)),
            "{label} selection must be outside the contract"
        );
    }

    runner
        .act(select(&beyond_pool))
        .expect("the reducer accepts the selection the contract admits");
    for id in beyond_pool {
        assert_eq!(runner.state().objects[&id].zone, Zone::Exile);
    }
    assert_eq!(runner.state().objects[&escapee].zone, Zone::Stack);
}

/// CR 107.1c: an "any number" exile cost keeps its `0..=max` range, inside and
/// beyond the capped pool.
#[test]
fn any_number_exile_cost_keeps_zero_to_max_range() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let painbringer = scenario
        .add_creature_from_oracle(P0, "Painbringer", 2, 2, PAINBRINGER)
        .id();
    let target = scenario
        .add_creature(engine::game::scenario::P1, "Target Bear", 3, 3)
        .id();
    for i in 0..14 {
        scenario.add_creature_to_graveyard(P0, &format!("Fodder {i}"), 1, 1);
    }
    let mut runner = scenario.build();
    let waiting = runner
        .act(GameAction::ActivateAbility {
            source_id: painbringer,
            ability_index: 0,
            payment_mode: CastPaymentMode::Auto,
        })
        .expect("Painbringer activates")
        .waiting_for;
    // CR 601.2c + CR 602.2b: the target is chosen before the cost is paid.
    assert!(
        matches!(waiting, WaitingFor::TargetSelection { .. }),
        "expected the target prompt before the exile cost, got {waiting:?}"
    );
    let waiting = runner
        .act(GameAction::ChooseTarget {
            target: Some(engine::types::ability::TargetRef::Object(target)),
        })
        .expect("choose target")
        .waiting_for;
    let WaitingFor::PayCost {
        kind: PayCostKind::ExileFromZone { .. },
        choices,
        count,
        min_count,
        ..
    } = waiting
    else {
        panic!("expected the any-number exile prompt, got {waiting:?}");
    };
    assert_eq!((min_count, count), (0, 14));

    let state = runner.state();
    let contract = AiDecisionContract::issue(state, P0);
    assert!(contract.contains_action(state, &select(&[])));
    assert!(contract.contains_action(state, &select(&[choices[13]])));
    assert!(contract.contains_action(state, &select(&choices)));
    assert!(!contract.contains_action(state, &select(&[choices[13], choices[13]])));
}
