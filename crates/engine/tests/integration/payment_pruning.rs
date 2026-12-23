//! CR 601.2g–h: the payment witness skips mana that pays nothing owed and a
//! payment short of the mana its sources can still usefully add, and turns that
//! off wherever a mana activation or the mana it adds could change something
//! else: a trigger, a replacement, a cost, a static, or a deferred cost.

use engine::ai_support::{
    candidate_actions, witness_payment_continuations_with_counters, PaymentContinuationBatch,
    PaymentContinuationBatchStatus, PaymentContinuationWitnessCounters,
};
use engine::game::engine::apply_as_current_for_simulation;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::types::ability::{
    AbilityCost, Comparator, ContinuousModification, ControllerRef, Duration, Effect, FilterProp,
    ManaContribution, ManaModification, ManaProduction, PtStat, PtValueScope, QuantityExpr,
    QuantityRef, ReplacementDefinition, StaticCondition, StaticDefinition, TargetFilter,
    TriggerDefinition, TypedFilter,
};
use engine::types::actions::GameAction;
use engine::types::game_state::{
    CastPaymentMode, DeferredSpellSacrifice, GameState, ManaChoice, TransientContinuousEffect,
    WaitingFor,
};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::{Keyword, ProtectionTarget};
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard, ManaType};
use engine::types::phase::Phase;
use engine::types::statics::{ActivationExemption, ProhibitionScope, StaticMode};
use engine::types::triggers::TriggerMode;
use engine::types::{ReplacementEvent, TargetRef};
use std::sync::Arc;

const DRAW: &str = "Draw a card.";
const TREASURE: &str = "{T}, Sacrifice this artifact: Add one mana of any color.";
const ELF: &str = "{T}: Add {G}.";
const BLOOD_PET: &str = "Sacrifice this creature: Add {B}.";

/// Off-color lands that pay nothing. They raise the witness's bound, so a
/// search that wrongly drops a source finishes and reports the payment as
/// impossible instead of running out.
const DEAD_LANDS: usize = 4;

/// Cast `spell` with manual payment and return the runner at its mana window.
fn cast_manually(mut runner: GameRunner, spell: ObjectId) -> GameRunner {
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        })
        .expect("the manual cast reaches its mana window");
    runner
}

/// The live mana window of a manually paid spell costing `shards`, with
/// `board` built first. Returns the runner and the board's ids.
fn payment_runner(
    shards: Vec<ManaCostShard>,
    board: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
) -> (GameRunner, Vec<ObjectId>) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Witness Spell", true, DRAW)
        .with_mana_cost(ManaCost::Cost { shards, generic: 0 })
        .id();
    let ids = board(&mut scenario);
    let runner = cast_manually(scenario.build(), spell);
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::ManaPayment { .. }
    ));
    (runner, ids)
}

fn payment_state(
    shards: Vec<ManaCostShard>,
    board: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
) -> (GameState, Vec<ObjectId>) {
    let (runner, ids) = payment_runner(shards, board);
    (runner.state().clone(), ids)
}

fn candidates(state: &GameState) -> Vec<GameAction> {
    candidate_actions(state)
        .into_iter()
        .map(|candidate| candidate.action)
        .collect()
}

struct Witnessed {
    actions: Vec<GameAction>,
    batch: PaymentContinuationBatch,
    counters: PaymentContinuationWitnessCounters,
}

impl Witnessed {
    fn of(state: &GameState) -> Self {
        let actions = candidates(state);
        let mut counters = PaymentContinuationWitnessCounters::default();
        let batch = witness_payment_continuations_with_counters(state, &actions, &mut counters);
        Self {
            actions,
            batch,
            counters,
        }
    }

    fn complete(&self) -> bool {
        self.batch.status == PaymentContinuationBatchStatus::Complete
    }

    /// Whether `action` is offered and the witness certifies it.
    fn certifies(&self, action: &GameAction) -> bool {
        let index = self
            .actions
            .iter()
            .position(|candidate| candidate == action)
            .unwrap_or_else(|| panic!("{action:?} is offered"));
        self.batch.successors[index].is_some()
    }

    /// Whether every offered mana activation of `source_id` is certified.
    fn certifies_source(&self, source_id: ObjectId) -> bool {
        let mut rows = self
            .actions
            .iter()
            .zip(&self.batch.successors)
            .filter(|(action, _)| source(action) == Some(source_id))
            .peekable();
        assert!(rows.peek().is_some(), "{source_id:?} is offered");
        rows.all(|(_, accepted)| accepted.is_some())
    }
}

fn pruning_enabled(state: &GameState) -> bool {
    Witnessed::of(state).counters.pruning_enabled
}

fn source(action: &GameAction) -> Option<ObjectId> {
    match action {
        GameAction::TapLandForMana { selection } => Some(selection.source.object_id),
        GameAction::ActivateAbility { source_id, .. } => Some(*source_id),
        _ => None,
    }
}

fn activation(state: &GameState, source_id: ObjectId) -> GameAction {
    candidates(state)
        .into_iter()
        .find(|action| source(action) == Some(source_id))
        .expect("the source's mana ability is offered")
}

/// Apply `source_id`'s first offered mana activation to `state`.
fn activate(state: &mut GameState, source_id: ObjectId, what: &str) {
    let action = activation(state, source_id);
    apply_as_current_for_simulation(state, action).expect(what);
}

fn three_mountains_two_treasures_and_a_dual(scenario: &mut GameScenario) -> Vec<ObjectId> {
    let mut ids: Vec<ObjectId> = (0..3)
        .map(|_| scenario.add_basic_land(P0, ManaColor::Red))
        .collect();
    ids.extend((0..2).map(|_| {
        scenario
            .add_artifact_from_oracle(P0, "Treasure", TREASURE)
            .id()
    }));
    ids.push(
        scenario
            .add_land(P0, "Badlands")
            .with_subtypes(vec!["Swamp", "Mountain"])
            .from_oracle_text("({T}: Add {B} or {R}.)")
            .id(),
    );
    ids
}

/// CR 107.4a: only red pays `{R}{R}`. The search is pruned, and every
/// Mountain, Treasure, and dual row still finishes a payment.
#[test]
fn a_pruned_search_certifies_every_source_of_owed_mana() {
    let (state, ids) = payment_state(
        vec![ManaCostShard::Red, ManaCostShard::Red],
        three_mountains_two_treasures_and_a_dual,
    );
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(witnessed.complete());
    for id in ids {
        assert!(witnessed.certifies_source(id), "{id:?}");
    }
    assert!(!witnessed.certifies(&GameAction::CancelCast));
}

/// CR 107.4a: with `{B}` owed, the Treasure's black is certified once its
/// color is asked.
#[test]
fn an_owed_color_choice_is_certified() {
    let (mut state, ids) = payment_state(
        vec![ManaCostShard::Black],
        three_mountains_two_treasures_and_a_dual,
    );
    activate(
        &mut state,
        ids[3],
        "the Treasure's mana ability is activatable while paying",
    );
    assert!(matches!(
        state.waiting_for,
        WaitingFor::ChooseManaColor { .. }
    ));
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(witnessed.complete());
    assert!(witnessed.certifies(&GameAction::ChooseManaColor {
        choice: ManaChoice::SingleColor(ManaType::Black),
        count: 1,
    }));
}

/// CR 601.2h: once the pool pays, passing finishes the payment.
#[test]
fn the_pass_is_certified_once_the_pool_pays() {
    let (mut state, ids) = payment_state(
        vec![ManaCostShard::Red],
        three_mountains_two_treasures_and_a_dual,
    );
    activate(&mut state, ids[0], "the Mountain taps");
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(witnessed.certifies(&GameAction::PassPriority));
}

/// CR 601.2h: three red sources can't pay `{R}{R}{R}{R}`, so the pruned
/// search proves it without a continuation step.
#[test]
fn a_payment_short_of_useful_mana_is_refused_without_a_continuation() {
    let (state, _) = payment_state(vec![ManaCostShard::Red; 4], |scenario| {
        (0..3)
            .map(|_| scenario.add_basic_land(P0, ManaColor::Red))
            .collect()
    });
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(witnessed.complete());
    assert!(witnessed.batch.successors.iter().all(Option::is_none));
    assert_eq!(witnessed.counters.continuation_applies, 0);
}

/// Whether a `{R}` payment with a Mountain is pruned once `extra` is added.
fn pruned_with(extra: impl FnOnce(&mut GameScenario)) -> bool {
    let (state, ids) = payment_state(vec![ManaCostShard::Red], |scenario| {
        extra(scenario);
        vec![scenario.add_basic_land(P0, ManaColor::Red)]
    });
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.certifies_source(ids[0]), "the Mountain pays");
    witnessed.counters.pruning_enabled
}

#[test]
fn a_plain_board_is_pruned() {
    assert!(pruned_with(|_| {}));
}

/// CR 106.12a + CR 701.26a: a land that damages its controller when it
/// becomes tapped makes a tap more than its mana.
#[test]
fn a_tap_trigger_turns_pruning_off() {
    assert!(!pruned_with(|scenario| {
        scenario.add_land_from_oracle(
            P0,
            "City of Brass",
            "Whenever City of Brass becomes tapped, it deals 1 damage to you.\n{T}: Add one mana of any color.",
        );
    }));
}

/// CR 605.3: tapping a source for mana activates its mana ability, which an
/// "activates an ability" trigger sees.
#[test]
fn an_activation_trigger_turns_pruning_off() {
    let (state, _) = payment_state(vec![ManaCostShard::Red], |scenario| {
        vec![scenario
            .add_creature_from_oracle(
                P0,
                "Activation Watcher",
                1,
                1,
                "Whenever you activate an ability of a creature, you gain 1 life.",
            )
            .id()]
    });
    assert!(
        state.objects.values().any(|object| object
            .trigger_definitions
            .iter_all()
            .any(|entry| entry.definition().mode == TriggerMode::AbilityActivated)),
        "reach: the watcher's trigger is an activation trigger"
    );
    assert!(!pruned_with(|scenario| {
        scenario.add_creature_from_oracle(
            P0,
            "Activation Watcher",
            1,
            1,
            "Whenever you activate an ability of a creature, you gain 1 life.",
        );
    }));
}

/// CR 106.12b + CR 614.1a: a replacement that changes mana production.
#[test]
fn a_mana_production_replacement_turns_pruning_off() {
    assert!(!pruned_with(|scenario| {
        scenario.add_enchantment_from_oracle(
            P0,
            "Mana Reflection",
            "If you tap a permanent for mana, it produces twice as much of that mana instead.",
        );
    }));
}

/// CR 609.4b: with mana spendable as though any color, any mana pays.
#[test]
fn a_spend_permission_turns_pruning_off() {
    assert!(!pruned_with(|scenario| {
        scenario.add_enchantment_from_oracle(
            P0,
            "Spend Permission",
            "You may spend mana as though it were mana of any color.",
        );
    }));
}

/// CR 107.4b: a mana ability that costs generic mana can use any mana.
#[test]
fn a_generic_activation_cost_turns_pruning_off() {
    assert!(!pruned_with(|scenario| {
        scenario.add_artifact_from_oracle(P0, "Signet", "{1}, {T}: Add {W}{U}.");
    }));
}

/// CR 107.4e: a filter land's hybrid activation cost makes white useful for
/// `{U}{U}`, so the Plains that pays it is kept.
#[test]
fn a_hybrid_activation_cost_keeps_its_mana_useful() {
    let (state, ids) = payment_state(vec![ManaCostShard::Blue; 2], |scenario| {
        vec![
            scenario.add_basic_land(P0, ManaColor::White),
            scenario
                .add_land_from_oracle(
                    P0,
                    "Filter Land",
                    "{T}: Add {C}.\n{W/U}, {T}: Add {W}{W}, {W}{U}, or {U}{U}.",
                )
                .id(),
        ]
    });
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(
        witnessed.certifies_source(ids[0]),
        "the Plains pays the filter"
    );
}

/// CR 602.2b + CR 601.2f: a mana ability paying life equal to the number of
/// untapped creatures costs less as creatures tap, so pruning is off; a fixed
/// life payment leaves it on. Either way the source pays: tapping it with the
/// one creature untapped costs 1 life and casts the spell.
#[test]
fn a_life_cost_counting_untapped_creatures_turns_pruning_off() {
    let untapped_creatures = QuantityExpr::Ref {
        qty: QuantityRef::ObjectCount {
            filter: TargetFilter::Typed(
                TypedFilter::creature()
                    .controller(ControllerRef::You)
                    .properties(vec![FilterProp::Untapped]),
            ),
        },
    };
    for (amount, pruned_expected) in [
        (QuantityExpr::Fixed { value: 1 }, true),
        (untapped_creatures, false),
    ] {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let spell = scenario
            .add_spell_to_hand_from_oracle(P0, "Witness Spell", true, DRAW)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Blue],
                generic: 0,
            })
            .id();
        scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF);
        let font = scenario
            .add_artifact_from_oracle(P0, "Life Font", "{T}, Pay 1 life: Add {U}.")
            .id();
        let mut runner = scenario.build();
        let cost = AbilityCost::Composite {
            costs: vec![
                AbilityCost::Tap,
                AbilityCost::PayLife {
                    amount: amount.clone(),
                },
            ],
        };
        let object = runner
            .state_mut()
            .objects
            .get_mut(&font)
            .expect("the font is on the battlefield");
        // The layers rebuild an object's abilities from its printed ones.
        Arc::make_mut(&mut object.base_abilities)[0].cost = Some(cost.clone());
        Arc::make_mut(&mut object.abilities)[0].cost = Some(cost);
        let mut runner = cast_manually(runner, spell);
        let state = runner.state().clone();
        let witnessed = Witnessed::of(&state);
        assert_eq!(
            witnessed.counters.pruning_enabled, pruned_expected,
            "{amount:?}"
        );
        assert!(
            witnessed.certifies_source(font),
            "{amount:?}: the font pays"
        );
        let life = state.players[0].life;
        runner
            .act(activation(&state, font))
            .expect("the font taps for {U}");
        runner
            .act(GameAction::PassPriority)
            .expect("the payment finishes");
        assert_eq!(
            runner.state().stack.back().map(|entry| entry.id),
            Some(spell),
            "{amount:?}: the spell is cast"
        );
        assert_eq!(runner.state().players[0].life, life - 1, "{amount:?}");
    }
}

const DEATHBLOOM_RITUALIST: &str =
    "{T}: Add X mana of any one color, where X is the number of creature cards in your graveyard.";

/// With `{G}{G}` owed and a creature card in the graveyard, sacrificing the
/// `{B}` source raises what the graveyard-counting source adds, so the board
/// isn't pruned. Without such a source, the sacrifice is still certified.
#[test]
fn a_sacrifice_that_raises_another_source_turns_pruning_off() {
    let (state, _) = payment_state(vec![ManaCostShard::Green; 2], |scenario| {
        scenario.add_creature_to_graveyard(P0, "Grizzly Bears", 2, 2);
        vec![
            scenario
                .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET)
                .id(),
            scenario
                .add_creature_from_oracle(P0, "Deathbloom Ritualist", 3, 3, DEATHBLOOM_RITUALIST)
                .id(),
        ]
    });
    assert!(!pruning_enabled(&state));
    let (state, ids) = payment_state(vec![ManaCostShard::Green], |scenario| {
        vec![
            scenario
                .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET)
                .id(),
            scenario.add_basic_land(P0, ManaColor::Green),
        ]
    });
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(
        witnessed.certifies_source(ids[0]),
        "the sacrifice still pays"
    );
}

/// A source that adds one mana per creature adds less once a creature is
/// sacrificed, so the board isn't pruned, and the source pays `{G}{G}`.
#[test]
fn a_source_that_counts_the_board_turns_pruning_off() {
    let (state, ids) = payment_state(vec![ManaCostShard::Green; 2], |scenario| {
        vec![
            scenario
                .add_creature_from_oracle(
                    P0,
                    "Circle of Dreams Druid",
                    1,
                    1,
                    "{T}: Add {G} for each creature you control.",
                )
                .id(),
            scenario
                .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET)
                .id(),
        ]
    });
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(witnessed.certifies_source(ids[0]));
}

/// CR 106.12b + CR 614.1a: a floating replacement that makes a land's mana
/// black, with `{B}` owed, turns pruning off.
#[test]
fn a_floating_mana_replacement_turns_pruning_off() {
    let (mut state, ids) = payment_state(vec![ManaCostShard::Black], |scenario| {
        vec![scenario.add_basic_land(P0, ManaColor::Green)]
    });
    let witnessed = Witnessed::of(&state);
    assert!(witnessed.counters.pruning_enabled);
    assert!(
        witnessed.complete() && !witnessed.certifies_source(ids[0]),
        "reach: without the replacement the Forest can't pay {{B}}"
    );
    state.pending_damage_replacements.push(
        ReplacementDefinition::new(ReplacementEvent::ProduceMana).mana_modification(
            ManaModification::ReplaceWith {
                mana_type: ManaType::Black,
            },
        ),
    );
    assert!(!pruning_enabled(&state));
}

const OMNATH: &str = "You don't lose unspent green mana as steps and phases end.\nOmnath gets +1/+1 for each unspent green mana you have.";
const ALENA: &str = "First strike\n{T}: Add an amount of {R} equal to the greatest power among creatures you control that entered this turn.";

/// CR 106.4: with `{R}{R}{R}` owed, the second Forest's `{G}` pays nothing
/// itself, but floating it makes the creature that entered this turn 3/3, so
/// the source reading its power adds `{R}{R}{R}`. The board isn't pruned:
/// the first Forest is never called unpayable, and once it is tapped the
/// second Forest's root is certified.
#[test]
fn mana_that_raises_another_sources_amount_turns_pruning_off() {
    let (state, ids) = payment_state(vec![ManaCostShard::Red; 3], |scenario| {
        scenario
            .add_creature_from_oracle(P0, "Omnath, Locus of Mana", 1, 1, OMNATH)
            .with_summoning_sickness();
        scenario.add_creature_from_oracle(P0, "Alena, Kessig Trapper", 4, 3, ALENA);
        for _ in 0..DEAD_LANDS {
            scenario.add_basic_land(P0, ManaColor::White);
        }
        vec![
            scenario.add_basic_land(P0, ManaColor::Green),
            scenario.add_basic_land(P0, ManaColor::Green),
        ]
    });
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(
        !(witnessed.complete() && !witnessed.certifies_source(ids[0])),
        "the first Forest is never called unpayable"
    );
    let mut state = state;
    activate(&mut state, ids[0], "the first Forest taps");
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(
        witnessed.certifies_source(ids[1]),
        "the second Forest's {{G}} is part of a payment"
    );
}

/// CR 110.5a + CR 611.3a: an effect reading whether creatures are tapped could
/// change as a source taps, so it turns pruning off.
#[test]
fn an_effect_reading_tapped_status_turns_pruning_off() {
    for anthem in [false, true] {
        let (state, ids) = payment_state(vec![ManaCostShard::Green], |scenario| {
            if anthem {
                scenario.add_enchantment_from_oracle(
                    P0,
                    "Untapped Anthem",
                    "Untapped creatures you control get +1/+1.",
                );
            }
            vec![scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id()]
        });
        let witnessed = Witnessed::of(&state);
        assert_eq!(
            witnessed.counters.pruning_enabled, !anthem,
            "anthem {anthem}"
        );
        assert!(witnessed.certifies_source(ids[0]), "anthem {anthem}");
    }
}

fn creatures_with(props: Vec<FilterProp>) -> TargetFilter {
    TargetFilter::Typed(TypedFilter::creature().properties(props))
}

/// A payment with one `{G}` creature and a Mountain, which is pruned.
fn elf_and_mountain_payment(shards: Vec<ManaCostShard>) -> (GameState, ObjectId, ObjectId) {
    let (state, ids) = payment_state(shards, |scenario| {
        vec![
            scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id(),
            scenario.add_basic_land(P0, ManaColor::Red),
        ]
    });
    assert!(pruning_enabled(&state), "reach: the plain board is pruned");
    (state, ids[0], ids[1])
}

/// Whether a `{G}` payment with one `{G}` creature is still pruned once
/// `definition` is a static ability of that creature.
fn pruned_with_static(definition: StaticDefinition) -> bool {
    let (mut state, elf, _) = elf_and_mountain_payment(vec![ManaCostShard::Green]);
    state
        .objects
        .get_mut(&elf)
        .expect("the creature is on the battlefield")
        .static_definitions
        .push(definition);
    pruning_enabled(&state)
}

/// CR 611.2a + CR 611.2b: a transient effect lasting for as long as a
/// permanent is tapped, or until a permanent becomes tapped, can change as a
/// source taps, so it turns pruning off; one lasting until end of turn doesn't.
#[test]
fn a_transient_effect_gated_on_tapping_turns_pruning_off() {
    let cases = [
        (
            Duration::ForAsLongAs {
                condition: StaticCondition::SourceIsTapped,
            },
            false,
        ),
        (
            Duration::UntilEvent {
                event: Box::new(TriggerDefinition::new(TriggerMode::Taps)),
            },
            false,
        ),
        (Duration::UntilEndOfTurn, true),
    ];
    for (duration, pruned_expected) in cases {
        let (mut state, elf, _) = elf_and_mountain_payment(vec![ManaCostShard::Green]);
        state
            .transient_continuous_effects
            .push_back(TransientContinuousEffect {
                id: 1,
                source_id: elf,
                controller: P0,
                timestamp: 1,
                duration: duration.clone(),
                affected: TargetFilter::SelfRef,
                affected_recipient: None,
                modifications: vec![ContinuousModification::AddPower { value: 1 }],
                condition: None,
                duration_subject: None,
                duration_event_source: None,
                end_permission: None,
                granting_object: None,
                source_name: String::new(),
                bound_actor: None,
            });
        assert_eq!(pruning_enabled(&state), pruned_expected, "{duration:?}");
    }
}

/// CR 613.1f: an object with every activated or triggered ability of the
/// tapped creatures gains or loses abilities as a source taps, so the grant
/// turns pruning off; a grant from every creature doesn't.
#[test]
fn granting_the_abilities_of_tapped_creatures_turns_pruning_off() {
    for (props, pruned_expected) in [(vec![FilterProp::Tapped], false), (Vec::new(), true)] {
        let grants = [
            ContinuousModification::GrantAllActivatedAbilitiesOf {
                source: creatures_with(props.clone()),
                cap: None,
                kind: None,
            },
            ContinuousModification::GrantAllTriggeredAbilitiesOf {
                source: creatures_with(props.clone()),
            },
        ];
        for grant in grants {
            let definition = StaticDefinition::continuous()
                .affected(TargetFilter::SelfRef)
                .modifications(vec![grant.clone()]);
            assert_eq!(pruned_with_static(definition), pruned_expected, "{grant:?}");
        }
    }
}

/// CR 602.5: a ban on activating the abilities of untapped creatures stops
/// applying to a source as it taps, so it turns pruning off; a ban that
/// doesn't read tapped status doesn't.
#[test]
fn an_activation_ban_reading_tapped_status_turns_pruning_off() {
    for (props, pruned_expected) in [(vec![FilterProp::Untapped], false), (Vec::new(), true)] {
        let ban = StaticDefinition::new(StaticMode::CantBeActivated {
            who: ProhibitionScope::Opponents,
            source_filter: creatures_with(props),
            exemption: ActivationExemption::None,
            kind: None,
        });
        assert_eq!(pruned_with_static(ban), pruned_expected);
    }
}

/// CR 702.16a: a ban on activating the abilities of creatures with protection
/// from untapped creatures carries a filter reading tapped status inside the
/// keyword it matches, so it turns pruning off; a ban matching flying doesn't.
#[test]
fn an_activation_ban_matching_a_keyword_that_reads_tapped_status_turns_pruning_off() {
    let protection_from_untapped_creatures =
        Keyword::Protection(ProtectionTarget::Filter(creatures_with(vec![
            FilterProp::Untapped,
        ])));
    for (keyword, pruned_expected) in [
        (protection_from_untapped_creatures, false),
        (Keyword::Flying, true),
    ] {
        for prop in [
            FilterProp::WithKeyword {
                value: keyword.clone(),
            },
            FilterProp::WithoutKeyword {
                value: keyword.clone(),
            },
        ] {
            let ban = StaticDefinition::new(StaticMode::CantBeActivated {
                who: ProhibitionScope::Opponents,
                source_filter: creatures_with(vec![prop.clone()]),
                exemption: ActivationExemption::None,
                kind: None,
            });
            assert_eq!(pruned_with_static(ban), pruned_expected, "{prop:?}");
        }
    }
}

const EXOTIC_ORCHARD: &str =
    "{T}: Add one mana of any color that a land an opponent controls could produce.";

/// CR 106.7 + CR 106.4: a source adding a color an opponent's permanents
/// could produce, or have, counting only those with mana value less than the
/// unspent red mana its controller has, adds nothing until `{R}` floats. The
/// Mountain's `{R}`, which pays nothing owed, is what unlocks the `{G}`, so
/// pruning is off and the Mountain is certified. (A source adding what
/// permanents could produce turns pruning off whatever its filter reads; see
/// the next test.)
#[test]
fn a_mana_production_filter_reading_unspent_mana_turns_pruning_off() {
    let cheaper_than_unspent_red = FilterProp::Cmc {
        comparator: Comparator::LT,
        value: QuantityExpr::Ref {
            qty: QuantityRef::UnspentMana {
                color: Some(ManaColor::Red),
            },
        },
    };
    for among_colors in [false, true] {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let spell = scenario
            .add_spell_to_hand_from_oracle(P0, "Witness Spell", true, DRAW)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Green],
                generic: 0,
            })
            .id();
        let mountain = scenario.add_basic_land(P0, ManaColor::Red);
        let reader = scenario
            .add_artifact_from_oracle(P0, "Mana Reader", EXOTIC_ORCHARD)
            .id();
        scenario.add_basic_land(P1, ManaColor::Green);
        scenario
            .add_creature(P1, "Green Token", 1, 1)
            .with_color(vec![ManaColor::Green]);
        let mut runner = scenario.build();
        let object = runner
            .state_mut()
            .objects
            .get_mut(&reader)
            .expect("the reader is on the battlefield");
        // The layers rebuild an object's abilities from its printed ones.
        for abilities in [&mut object.base_abilities, &mut object.abilities] {
            let Effect::Mana { produced, .. } = &mut *Arc::make_mut(abilities)[0].effect else {
                panic!("reach: the reader has a mana ability");
            };
            if among_colors {
                *produced = ManaProduction::AnyOneColorAmongPermanents {
                    count: QuantityExpr::Fixed { value: 1 },
                    filter: TargetFilter::Typed(
                        TypedFilter::creature()
                            .controller(ControllerRef::Opponent)
                            .properties(vec![cheaper_than_unspent_red.clone()]),
                    ),
                    contribution: ManaContribution::Base,
                };
            } else {
                let ManaProduction::AnyProduceableBy {
                    land_filter: TargetFilter::Typed(lands),
                    ..
                } = produced
                else {
                    panic!("reach: the reader adds what a land could produce, got {produced:?}");
                };
                lands.properties.push(cheaper_than_unspent_red.clone());
            }
        }
        let state = cast_manually(runner, spell).state().clone();
        let witnessed = Witnessed::of(&state);
        assert!(
            !witnessed.counters.pruning_enabled,
            "among colors {among_colors}"
        );
        assert!(witnessed.complete(), "among colors {among_colors}");
        assert!(
            witnessed.certifies_source(mountain),
            "among colors {among_colors}: the Mountain's {{R}} unlocks the {{G}}"
        );
        let mut floated = state.clone();
        activate(&mut floated, mountain, "the Mountain taps");
        assert!(
            Witnessed::of(&floated).certifies_source(reader),
            "among colors {among_colors}: floating {{R}} lets the reader add {{G}}"
        );
    }
}

/// CR 106.7: a source adding what a land an opponent controls could produce
/// reads that land's own mana ability. Here the opposing land adds a color
/// among tapped creatures its opponents control, so tapping the green creature
/// for `{R}`, which pays nothing owed, lets the source add the second `{G}`.
/// Pruning is off, the Forest's and the creature's roots are certified, and
/// paying that way casts the spell.
#[test]
fn a_could_produce_source_turns_pruning_off() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Witness Spell", true, DRAW)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Green; 2],
            generic: 0,
        })
        .id();
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let creature = scenario
        .add_creature_from_oracle(P0, "Green Red Dork", 1, 1, "{T}: Add {R}.")
        .with_color(vec![ManaColor::Green])
        .id();
    let orchard = scenario
        .add_land_from_oracle(P0, "Exotic Orchard", EXOTIC_ORCHARD)
        .id();
    let opposing = scenario
        .add_land_from_oracle(P1, "Opposing Land", "{T}: Add {C}.")
        .id();
    let mut runner = scenario.build();
    let object = runner
        .state_mut()
        .objects
        .get_mut(&opposing)
        .expect("the opposing land is on the battlefield");
    // The layers rebuild an object's abilities from its printed ones.
    for abilities in [&mut object.base_abilities, &mut object.abilities] {
        let Effect::Mana { produced, .. } = &mut *Arc::make_mut(abilities)[0].effect else {
            panic!("reach: the opposing land has a mana ability");
        };
        *produced = ManaProduction::AnyOneColorAmongPermanents {
            count: QuantityExpr::Fixed { value: 1 },
            filter: TargetFilter::Typed(
                TypedFilter::creature()
                    .controller(ControllerRef::Opponent)
                    .properties(vec![FilterProp::Tapped]),
            ),
            contribution: ManaContribution::Base,
        };
    }
    let mut runner = cast_manually(runner, spell);
    let state = runner.state().clone();
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    // Unpruned, the search certifies both paying roots inside its bound but
    // can't also prove the source's own root unpayable there, so the batch
    // isn't asserted complete.
    assert!(
        witnessed.certifies_source(forest),
        "the Forest's {{G}} pays"
    );
    assert!(
        witnessed.certifies_source(creature),
        "the creature's {{R}} unlocks the second {{G}}"
    );
    for source_id in [forest, creature] {
        let action = activation(runner.state(), source_id);
        runner.act(action).expect("the source taps");
    }
    let green = candidates(runner.state())
        .into_iter()
        .find(|action| {
            source(action) == Some(orchard)
                && !matches!(
                    action,
                    GameAction::TapLandForMana { selection } if selection.mana_type != ManaType::Green
                )
        })
        .expect("the source can add {G} once the creature is tapped");
    runner.act(green).expect("the source taps");
    if matches!(
        runner.state().waiting_for,
        WaitingFor::ChooseManaColor { .. }
    ) {
        runner
            .act(GameAction::ChooseManaColor {
                choice: ManaChoice::SingleColor(ManaType::Green),
                count: 1,
            })
            .expect("green is offered");
    }
    runner
        .act(GameAction::PassPriority)
        .expect("the payment finishes");
    assert_eq!(
        runner.state().stack.back().map(|entry| entry.id),
        Some(spell),
        "the spell is cast: {:?}",
        runner.state().waiting_for
    );
}

const CRUEL_ALLIANCE: &str = "Teamwork 2 (As an additional cost to cast this spell, you may tap any number of creatures you control with total power 2 or more.)\nExile target creature with mana value 3 or less. If this spell was cast using teamwork, instead exile target creature and you gain 3 life.";

/// CR 601.2h + CR 701.26a: a creature held for teamwork, which is decided
/// before targets since it changes them, is tapped at the payment commit, which needs it still untapped then, so pruning is off while
/// the reservation is held. The payment still finishes and taps it.
#[test]
fn a_held_tap_reservation_turns_pruning_off() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let victim = scenario
        .add_creature(P1, "Victim", 5, 5)
        .with_mana_cost(ManaCost::generic(5))
        .id();
    let tapper = scenario.add_creature(P0, "Teamwork Bear", 2, 2).id();
    let swamp = scenario.add_basic_land(P0, ManaColor::Black);
    let spell = scenario
        .add_spell_to_hand(P0, "Cruel Alliance", false)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Black],
            generic: 0,
        })
        .with_color(vec![ManaColor::Black])
        .from_oracle_text_with_keywords(&[], CRUEL_ALLIANCE)
        .id();
    let mut runner = cast_manually(scenario.build(), spell);
    loop {
        let action = match &runner.state().waiting_for {
            WaitingFor::OptionalCostChoice { .. } => GameAction::DecideOptionalCost { index: 0 },
            WaitingFor::PayCost { .. } => GameAction::SelectCards {
                cards: vec![tapper],
            },
            WaitingFor::TargetSelection { .. } => GameAction::ChooseTarget {
                target: Some(TargetRef::Object(victim)),
            },
            WaitingFor::ManaPayment { .. } => break,
            other => panic!("unexpected prompt {other:?}"),
        };
        runner.act(action).expect("the cast advances");
    }
    let state = runner.state().clone();
    assert!(
        !state
            .pending_cast
            .as_deref()
            .expect("the cast is pending")
            .deferred_tapped_permanents
            .is_empty()
            && !state.objects[&tapper].tapped,
        "reach: the creature is held untapped for the payment"
    );
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(witnessed.certifies_source(swamp));
    runner
        .act(activation(&state, swamp))
        .expect("the Swamp taps for {B}");
    runner
        .act(GameAction::PassPriority)
        .expect("the payment finishes");
    assert_eq!(
        runner.state().stack.back().map(|entry| entry.id),
        Some(spell),
        "the spell is cast: {:?}",
        runner.state().waiting_for
    );
    assert!(runner.state().objects[&tapper].tapped);
}

/// CR 602.5 + CR 106.4: a ban on activating the abilities of creatures with
/// power greater than the unspent red mana their controller has lifts once
/// `{R}` floats, so the Mountain's `{R}` that pays nothing owed is what unlocks
/// the creature paying `{G}`. Pruning is off and the Mountain is certified.
#[test]
fn an_activation_ban_reading_unspent_mana_turns_pruning_off() {
    let ban = StaticDefinition::new(StaticMode::CantBeActivated {
        who: ProhibitionScope::AllPlayers,
        source_filter: creatures_with(vec![FilterProp::PtComparison {
            stat: PtStat::Power,
            scope: PtValueScope::Current,
            comparator: Comparator::GT,
            value: QuantityExpr::Ref {
                qty: QuantityRef::UnspentMana {
                    color: Some(ManaColor::Red),
                },
            },
        }]),
        exemption: ActivationExemption::None,
        kind: None,
    });
    let (state, ids) = payment_state(vec![ManaCostShard::Green], |scenario| {
        vec![
            scenario
                .add_creature_from_oracle(P0, "Elf", 1, 1, ELF)
                .with_static_definition(ban)
                .id(),
            scenario.add_basic_land(P0, ManaColor::Red),
        ]
    });
    let (elf, mountain) = (ids[0], ids[1]);
    assert!(
        candidates(&state)
            .iter()
            .all(|action| source(action) != Some(elf)),
        "reach: the ban stops the creature with no red mana floating"
    );
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(witnessed.complete());
    assert!(
        witnessed.certifies_source(mountain),
        "the Mountain's {{R}} unlocks the {{G}}"
    );
    let mut floated = state.clone();
    activate(&mut floated, mountain, "the Mountain taps");
    assert!(
        Witnessed::of(&floated).certifies_source(elf),
        "floating {{R}} lifts the ban"
    );
}

/// CR 601.2h + CR 118.3: one of two otherwise identical `{G}` creatures is
/// chosen for an "untapped creature" sacrifice taken after the mana is paid.
/// Tapping it would make that sacrifice illegal: the Island is never called
/// unpayable, and once it is tapped, tapping the other creature pays and
/// tapping the chosen one doesn't.
#[test]
fn a_source_chosen_for_a_deferred_sacrifice_is_searched_apart() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(
            P0,
            "Witness Spell",
            true,
            "As an additional cost to cast this spell, sacrifice an untapped creature.\nDraw a card.",
        )
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue, ManaCostShard::Green],
            generic: 0,
        })
        .id();
    let island = scenario.add_basic_land(P0, ManaColor::Blue);
    let chosen = scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id();
    let twin = scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id();
    let mut runner = cast_manually(scenario.build(), spell);
    runner
        .act(GameAction::SelectCards {
            cards: vec![chosen],
        })
        .expect("the sacrifice is chosen");
    let state = runner.state().clone();
    assert!(matches!(state.waiting_for, WaitingFor::ManaPayment { .. }));
    assert!(
        state
            .pending_cast
            .as_deref()
            .expect("the cast is pending")
            .deferred_sacrificed_permanents
            .iter()
            .any(|sacrifice| matches!(
                sacrifice,
                DeferredSpellSacrifice::Selected { object_id, .. } if *object_id == chosen
            )),
        "reach: the sacrifice waits for the mana payment"
    );
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(
        !(witnessed.complete() && !witnessed.certifies_source(island)),
        "the Island is never called unpayable"
    );
    runner
        .act(activation(&state, island))
        .expect("the Island pays {U}");
    let witnessed = Witnessed::of(runner.state());
    assert!(witnessed.complete());
    assert!(
        !witnessed.certifies_source(chosen),
        "tapping the chosen creature breaks its sacrifice"
    );
    assert!(
        witnessed.certifies_source(twin),
        "tapping the other one pays {{G}}"
    );
}

/// CR 601.2h + CR 118.3: "sacrifice all untapped creatures" is a set fixed
/// when the cost is paid, after the mana. A creature that can't be sacrificed
/// must be tapped to leave that set, so its `{R}`, which pays nothing owed, is
/// what lets the `{U}` spell be cast. Pruning is off, the creature's tap is
/// certified, and paying that way casts the spell.
#[test]
fn tapping_a_creature_out_of_a_sacrifice_all_set_is_certified() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let spell = scenario
        .add_spell_to_hand_from_oracle(
            P0,
            "Witness Spell",
            true,
            "As an additional cost to cast this spell, sacrifice all untapped creatures you control.\nDraw a card.",
        )
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 0,
        })
        .id();
    let island = scenario.add_basic_land(P0, ManaColor::Blue);
    let keeper = scenario
        .add_creature_from_oracle(
            P0,
            "Unsacrificable Dork",
            1,
            1,
            "This creature can't be sacrificed.\n{T}: Add {R}.",
        )
        .id();
    let mut runner = cast_manually(scenario.build(), spell);
    let state = runner.state().clone();
    assert!(matches!(state.waiting_for, WaitingFor::ManaPayment { .. }));
    assert!(
        state
            .pending_cast
            .as_deref()
            .expect("the cast is pending")
            .deferred_sacrificed_permanents
            .iter()
            .any(|sacrifice| matches!(sacrifice, DeferredSpellSacrifice::All { .. })),
        "reach: the sacrifice-all set waits for the mana payment"
    );
    let witnessed = Witnessed::of(&state);
    assert!(!witnessed.counters.pruning_enabled);
    assert!(witnessed.complete());
    assert!(
        witnessed.certifies_source(keeper),
        "tapping the creature out of the set is part of a payment"
    );
    runner
        .act(activation(&state, keeper))
        .expect("the creature taps for {R}");
    runner
        .act(activation(runner.state(), island))
        .expect("the Island taps for {U}");
    runner
        .act(GameAction::PassPriority)
        .expect("the payment finishes");
    assert_eq!(
        runner.state().stack.back().map(|entry| entry.id),
        Some(spell),
        "the spell is cast: {:?}",
        runner.state().waiting_for
    );
}
