//! Production-path regressions for the reducer-backed AI payment witness.

use engine::ai_support::{
    activates_mana_ability, candidate_actions, classify_payment_continuation, legal_actions,
    witness_payment_continuation, witness_payment_continuations,
    witness_payment_continuations_with_counters, PaymentContinuationBatchStatus,
    PaymentContinuationIndeterminate, PaymentContinuationRoot, PaymentContinuationState,
    PaymentContinuationStep, PaymentContinuationWitnessCounters,
    PAYMENT_CONTINUATION_MAX_REDUCER_ATTEMPTS,
};
use engine::game::engine::apply_as_current_for_simulation;
use engine::game::scenario::{GameScenario, P0, P1};
use engine::types::ability::{
    AbilityCost, AbilityDefinition, AbilityKind, Effect, ManaProduction, QuantityExpr,
};
use engine::types::actions::GameAction;
use engine::types::game_state::{CastPaymentMode, ManaChoice, StackEntryKind, WaitingFor};
use engine::types::keywords::Keyword;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard, ManaType, ManaUnit};
use engine::types::phase::Phase;
use std::sync::Arc;

const DRAW_ORACLE: &str = "Draw a card.";

/// Reach the live CR 601.2g–i manual-payment carrier through the normal cast
/// reducer, rather than manufacturing a pending-cast terminal state.
fn manual_spell_payment_state() -> engine::types::game_state::GameState {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Witnessed Draw", true, DRAW_ORACLE)
        .with_mana_cost(ManaCost::generic(2))
        .id();
    scenario.with_mana_pool(
        P0,
        (0..2)
            .map(|_| ManaUnit::new(ManaType::Colorless, spell, false, Vec::new()))
            .collect(),
    );
    let mut runner = scenario.build();
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("manual cast must reach a live payment carrier");
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::ManaPayment { .. }
    ));
    runner.state().clone()
}

/// Reach a real mana-ability colour prompt nested in an announced `{1}{U}`
/// payment. The one-use tap-cost producer emits exactly two mana in any ordered
/// combination of blue and red, so every colour product is reducer-legal but
/// only products containing blue complete the announced spell.
fn flexible_mana_payment_state() -> engine::types::game_state::GameState {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Flexible Witness", true, DRAW_ORACLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 1,
        })
        .id();
    let source = scenario.add_creature(P0, "Flexible Source", 1, 1).id();
    let mut runner = scenario.build();
    let ability = AbilityDefinition::new(
        AbilityKind::Activated,
        Effect::Mana {
            produced: ManaProduction::AnyCombination {
                count: QuantityExpr::Fixed { value: 2 },
                color_options: vec![ManaColor::Blue, ManaColor::Red],
            },
            restrictions: Vec::new(),
            grants: Vec::new(),
            expiry: None,
            target: None,
        },
    )
    .cost(AbilityCost::Tap);
    let source_object = runner.state_mut().objects.get_mut(&source).unwrap();
    Arc::make_mut(&mut source_object.abilities).push(ability);
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("manual cast reaches the live mana-payment carrier");
    runner
        .act(GameAction::ActivateAbility {
            source_id: source,
            ability_index: 0,
            payment_mode: CastPaymentMode::Auto,
        })
        .expect("the real zero-cost mana ability is activatable while paying");
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::ChooseManaColor { .. }
    ));
    runner.state().clone()
}

/// Reach a live Improvise carrier where four artifact taps and finalization are
/// required to pay the whole generic cost.
fn four_artifact_improvise_payment_state() -> engine::types::game_state::GameState {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Improvise Witness", true, DRAW_ORACLE)
        .with_mana_cost(ManaCost::generic(4))
        .with_keyword(Keyword::Improvise)
        .id();
    scenario
        .add_creature(P0, "First Artifact", 1, 1)
        .as_artifact();
    scenario
        .add_creature(P0, "Second Artifact", 1, 1)
        .as_artifact();
    scenario
        .add_creature(P0, "Third Artifact", 1, 1)
        .as_artifact();
    scenario
        .add_creature(P0, "Fourth Artifact", 1, 1)
        .as_artifact();
    let mut runner = scenario.build();
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("manual Improvise cast reaches the live mana-payment carrier");
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::ManaPayment { .. }
    ));
    runner.state().clone()
}

#[test]
fn witnessed_manual_payment_requires_real_spell_finalization() {
    let state = manual_spell_payment_state();
    let PaymentContinuationState::Affiliated(PaymentContinuationRoot::Spell {
        object_id,
        card_id,
        payer,
    }) = classify_payment_continuation(&state)
    else {
        panic!("production manual payment must classify as its announced spell root");
    };
    let placeholder = state
        .stack
        .iter()
        .find(|entry| entry.id == object_id)
        .expect("CR 601.2a announcement placeholder is present");
    assert!(matches!(
        placeholder.kind,
        StackEntryKind::Spell {
            ability: None,
            actual_mana_spent: 0,
            ..
        }
    ));
    assert!(
        !state.stack_paid_facts.contains_key(&object_id),
        "the announced placeholder has no paid facts before CR 601.2i"
    );

    let completing = legal_actions(&state)
        .into_iter()
        .find_map(|action| witness_payment_continuation(&state, &action))
        .expect("at least one reducer-legal row must complete the announced root");
    let entry = completing
        .state
        .stack
        .iter()
        .find(|entry| entry.id == object_id)
        .expect("the same announced stack entry remains after finalization");
    let StackEntryKind::Spell {
        card_id: finalized_card_id,
        actual_mana_spent,
        ..
    } = &entry.kind
    else {
        panic!("payment witness must retag the announcement as a finalized spell");
    };
    let paid = completing
        .state
        .stack_paid_facts
        .get(&object_id)
        .expect("finalization installs paid facts for the announced entry");
    assert_eq!(*finalized_card_id, card_id);
    assert_eq!(entry.controller, payer);
    assert!(
        *actual_mana_spent > 0,
        "the nonzero production cost was paid"
    );
    assert_eq!(*actual_mana_spent, paid.actual_mana_spent);
    assert!(completing.state.pending_cast.is_none());
}

#[test]
fn cancellation_is_never_a_payment_witness() {
    let state = manual_spell_payment_state();
    assert!(
        witness_payment_continuation(&state, &GameAction::CancelCast).is_none(),
        "CancelCast remains reducer-legal but cannot certify root finalization"
    );
}

/// CR 601.2h: the pass pays the total cost from the pool and finalizes the
/// root in its own step; an Island tap (CR 605.3a) leaves the same root still
/// being paid, and is certified only through a later finalization.
#[test]
fn witness_reports_whether_an_edge_finalizes_the_root_itself() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 2,
        })
        .id();
    scenario.with_mana_pool(
        P0,
        [ManaType::Blue, ManaType::Colorless, ManaType::Colorless]
            .into_iter()
            .map(|color| ManaUnit::new(color, spell, false, Vec::new()))
            .collect(),
    );
    scenario.add_basic_land(P0, ManaColor::Blue);
    let mut runner = scenario.build();
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("manual cast must reach a live payment carrier");
    let state = runner.state().clone();
    assert!(matches!(state.waiting_for, WaitingFor::ManaPayment { .. }));

    let tap = candidate_actions(&state)
        .into_iter()
        .map(|candidate| candidate.action)
        .find(|action| matches!(action, GameAction::TapLandForMana { .. }))
        .expect("reach: the Island's mana ability is offered while paying");
    let batch = witness_payment_continuations(&state, &[GameAction::PassPriority, tap.clone()]);
    assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
    let steps: Vec<_> = batch
        .successors
        .iter()
        .map(|accepted| accepted.as_ref().map(|accepted| accepted.step))
        .collect();
    assert_eq!(
        steps,
        vec![
            Some(PaymentContinuationStep::Finalizes),
            Some(PaymentContinuationStep::Continues),
        ]
    );
    assert!(activates_mana_ability(&state, &tap));
    assert!(!activates_mana_ability(&state, &GameAction::PassPriority));
}

#[test]
fn partial_improvise_search_retains_a_four_tap_payment_certificate() {
    let state = four_artifact_improvise_payment_state();
    let taps: Vec<_> = legal_actions(&state)
        .into_iter()
        .filter(|action| matches!(action, GameAction::TapForConvoke { .. }))
        .collect();
    assert_eq!(
        taps.len(),
        4,
        "the live Improvise carrier exposes all four artifacts"
    );

    let batch = witness_payment_continuations(&state, &taps);
    assert_eq!(
        batch.status,
        PaymentContinuationBatchStatus::Indeterminate(
            PaymentContinuationIndeterminate::PartialDirectPaymentSearch
        ),
        "direct payment roots deliberately bypass unrelated roots after retaining a proof"
    );
    assert!(
        batch.successors.iter().any(Option::is_some),
        "a four-tap Improvise path followed by finalization must retain its certificate"
    );
    assert!(
        witness_payment_continuation(&state, &taps[0]).is_some(),
        "the singleton compatibility API must preserve an indeterminate batch's positive certificate"
    );
}

#[test]
fn missing_payment_finalization_baseline_is_indeterminate_not_no_payment() {
    let mut state = manual_spell_payment_state();
    state.stack.clear();

    let batch = witness_payment_continuations(&state, &[GameAction::CancelCast]);
    assert_eq!(
        batch.status,
        PaymentContinuationBatchStatus::Indeterminate(
            PaymentContinuationIndeterminate::MissingFinalizationBaseline
        )
    );
    assert!(batch.successors.iter().all(Option::is_none));
}

#[test]
fn flexible_mana_witness_keeps_every_completing_product() {
    let state = flexible_mana_payment_state();
    let mut actions = legal_actions(&state);
    actions.sort_by(|left, right| left.cmp_stable(right));
    let expected = [
        GameAction::ChooseManaColor {
            choice: ManaChoice::Combination(vec![ManaType::Blue, ManaType::Blue]),
            count: 1,
        },
        GameAction::ChooseManaColor {
            choice: ManaChoice::Combination(vec![ManaType::Blue, ManaType::Red]),
            count: 1,
        },
        GameAction::ChooseManaColor {
            choice: ManaChoice::Combination(vec![ManaType::Red, ManaType::Blue]),
            count: 1,
        },
        GameAction::ChooseManaColor {
            choice: ManaChoice::Combination(vec![ManaType::Red, ManaType::Red]),
            count: 1,
        },
    ];
    assert_eq!(
        actions, expected,
        "the live carrier exposes all four products"
    );

    for action in &actions {
        let mut simulated = state.clone();
        apply_as_current_for_simulation(&mut simulated, action.clone())
            .expect("every generated colour product remains reducer-legal");
    }

    let batch = witness_payment_continuations(&state, &actions);
    assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
    let accepted: Vec<_> = batch.successors.into_iter().flatten().collect();
    assert_eq!(
        accepted
            .iter()
            .map(|accepted| &accepted.action)
            .collect::<Vec<_>>(),
        expected[..3].iter().collect::<Vec<_>>(),
        "only the products that leave blue available complete the exact root"
    );
}

#[test]
fn payment_batch_over_capacity_returns_no_partial_certificate_without_applying_roots() {
    let state = flexible_mana_payment_state();
    let root = legal_actions(&state)
        .into_iter()
        .next()
        .expect("live color prompt issues a root action");
    let actions = vec![root; 65];
    let mut counters = PaymentContinuationWitnessCounters::default();
    let batch = witness_payment_continuations_with_counters(&state, &actions, &mut counters);

    assert_eq!(
        batch.status,
        PaymentContinuationBatchStatus::Indeterminate(
            PaymentContinuationIndeterminate::OverRootCapacity
        )
    );
    assert!(batch.successors.iter().all(Option::is_none));
    assert_eq!(counters.root_applies, 0);
    assert_eq!(counters.total_attempts, 0);
}

#[test]
fn payment_batch_reserves_continuation_budget_after_a_full_root_wave() {
    let state = flexible_mana_payment_state();
    let root = legal_actions(&state)
        .into_iter()
        .next()
        .expect("live color prompt issues a root action");
    let actions = vec![root; 64];
    let mut counters = PaymentContinuationWitnessCounters::default();
    let batch = witness_payment_continuations_with_counters(&state, &actions, &mut counters);

    assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
    assert!(
        batch.successors.iter().all(Option::is_some),
        "every equivalent root needs the reducer's next payment/finalization step"
    );
    assert_eq!(counters.root_applies, 64);
    assert!(
        counters.continuation_applies >= 64,
        "the full root wave must leave enough shared budget to advance every root"
    );
    assert!(
        counters.total_attempts <= PAYMENT_CONTINUATION_MAX_REDUCER_ATTEMPTS,
        "all root and continuation work remains under the single decision bound"
    );
}

const TREASURE: &str = "{T}, Sacrifice this artifact: Add one mana of any color.";
const LION_EYE_DIAMOND: &str = "Discard your hand, Sacrifice Lion's Eye Diamond: Add three mana of any one color. Activate only as an instant.";
const CULLING_THE_WEAK: &str =
    "As an additional cost to cast this spell, sacrifice a creature.\nAdd {B}{B}{B}{B}.";
const MAGUS_OF_THE_MOON: &str = "Nonbasic lands are Mountains.";

fn add_dual(
    scenario: &mut GameScenario,
    name: &str,
    subtypes: [&str; 2],
    reminder: &str,
) -> engine::types::identifiers::ObjectId {
    scenario
        .add_land(P0, name)
        .with_subtypes(subtypes.to_vec())
        .from_oracle_text(reminder)
        .id()
}

fn cast_manually(
    mut runner: engine::game::scenario::GameRunner,
    spell: engine::types::identifiers::ObjectId,
) -> engine::types::game_state::GameState {
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("manual cast reaches the live mana-payment carrier");
    runner.state().clone()
}

/// CR 601.2g–h: `{B}` with two Treasures, Lion's Eye Diamond, and two duals
/// that can't make black.
fn culling_the_weak_payment_state() -> engine::types::game_state::GameState {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Culling the Weak", true, CULLING_THE_WEAK)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Black],
            generic: 0,
        })
        .id();
    add_dual(
        &mut scenario,
        "Volcanic Island",
        ["Island", "Mountain"],
        "({T}: Add {U} or {R}.)",
    );
    add_dual(
        &mut scenario,
        "Plateau",
        ["Mountain", "Plains"],
        "({T}: Add {R} or {W}.)",
    );
    scenario.add_artifact_from_oracle(P0, "Treasure", TREASURE);
    scenario.add_artifact_from_oracle(P0, "Treasure", TREASURE);
    scenario.add_artifact_from_oracle(P0, "Lion's Eye Diamond", LION_EYE_DIAMOND);
    let fodder = scenario.add_creature(P0, "Fodder", 1, 1).id();
    let mut runner = scenario.build();
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("the announcement asks for the creature to sacrifice");
    runner
        .act(GameAction::SelectCards {
            cards: vec![fodder],
        })
        .expect(
            "CR 601.2b announces the additional cost; the engine asks which creature to sacrifice before the mana window",
        );
    runner.state().clone()
}

/// CR 601.2g–h + CR 305.7: `{W}{W}` under a "nonbasic lands are Mountains"
/// effect, with six lands that tap only for red, a green mana creature, and two
/// Treasures.
fn grand_abolisher_payment_state() -> engine::types::game_state::GameState {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Grand Abolisher", false, DRAW_ORACLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::White, ManaCostShard::White],
            generic: 0,
        })
        .id();
    for _ in 0..3 {
        scenario.add_basic_land(P0, ManaColor::Red);
    }
    add_dual(
        &mut scenario,
        "Scrubland",
        ["Plains", "Swamp"],
        "({T}: Add {W} or {B}.)",
    );
    add_dual(
        &mut scenario,
        "Savannah",
        ["Forest", "Plains"],
        "({T}: Add {G} or {W}.)",
    );
    add_dual(
        &mut scenario,
        "Badlands",
        ["Swamp", "Mountain"],
        "({T}: Add {B} or {R}.)",
    );
    scenario.add_creature_from_oracle(P0, "Llanowar Elves", 1, 1, "{T}: Add {G}.");
    scenario.add_creature_from_oracle(P1, "Magus of the Moon", 2, 2, MAGUS_OF_THE_MOON);
    scenario.add_artifact_from_oracle(P0, "Treasure", TREASURE);
    scenario.add_artifact_from_oracle(P0, "Treasure", TREASURE);
    cast_manually(scenario.build(), spell)
}

fn source_name(
    state: &engine::types::game_state::GameState,
    action: &GameAction,
) -> Option<String> {
    match action {
        GameAction::TapLandForMana { selection } => {
            Some(state.objects[&selection.source.object_id].name.clone())
        }
        GameAction::ActivateAbility { source_id, .. } => {
            Some(state.objects[source_id].name.clone())
        }
        _ => None,
    }
}

fn witness_every_candidate(
    state: &engine::types::game_state::GameState,
) -> (
    Vec<GameAction>,
    engine::ai_support::PaymentContinuationBatch,
    PaymentContinuationWitnessCounters,
) {
    let actions: Vec<_> = candidate_actions(state)
        .into_iter()
        .map(|candidate| candidate.action)
        .collect();
    let mut counters = PaymentContinuationWitnessCounters::default();
    let batch = witness_payment_continuations_with_counters(state, &actions, &mut counters);
    (actions, batch, counters)
}

/// CR 601.2g–h: with `{B}` owed, the witness reaches Treasure → black → pass
/// inside its bound, so every mana activation keeps a real certificate and the
/// decision isn't left with cancellation alone.
#[test]
fn black_from_a_treasure_is_certified_within_the_bound() {
    let state = culling_the_weak_payment_state();
    let (actions, batch, counters) = witness_every_candidate(&state);
    assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
    assert!(counters.total_attempts < 4 * (actions.len() - 1));
    for (action, accepted) in actions.iter().zip(&batch.successors) {
        let certified = accepted.is_some();
        match source_name(&state, action) {
            Some(name) => assert!(certified, "{name} keeps its certificate"),
            None => assert!(
                !certified,
                "{action:?}: neither the empty-pool pass nor cancellation pays"
            ),
        }
    }
    let treasure = actions
        .iter()
        .zip(&batch.successors)
        .find(|(action, _)| source_name(&state, action).as_deref() == Some("Treasure"))
        .and_then(|(_, accepted)| accepted.as_ref())
        .expect("a Treasure root is certified");
    assert_eq!(treasure.step, PaymentContinuationStep::Continues);
    assert!(matches!(
        treasure.state.waiting_for,
        WaitingFor::ChooseManaColor { .. }
    ));
}

/// CR 601.2g–h + CR 305.7: with `{W}{W}` owed and the nonbasic lands turned
/// into Mountains, the red lands and the green creature can pay nothing. Their
/// lanes aren't searched: each is certified by replaying a certified path from
/// its own successor, and the search finishes well inside its bound.
#[test]
fn sources_that_cannot_pay_are_certified_by_replay_without_their_own_search() {
    let state = grand_abolisher_payment_state();
    let (actions, batch, counters) = witness_every_candidate(&state);
    assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
    for (action, accepted) in actions.iter().zip(&batch.successors) {
        assert_eq!(
            accepted.is_some(),
            !matches!(action, GameAction::CancelCast),
            "{action:?}"
        );
    }
    let roots = actions.len() - 1;
    assert_eq!(counters.root_applies, roots);
    assert!(
        counters.total_attempts <= 3 * roots,
        "{counters:?}: the reducer steps stay near one per root beyond the root wave"
    );
}

const TREASONOUS_OGRE: &str = "Dethrone (Whenever this creature attacks the player with the most life or tied for most life, put a +1/+1 counter on it.)\nPay 3 life: Add {R}.";
const WASTES: &str = "{T}: Add {C}.";

/// Two Treasonous Ogres (a repeatable "Pay 3 life: Add {R}" that no automatic
/// payment activates), `lands`, and a draw spell costing `generic` plus
/// `shards`, announced in `mode`, with `activations` Ogre activations made.
fn life_mana_payment_state(
    lands: impl FnOnce(&mut GameScenario),
    shards: Vec<ManaCostShard>,
    generic: u32,
    mode: CastPaymentMode,
    activations: usize,
) -> engine::types::game_state::GameState {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    lands(&mut scenario);
    let ogres: Vec<_> = (0..2)
        .map(|_| {
            scenario
                .add_creature(P0, "Treasonous Ogre", 2, 3)
                .from_oracle_text_with_keywords(&["Dethrone"], TREASONOUS_OGRE)
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 3,
                })
                .id()
        })
        .collect();
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Draw Spell", false, DRAW_ORACLE)
        .with_mana_cost(ManaCost::Cost { shards, generic })
        .id();
    let mut state = scenario.build().state().clone();
    let card_id = state.objects[&spell].card_id;
    apply_as_current_for_simulation(
        &mut state,
        GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: vec![],
            payment_mode: mode,
        },
    )
    .expect("the cast is announced");
    for ogre in ogres.into_iter().take(activations) {
        apply_as_current_for_simulation(
            &mut state,
            GameAction::ActivateAbility {
                source_id: ogre,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            },
        )
        .expect("the Ogre pays 3 life for {R}");
    }
    assert!(matches!(state.waiting_for, WaitingFor::ManaPayment { .. }));
    state
}

fn island(scenario: &mut GameScenario) {
    scenario.add_basic_land(P0, ManaColor::Blue);
}

/// The roots of `actions` the batch certified, by source name ("pass" for
/// `PassPriority`).
fn certified_roots(
    state: &engine::types::game_state::GameState,
    actions: &[GameAction],
    batch: &engine::ai_support::PaymentContinuationBatch,
) -> Vec<String> {
    actions
        .iter()
        .zip(&batch.successors)
        .filter(|(_, accepted)| accepted.is_some())
        .map(|(action, _)| match action {
            GameAction::PassPriority => "pass".to_string(),
            _ => source_name(state, action).expect("a source root"),
        })
        .collect()
}

/// CR 601.2g–h: `{2}{U}` with an Island and two Ogres. Passing finalizes
/// through the automatic payer, which taps the Island but never pays life, so
/// each node tries the pass first: Ogre, Ogre, pass certifies both Ogre roots
/// before any repeated activation runs the bound out. The pass taps free
/// sources in either payment mode.
#[test]
fn a_pass_after_life_paid_mana_certifies_the_repeatable_sources() {
    for mode in [CastPaymentMode::Auto, CastPaymentMode::Manual] {
        let state = life_mana_payment_state(island, vec![ManaCostShard::Blue], 2, mode, 0);
        let (actions, batch, _) = witness_every_candidate(&state);
        let certified = certified_roots(&state, &actions, &batch);
        assert_eq!(
            certified,
            vec!["Treasonous Ogre", "Treasonous Ogre"],
            "{mode:?}: both Ogre roots keep a certificate"
        );

        let state = life_mana_payment_state(island, vec![ManaCostShard::Blue], 2, mode, 1);
        let (actions, batch, counters) = witness_every_candidate(&state);
        assert_eq!(
            batch.status,
            PaymentContinuationBatchStatus::Complete,
            "{mode:?}"
        );
        assert!(
            counters.total_attempts <= 3 * (actions.len() - 1),
            "{counters:?}"
        );
        assert_eq!(
            certified_roots(&state, &actions, &batch),
            vec!["Island", "Treasonous Ogre", "Treasonous Ogre"],
            "{mode:?}: with {{R}} floating every source leads to a pass that pays"
        );

        let state = life_mana_payment_state(island, vec![ManaCostShard::Blue], 2, mode, 2);
        let (actions, batch, counters) = witness_every_candidate(&state);
        assert_eq!(
            batch.status,
            PaymentContinuationBatchStatus::Complete,
            "{mode:?}"
        );
        assert!(
            counters.total_attempts <= 2 * (actions.len() - 1),
            "{counters:?}"
        );
        assert!(
            certified_roots(&state, &actions, &batch)
                .iter()
                .any(|root| root == "pass"),
            "{mode:?}: with {{R}}{{R}} floating the pass taps the Island and pays"
        );
    }
}

/// CR 601.2h + CR 107.4b: `{3}` with two Wastes and two Ogres. Every source
/// root reaches a pass that pays, inside the bound; the empty-pool pass
/// can't (two Wastes pay two of three).
#[test]
fn an_all_generic_cost_certifies_every_source_with_repeatable_life_mana() {
    let state = life_mana_payment_state(
        |scenario| {
            for _ in 0..2 {
                scenario.add_land_from_oracle(P0, "Wastes", WASTES);
            }
        },
        vec![],
        3,
        CastPaymentMode::Auto,
        0,
    );
    let (actions, batch, counters) = witness_every_candidate(&state);
    assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
    assert!(
        counters.total_attempts <= 3 * (actions.len() - 1),
        "{counters:?}"
    );
    assert_eq!(
        certified_roots(&state, &actions, &batch),
        vec!["Wastes", "Wastes", "Treasonous Ogre", "Treasonous Ogre"]
    );
}

const BLOOD_PET: &str = "Sacrifice this creature: Add {B}.";
const DEATHBLOOM_RITUALIST: &str =
    "{T}: Add X mana of any one color, where X is the number of creature cards in your graveyard.";

/// CR 601.2g–h: `{G}{G}` with a creature card in the graveyard. Sacrificing
/// Blood Pet adds a `{B}` that pays nothing, but it puts a second creature
/// card in the graveyard, so Deathbloom Ritualist then adds `{G}{G}`: the
/// sacrifice root is certified. Tapping the Ritualist first adds only `{G}`,
/// and the later sacrifice can't raise it, so that root never is (proving so
/// through every color choice can outrun the bound).
#[test]
fn a_sacrifice_that_raises_another_sources_mana_is_certified() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_creature_to_graveyard(P0, "Grizzly Bears", 2, 2);
    scenario.add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET);
    scenario.add_creature_from_oracle(P0, "Deathbloom Ritualist", 3, 3, DEATHBLOOM_RITUALIST);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Green Spell", true, DRAW_ORACLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Green, ManaCostShard::Green],
            generic: 0,
        })
        .id();
    let state = cast_manually(scenario.build(), spell);
    let (actions, batch, _) = witness_every_candidate(&state);
    assert_eq!(certified_roots(&state, &actions, &batch), vec!["Blood Pet"]);
}
