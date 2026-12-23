use std::ops::ControlFlow;

use engine::ai_support::current_target_selection_targets;
use engine::database::synthesis::KeywordTriggerInstaller;
use engine::game::casting::{
    activation_cost_before_target_selection,
    activation_source_and_activator_are_structurally_eligible, display_alternative_spell_casts,
    display_spell_cost, object_permits_non_controller_activation, spell_objects_available_to_cast,
};
use engine::game::combat::{
    attacker_blockability_in_maximum_free_declaration, attacker_declaration_pending_for,
    defending_player_for_attacker, is_on_attacking_team, MaximumBlockDeclarationBlockability,
};
use engine::game::combat::{
    defending_player_for_target, has_summoning_sickness, AttackTarget, AttackerInfo, CombatState,
};
use engine::game::commander::commander_tax;
use engine::game::filter::{
    matches_target_filter, player_matches_target_filter_in_state, FilterContext,
};
use engine::game::functioning_abilities::active_trigger_definitions;
use engine::game::game_object::GameObject;
use engine::game::keywords::has_flash;
use engine::game::mana_abilities::is_mana_ability;
use engine::game::restrictions::{
    ability_confined_to_sorcery_timing, spell_confined_to_sorcery_timing,
};
use engine::game::{players, turn_control};
use engine::types::ability::{
    quantity_expr_grammar_any, ControllerRef, FilterGrammarNode, ManaProduction, ObjectProperty,
    ParsedCondition, QuantityExpr, QuantityRef, StaticCondition, TapCreaturesAggregateStat,
    TapCreaturesRequirement,
};
use engine::types::ability::{
    AbilityCondition, AbilityCost, AbilityDefinition, AbilityKind, ActivationRestriction,
    Comparator, ContinuousModification, DamageKindFilter, DoublePTMode, Duration, Effect,
    EffectScope, FilterProp, GameRestriction, ProhibitedActivity, PtStat, PtValue, PtValueScope,
    ResolvedAbility, RestrictionExpiry, RestrictionPlayerScope, StaticDefinition, TapStateChange,
    TargetFilter, TargetRef, TriggerCondition, TriggerDefinition, TypedFilter,
};
use engine::types::ability_visit::{self, DefinitionNode};
use engine::types::actions::GameAction;
use engine::types::card_type::{CardType, CoreType};
use engine::types::counter::CounterType;
use engine::types::game_state::{GameState, StackEntry, StackEntryKind, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::{Keyword, KeywordKind};
use engine::types::mana::{ManaColor, ManaCost};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::triggers::{AttackTargetFilter, TriggerMode};
use engine::types::zones::Zone;

use crate::ability_chain::collect_chain_effects;
use crate::eval::StrategicIntent;
use crate::features::DeckFeatures;
use crate::tactical_gate::object_pays_off_casts;

use super::activation::turn_only;
use super::context::{collect_ability_effects, collect_resolved_abilities, PolicyContext};
use super::effect_classify::{
    effect_is_combat_trick_payload, extract_target_filter, precombat_main_is_last_trick_window,
    pt_value_is_non_negative, spell_resolution_effects, targets_creatures_only, CombatBinding,
    TimingSubject,
};
use super::registry::{
    DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy, STRONG_MAX,
};
use super::ritual_sink::{
    activation_mana_value, cast_trigger_matches, command_zone_object_pays_off_casts,
    delayed_event_triggers, sacrifices_a_source_the_ai_does_not_control,
    too_large_to_scan_per_offer, DelayedResolution, ProbeBudget, SourcedTrigger,
    MAX_BATTLEFIELD_SCAN, MAX_SINK_SCAN_OBJECTS, MAX_STACK_SCAN,
};
use super::stack_awareness::{
    assess_spell_impact, foreign_counter_target_of_ai, COUNTER_BREAK_EVEN_IMPACT,
    COUNTER_IMPACT_THRESHOLD,
};
use super::strategy_helpers::{
    targetable_threat_value, untapped_opponent_blocker_value, visible_opponent_creature_value,
};
#[cfg(test)]
use engine::types::game_state::CastPaymentMode;

pub struct EffectTimingPolicy;

impl EffectTimingPolicy {
    pub fn score(&self, ctx: &PolicyContext<'_>) -> f64 {
        let mut score = score_action_shape(ctx);

        for effect in ctx.effects() {
            score += match effect {
                Effect::Destroy { .. } => removal_score(ctx),
                Effect::DealDamage { .. } => burn_score(ctx),
                Effect::Counter { .. } => counterspell_score(ctx),
                _ => 0.0,
            };
        }

        // CR 611.2a + CR 514.2: a combat-window payload is priced only when the candidate itself
        // resolves it, so a permanent spell is not timed by what its abilities do later, and it is
        // priced once per candidate. A payload beside value that lands elsewhere keeps the combat
        // window and takes no penalty out of it: waiting would cost the rest.
        score += match CombatBinding::of_candidate(ctx, &own_resolution_effects(ctx)) {
            CombatBinding::Whole => combat_trick_score(ctx),
            CombatBinding::Partial => combat_trick_score(ctx).max(0.0),
            CombatBinding::Unbound => 0.0,
        };

        score
    }
}

/// The effects the candidate itself resolves. A cast spell resolves its spell abilities
/// ([`spell_resolution_effects`]); every other candidate's [`PolicyContext::effects`] is
/// already the one ability it activates, chooses modes for, or targets with.
fn own_resolution_effects<'a>(ctx: &PolicyContext<'a>) -> Vec<&'a Effect> {
    match &ctx.candidate.action {
        GameAction::CastSpell { .. } => ctx
            .cast_facts()
            .map(|facts| spell_resolution_effects(&facts))
            .unwrap_or_default(),
        _ => ctx.effects(),
    }
}

impl TacticalPolicy for EffectTimingPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::EffectTiming
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[
            DecisionKind::PlayLand,
            DecisionKind::CastSpell,
            DecisionKind::ActivateAbility,
            DecisionKind::SelectTarget,
        ]
    }

    fn activation(
        &self,
        features: &DeckFeatures,
        state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        turn_only(features, state)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        if let Some(verdict) = cast_prohibition_into_an_empty_turn(ctx) {
            return verdict;
        }
        if matches!(
            ctx.decision.waiting_for,
            WaitingFor::TargetSelection { .. }
                | WaitingFor::TriggerTargetSelection { .. }
                | WaitingFor::MultiTargetSelection { .. }
                | WaitingFor::CopyRetarget { .. }
                | WaitingFor::RetargetChoice { .. }
                | WaitingFor::DistributeAmong { .. }
                | WaitingFor::MoveCountersDistribution { .. }
                | WaitingFor::RemoveCountersChoice { .. }
        ) {
            return match &ctx.candidate.action {
                GameAction::ChooseTarget {
                    target: Some(target),
                } => evasion_target_verdict(ctx, target),
                _ => PolicyVerdict::neutral(PolicyReason::new(
                    "effect_timing_unsupported_target_selection",
                )),
            };
        }

        PolicyVerdict::Score {
            delta: self.score(ctx),
            reason: PolicyReason::new("effect_timing_score"),
        }
    }
}

/// Whether `effect` forbids other players to cast spells or activate
/// abilities for the rest of this turn (CR 101.2: the "can't" wins) — the
/// Silence / Orim's Chant shape — and whether that forbids casting.
fn prohibition_of_others_this_turn(effect: &Effect) -> Option<bool> {
    let Effect::AddRestriction {
        restriction:
            GameRestriction::ProhibitActivity {
                affected_players,
                expiry: RestrictionExpiry::EndOfTurn,
                activity,
                ..
            },
    } = effect
    else {
        return None;
    };
    if !matches!(
        affected_players,
        RestrictionPlayerScope::OpponentsOfSourceController
            | RestrictionPlayerScope::TargetedPlayer
            | RestrictionPlayerScope::ParentTargetedPlayer
    ) {
        return None;
    }
    match activity {
        ProhibitedActivity::CastSpells { .. } => Some(true),
        ProhibitedActivity::ActivateAbilities { .. } => Some(false),
        _ => None,
    }
}

/// Card-local class check: an instant or sorcery whose every unconditional
/// instruction is a this-turn prohibition on other players
/// ([`prohibition_of_others_this_turn`]) and at least one forbids casting
/// spells. A rider that only happens when an additional cost was paid (Orim's
/// Chant's kicker, CR 702.33d) is optional and left out; anything else (a
/// cantrip, Abeyance's draw) makes the card something more than the
/// prohibition.
fn is_cast_prohibition_only(object: &GameObject) -> bool {
    if !object
        .card_types
        .core_types
        .iter()
        .any(|core_type| matches!(core_type, CoreType::Instant | CoreType::Sorcery))
    {
        return false;
    }
    let mut forbids_casting = false;
    for ability in object
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
    {
        let mut node = Some(ability);
        while let Some(current) = node {
            if !matches!(
                current.condition,
                Some(AbilityCondition::AdditionalCostPaid { .. })
            ) {
                if current.else_ability.is_some() {
                    return false;
                }
                match prohibition_of_others_this_turn(&current.effect) {
                    Some(casting) => forbids_casting |= casting,
                    None => return false,
                }
            }
            node = current.sub_ability.as_deref();
        }
    }
    forbids_casting
}

/// A spell that only stops opponents casting spells this turn, cast on the
/// AI's own turn with nothing on the stack worth shielding while it has
/// nothing to do under that cover, just spends the card: no opponent spell was
/// coming in a window the AI uses. Rejected only then:
///
/// * the AI's own turn (`turn_decision_maker`) and no stack entry worth
///   shielding ([`stack_entry_worth_shielding`]) — on an opponent's turn, in
///   response to an opponent, or over a high-stakes spell of its own, the
///   prohibition stops a real play;
/// * no affordable follow-up in this window: no other nonland, non-prohibition,
///   proactive (not idle by [`reactive_spell_is_idle`]) spell in hand, the command zone
///   (`commander_tax`), or another castable
///   zone (`spell_objects_available_to_cast`) — nor any legal alternative
///   casting method (`display_alternative_spell_casts`, e.g. Morph/Disguise,
///   Prototype, Evoke, Adventure/Omen, Split/MDFC back face) — whose effective
///   cost fits within what `mana_capacity` leaves after `display_spell_cost`
///   and whose timing is castable now (CR 307.1, CR 304.1, CR 702.8a), and no
///   non-mana activated ability whose mana cost fits on the AI's battlefield
///   or on another player's permanent that lets the AI activate it (CR 602.2,
///   [`activation_fits`]);
/// * no meaningful attack ([`is_meaningful_attack`]) in progress
///   (`DeclareAttackers` / `DeclareBlockers`, or `CombatDamage` before regular
///   combat damage is dealt: CR 510.4) or still to come before combat (from
///   untapped creatures that can attack: CR 302.6), counting only the payoffs
///   of the attack's [`CombatStage`] still ahead;
/// * no cast payoff on the AI's battlefield; another player's permanent the
///   AI may activate is no cast payoff of the AI's. Nor one off the
///   battlefield: a delayed trigger of the AI's (CR 603.7a) that this cast
///   sets off and that does more than copy the spell (CR 707.10: a copy of
///   the prohibition stops nothing more), or an object of the AI's in the
///   command zone that pays off casts there
///   ([`command_zone_object_pays_off_casts`], CR 114.4 + CR 113.6b).
///
/// Card-local class check first; then reads `mana_capacity`,
/// `display_spell_cost`, and `display_alternative_spell_casts`, checks hand,
/// command-zone, and castable other-zone follow-ups, and walks the AI's
/// battlefield, the AI's delayed triggers and its command zone once (no
/// target sweep). A state or decision too large to scan
/// ([`too_large_to_scan_per_offer`]), or more than [`MAX_SINK_SCAN_OBJECTS`]
/// objects across those scans, or running out of time, leaves the spell
/// unassessed.
fn cast_prohibition_into_an_empty_turn(ctx: &PolicyContext<'_>) -> Option<PolicyVerdict> {
    let GameAction::CastSpell { object_id, .. } = &ctx.candidate.action else {
        return None;
    };
    let object = ctx.state.objects.get(object_id)?;
    if !is_cast_prohibition_only(object) {
        return None;
    }
    let neutral = |kind: &'static str| Some(PolicyVerdict::neutral(PolicyReason::new(kind)));
    if too_large_to_scan_per_offer(ctx) {
        return neutral("cast_prohibition_unassessed");
    }
    let scans = ProbeBudget::new(MAX_SINK_SCAN_OBJECTS as u32);
    if turn_control::turn_decision_maker(ctx.state) != ctx.ai_player
        || ctx
            .state
            .stack
            .iter()
            .any(|entry| stack_entry_worth_shielding(ctx, entry))
    {
        return neutral("cast_prohibition_live_window");
    }
    let main_phase = matches!(
        ctx.state.phase,
        Phase::PreCombatMain | Phase::PostCombatMain
    );
    // Every source's real yield (Ancient Tomb's {C}{C}), not one per source;
    // the sweep runs only for a class member on the AI's idle own turn.
    let self_cost = display_spell_cost(ctx.state, ctx.ai_player, *object_id)
        .map_or_else(|| object.mana_cost.mana_value(), |cost| cost.mana_value());
    let reach = crate::reach::mana_capacity(ctx.state, ctx.ai_player).saturating_sub(self_cost);
    let player = ctx.state.players.get(ctx.ai_player.0 as usize)?;
    // A card a live combo holds for its line is not cast this turn on its own.
    let held = |card: &GameObject| {
        ctx.context
            .pursuit
            .holds(ctx.state, ctx.ai_player, &card.name)
    };
    let follow_up_card = |card: &GameObject| {
        !card.card_types.core_types.contains(&CoreType::Land)
            && !is_cast_prohibition_only(card)
            && !held(card)
            && !reactive_spell_is_idle(ctx.state, ctx.ai_player, card)
            && (main_phase
                || card.card_types.core_types.contains(&CoreType::Instant)
                || has_flash(card))
    };
    let alternative_follow_up_fits = |card: &GameObject| {
        !is_cast_prohibition_only(card)
            && !held(card)
            && display_alternative_spell_casts(ctx.state, ctx.ai_player, card.id)
                .into_iter()
                .any(|alt| {
                    // `display_alternative_spell_casts` emits `NoCost` only for
                    // already-validated zero-mana non-mana alternatives (e.g. pitch Evoke).
                    (alt.instant_speed || main_phase)
                        && matches!(alt.mana_cost, ManaCost::Cost { .. } | ManaCost::NoCost)
                        && alt.mana_cost.mana_value() <= reach
                })
    };
    let follow_up_fits = |card: &GameObject, printed_price: u32| {
        let normal_fits = follow_up_card(card)
            && if matches!(card.mana_cost, ManaCost::Cost { .. }) && printed_price <= reach {
                true
            } else {
                // CR 601.2f: consult the engine's cost-modification authority
                // (e.g., Goblin Electromancer, Ragemonger, Affinity) when the
                // printed mana value alone exceeds `reach` or has no printed cost.
                display_spell_cost(ctx.state, ctx.ai_player, card.id).is_some_and(|effective| {
                    matches!(effective, ManaCost::Cost { .. }) && effective.mana_value() <= reach
                })
            };
        normal_fits || alternative_follow_up_fits(card)
    };
    let Some(hand_follow_up) = any_within(ctx, &scans, player.hand.iter().copied(), |id| {
        id != *object_id
            && ctx
                .state
                .objects
                .get(&id)
                .is_some_and(|card| follow_up_fits(card, card.mana_cost.mana_value()))
    }) else {
        return neutral("cast_prohibition_unassessed");
    };
    if hand_follow_up {
        return neutral("cast_prohibition_follow_up");
    }
    // CR 903.8: a commander in the command zone is cast from there for its
    // mana cost plus {2} per earlier cast from there, and is not in the hand.
    // Cast alone it is no turn worth the prohibition: it is a follow-up only
    // as a card of a live combo the seat is putting together.
    let Some(commander_follow_up) =
        any_within(ctx, &scans, ctx.state.command_zone.iter().copied(), |id| {
            ctx.state.objects.get(&id).is_some_and(|card| {
                card.owner == ctx.ai_player
                    && card.is_commander
                    && ctx
                        .context
                        .pursuit
                        .names(ctx.state, ctx.ai_player, &card.name)
                    && follow_up_fits(
                        card,
                        card.mana_cost
                            .mana_value()
                            .saturating_add(commander_tax(ctx.state, id)),
                    )
            })
        })
    else {
        return neutral("cast_prohibition_unassessed");
    };
    if commander_follow_up {
        return neutral("cast_prohibition_follow_up");
    }
    // CR 601.2a: spells castable from graveyard (Escape, Flashback,
    // Yawgmoth's Will), exile (PlayFromExile, Foretell, Plot), or top of
    // library via active engine permissions are follow-ups too.
    let castable = spell_objects_available_to_cast(ctx.state, ctx.ai_player)
        .into_iter()
        .filter(|id| {
            id != object_id
                && ctx
                    .state
                    .objects
                    .get(id)
                    .is_some_and(|card| !matches!(card.zone, Zone::Hand | Zone::Command))
        });
    let other_zone_follow_up = any_within(ctx, &scans, castable, |id| {
        let Some(card) = ctx.state.objects.get(&id) else {
            return false;
        };
        let normal_fits = follow_up_card(card)
            && display_spell_cost(ctx.state, ctx.ai_player, id)
                .as_ref()
                .filter(|cost| matches!(cost, ManaCost::Cost { .. }))
                .or_else(|| {
                    matches!(card.mana_cost, ManaCost::Cost { .. }).then_some(&card.mana_cost)
                })
                .is_some_and(|cost| cost.mana_value() <= reach);
        normal_fits || alternative_follow_up_fits(card)
    });
    match other_zone_follow_up {
        None => return neutral("cast_prohibition_unassessed"),
        Some(true) => return neutral("cast_prohibition_follow_up"),
        Some(false) => {}
    }
    // CR 508 / CR 509 / CR 510.4: Protect ongoing attacks in DeclareAttackers,
    // DeclareBlockers, and the first-strike priority window of CombatDamage
    // before regular combat damage is dealt. Once regular damage has resolved,
    // no further combat damage step remains to shield.
    let attacking_now = ctx.state.combat.as_ref().filter(|combat| {
        !combat.attackers.is_empty()
            && (matches!(
                ctx.state.phase,
                Phase::DeclareAttackers | Phase::DeclareBlockers
            ) || (ctx.state.phase == Phase::CombatDamage && !combat.regular_damage_done))
    });
    if let Some(combat) = attacking_now {
        let stage = if ctx.state.phase == Phase::DeclareAttackers {
            CombatStage::AttackersDeclared
        } else {
            CombatStage::BlockersDeclared
        };
        let attackers = combat.attackers.iter().filter_map(|info| {
            let attacker = ctx.state.objects.get(&info.object_id)?;
            Some((
                attacker,
                DamageReach::in_combat(ctx.state, combat, info, attacker),
            ))
        });
        match is_meaningful_attack(ctx, attackers, stage, &scans) {
            None => return neutral("cast_prohibition_unassessed"),
            Some(true) => return neutral("cast_prohibition_covers_attack"),
            Some(false) => {}
        }
    }
    let before_combat = matches!(
        ctx.state.phase,
        Phase::Untap | Phase::Upkeep | Phase::Draw | Phase::PreCombatMain | Phase::BeginCombat
    );
    // CR 508.1a: an attacker must be untapped and able to attack (CR 302.6).
    let potential_attackers = ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|object| {
            before_combat
                && object.controller == ctx.ai_player
                && !object.tapped
                && object.card_types.core_types.contains(&CoreType::Creature)
                && !has_summoning_sickness(object)
        })
        .map(|object| (object, DamageReach::before_attacks(object)));
    match is_meaningful_attack(ctx, potential_attackers, CombatStage::BeforeAttacks, &scans) {
        None => return neutral("cast_prohibition_unassessed"),
        Some(true) => return neutral("cast_prohibition_covers_attack"),
        Some(false) => {}
    }
    for object in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|object| {
            object.controller == ctx.ai_player
                || object_permits_non_controller_activation(ctx.state, ctx.ai_player, object)
        })
    {
        if !scans.take(ctx) {
            return neutral("cast_prohibition_unassessed");
        }
        if object
            .abilities
            .iter()
            .enumerate()
            .any(|(index, ability)| activation_fits(ctx, object, index, ability, reach, main_phase))
        {
            return neutral("cast_prohibition_follow_up");
        }
        // CR 603.2: a cast payoff's trigger is its controller's.
        if object.controller == ctx.ai_player && object_pays_off_casts(object) {
            return neutral("cast_prohibition_cast_payoff");
        }
    }
    for delayed in &ctx.state.delayed_triggers {
        if !scans.take(ctx) {
            return neutral("cast_prohibition_unassessed");
        }
        let set_off = delayed.controller == ctx.ai_player
            && delayed_event_triggers(&delayed.condition).any(|trigger| {
                cast_trigger_matches(
                    ctx,
                    SourcedTrigger::detached(delayed.source_id, delayed.controller, trigger),
                    object,
                    None,
                )
            });
        if set_off && DelayedResolution::read(&delayed.ability).does_more {
            return neutral("cast_prohibition_cast_payoff");
        }
    }
    for payoff in ctx
        .state
        .command_zone
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|payoff| payoff.controller == ctx.ai_player)
    {
        if !scans.take(ctx) {
            return neutral("cast_prohibition_unassessed");
        }
        if command_zone_object_pays_off_casts(payoff) {
            return neutral("cast_prohibition_cast_payoff");
        }
    }
    Some(PolicyVerdict::reject(PolicyReason::new(
        "cast_prohibition_empty_turn",
    )))
}

/// Whether any of `ids` passes `fits`, spending one of `scans` per object:
/// `None` once the budget or the verdict's time runs out first.
fn any_within(
    ctx: &PolicyContext<'_>,
    scans: &ProbeBudget,
    ids: impl IntoIterator<Item = ObjectId>,
    mut fits: impl FnMut(ObjectId) -> bool,
) -> Option<bool> {
    for id in ids {
        if !scans.take(ctx) {
            return None;
        }
        if fits(id) {
            return Some(true);
        }
    }
    Some(false)
}

/// Total combat damage at which an attack is worth shielding even from a
/// single creature.
const MEANINGFUL_ATTACK_DAMAGE: i32 = 2;

/// How far combat has gone for the attack a prohibition would cover, and so
/// which of its payoffs are still ahead.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CombatStage {
    /// CR 508.1: attackers are not declared yet; attack, block, and damage
    /// payoffs are all ahead.
    BeforeAttacks,
    /// CR 508.3a: attack triggers have fired; block and damage payoffs remain.
    AttackersDeclared,
    /// CR 509.1h: blocks are settled and their triggers have fired; only
    /// combat damage remains.
    BlockersDeclared,
}

/// Where an attacker's combat damage still to come can go (CR 510.1).
struct DamageReach {
    /// The combat damage it has left to deal ([`combat_damage_left`]).
    dealt: i32,
    /// How much of it a player is dealt: all of it while it is unblocked and
    /// attacks a player; once blocked, only what trample carries past lethal
    /// damage to its blockers (CR 702.19b), and otherwise none (CR 510.1c);
    /// none when it attacks a planeswalker or battle.
    to_player: i32,
    /// What it attacks, once declared (CR 508.1b); before that, an opponent
    /// of the AI's choosing.
    attack_target: Option<AttackTarget>,
    /// The permanents its damage reaches: its blockers still on the
    /// battlefield once it is blocked, or the planeswalker or battle it
    /// attacks while unblocked.
    permanents: Vec<ObjectId>,
}

impl DamageReach {
    /// Before attackers are declared: all of it, at an opponent.
    fn before_attacks(attacker: &GameObject) -> Self {
        let dealt = combat_damage_of(attacker);
        Self {
            dealt,
            to_player: dealt,
            attack_target: None,
            permanents: Vec::new(),
        }
    }

    /// For `info`, an attacker of the current combat: blocked or not (CR
    /// 509.1h), and what it attacks.
    fn in_combat(
        state: &GameState,
        combat: &CombatState,
        info: &AttackerInfo,
        attacker: &GameObject,
    ) -> Self {
        let dealt = combat_damage_left(attacker, combat.first_strike_done);
        let blockers: Vec<&GameObject> = if info.blocked {
            combat
                .blocker_assignments
                .get(&info.object_id)
                .into_iter()
                .flatten()
                .filter_map(|id| state.objects.get(id))
                .filter(|blocker| blocker.zone == Zone::Battlefield)
                .collect()
        } else {
            Vec::new()
        };
        let to_player = match info.attack_target {
            AttackTarget::Player(_) if !info.blocked => dealt,
            AttackTarget::Player(_) if attacker.has_keyword(&Keyword::Trample) => {
                let deathtouch = attacker.has_keyword(&Keyword::Deathtouch);
                let lethal = blockers.iter().fold(0i32, |sum, blocker| {
                    sum.saturating_add(lethal_damage_to(blocker, deathtouch))
                });
                dealt.saturating_sub(lethal).max(0)
            }
            AttackTarget::Player(_) | AttackTarget::Planeswalker(_) | AttackTarget::Battle(_) => 0,
        };
        let permanents = match info.attack_target {
            _ if info.blocked => blockers.iter().map(|blocker| blocker.id).collect(),
            AttackTarget::Planeswalker(id) | AttackTarget::Battle(id) => vec![id],
            AttackTarget::Player(_) => Vec::new(),
        };
        Self {
            dealt,
            to_player,
            attack_target: Some(info.attack_target),
            permanents,
        }
    }

    /// The player it attacks, once declared.
    fn defender(&self) -> Option<PlayerId> {
        match self.attack_target {
            Some(AttackTarget::Player(player)) => Some(player),
            _ => None,
        }
    }
}

/// CR 702.19b + CR 702.2c: the damage `blocker` must be assigned before a
/// trampler's excess goes on: what its toughness has left past damage
/// already marked, or 1 from a deathtouch source.
fn lethal_damage_to(blocker: &GameObject, deathtouch: bool) -> i32 {
    let left = blocker
        .toughness
        .unwrap_or(0)
        .saturating_sub(i32::try_from(blocker.damage_marked).unwrap_or(i32::MAX))
        .max(0);
    if deathtouch {
        left.min(1)
    } else {
        left
    }
}

/// Whether these attackers are pressure worth a prohibition's cover: two or
/// more of them, at least [`MEANINGFUL_ATTACK_DAMAGE`] total combat damage
/// left to deal, enough to take an opponent's last life (CR 119.6 + CR
/// 704.5a), or a lone attacker whose attack still pays off at `stage`
/// ([`lone_attack_pays_off`]). A lone one-power creature with nothing riding
/// on its attack is not; the card would be spent to protect almost nothing.
/// `None` once `scans` runs out.
fn is_meaningful_attack<'a>(
    ctx: &PolicyContext<'_>,
    attackers: impl Iterator<Item = (&'a GameObject, DamageReach)>,
    stage: CombatStage,
    scans: &ProbeBudget,
) -> Option<bool> {
    let mut count = 0usize;
    let mut damage = 0i32;
    let mut lone = None;
    for (attacker, reach) in attackers {
        count += 1;
        damage = damage.saturating_add(reach.dealt);
        lone = Some((attacker, reach));
    }
    let Some((attacker, reach)) = lone else {
        return Some(false);
    };
    if count >= 2
        || damage >= MEANINGFUL_ATTACK_DAMAGE
        || players::opponents(ctx.state, ctx.ai_player)
            .into_iter()
            .filter_map(|opponent| ctx.state.players.get(opponent.0 as usize))
            .any(|opponent| damage >= opponent.life)
    {
        return Some(true);
    }
    lone_attack_pays_off(ctx, attacker, &reach, stage, scans)
}

/// Whether a lone `attacker` gains something at `stage` beyond its combat
/// damage's life loss: a keyword of its own ([`attacker_keyword_pays_off`]),
/// lethal commander damage to the player it can still hit, Exalted on a
/// permanent the AI controls before attackers are declared (CR 702.83a + CR
/// 702.83b: it attacks alone), or a trigger the attack fires
/// ([`trigger_pays_off_attack`], CR 603.2) on a permanent the AI controls or
/// on the attacker, a delayed trigger of the AI's (CR 603.7a) read from its
/// source, or an object of the AI's in the command zone whose trigger
/// functions there (CR 114.4 + CR 113.6b). One of `scans` per permanent,
/// delayed trigger and command-zone object read; `None` once it runs out.
fn lone_attack_pays_off(
    ctx: &PolicyContext<'_>,
    attacker: &GameObject,
    reach: &DamageReach,
    stage: CombatStage,
    scans: &ProbeBudget,
) -> Option<bool> {
    if attacker_keyword_pays_off(ctx, attacker, stage, reach)
        || commander_damage_is_lethal(ctx, attacker, reach)
    {
        return Some(true);
    }
    for source in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|source| source.controller == ctx.ai_player || source.id == attacker.id)
    {
        if !scans.take(ctx) {
            return None;
        }
        if stage == CombatStage::BeforeAttacks && source.has_keyword(&Keyword::Exalted) {
            return Some(true);
        }
        if active_trigger_definitions(ctx.state, source).any(|active| {
            !installed_by_a_weighed_keyword(source, active.definition)
                && trigger_pays_off_attack(ctx, source, active.definition, attacker, stage, reach)
        }) {
            return Some(true);
        }
    }
    for delayed in &ctx.state.delayed_triggers {
        if !scans.take(ctx) {
            return None;
        }
        // A delayed trigger's filters are read from the object that made it.
        let Some(source) = ctx.state.objects.get(&delayed.source_id) else {
            continue;
        };
        if delayed.controller == ctx.ai_player
            && delayed_event_triggers(&delayed.condition).any(|trigger| {
                trigger_pays_off_attack(ctx, source, trigger, attacker, stage, reach)
            })
        {
            return Some(true);
        }
    }
    for source in ctx
        .state
        .command_zone
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|source| source.controller == ctx.ai_player)
    {
        if !scans.take(ctx) {
            return None;
        }
        if active_trigger_definitions(ctx.state, source).any(|active| {
            trigger_pays_off_attack(ctx, source, active.definition, attacker, stage, reach)
        }) {
            return Some(true);
        }
    }
    Some(false)
}

/// Whether one of `attacker`'s own keywords pays off at `stage`:
/// * before attackers are declared, a "whenever this creature attacks"
///   keyword: Annihilator (CR 702.86a), Melee (CR 702.121a), Mobilize
///   (CR 702.181a), Dethrone against an opponent with the most life, tied
///   included (CR 702.105a), and Myriad beside a second opponent
///   (CR 702.116a);
/// * before blockers are declared, a block or unblocked keyword: Afflict
///   (CR 702.130a), Bushido (CR 702.45a), Flanking (CR 702.25a), and Frenzy
///   (CR 702.68a);
/// * while it deals a player combat damage (CR 510.1a: none at zero power,
///   so nothing triggers, CR 120.8), a keyword riding on that damage: infect
///   (CR 702.90b), toxic (CR 702.164c), Poisonous (CR 702.70a), Ingest
///   (CR 702.115a), and Renown before it is renowned (CR 702.112a).
///
/// Alone, Battle cry pumps no other attacker (CR 702.91a), Mentor has no
/// other attacker with less power to target (CR 702.134a), Training no other
/// attacker with greater power (CR 702.149a), Enlist no creature left
/// untapped beside it that could attack (CR 702.154a), Provoke only forces a
/// block (CR 702.39a), and Rampage pumps only past a first blocker
/// (CR 702.23a): none of them pays off.
fn attacker_keyword_pays_off(
    ctx: &PolicyContext<'_>,
    attacker: &GameObject,
    stage: CombatStage,
    reach: &DamageReach,
) -> bool {
    let opponents = players::opponents(ctx.state, ctx.ai_player);
    let life = |player: PlayerId| ctx.state.players.get(player.0 as usize).map(|p| p.life);
    let most_life = opponents
        .iter()
        .chain(std::iter::once(&ctx.ai_player))
        .filter_map(|player| life(*player))
        .max();
    let hits_player = reach.to_player > 0;
    attacker.keywords.iter().any(|keyword| match keyword {
        Keyword::Annihilator(_) | Keyword::Melee | Keyword::Mobilize(_) => {
            stage == CombatStage::BeforeAttacks
        }
        Keyword::Dethrone => {
            stage == CombatStage::BeforeAttacks
                && opponents
                    .iter()
                    .any(|opponent| life(*opponent).is_some() && life(*opponent) == most_life)
        }
        Keyword::Myriad => stage == CombatStage::BeforeAttacks && opponents.len() >= 2,
        Keyword::Afflict(_) | Keyword::Bushido(_) | Keyword::Flanking | Keyword::Frenzy(_) => {
            stage != CombatStage::BlockersDeclared
        }
        Keyword::Infect | Keyword::Toxic(_) | Keyword::Poisonous(_) | Keyword::Ingest => {
            hits_player
        }
        Keyword::Renown(_) => hits_player && !attacker.is_renowned,
        Keyword::Battlecry
        | Keyword::Mentor
        | Keyword::Training
        | Keyword::Enlist
        | Keyword::Provoke
        | Keyword::Rampage(_) => false,
        _ => false,
    })
}

/// Whether `trigger` is one a keyword of `source`'s installs whose payoff
/// [`attacker_keyword_pays_off`] or the Exalted check already weighs, so it
/// is not read again as a trigger (CR 702.86a, CR 702.91a and the others
/// listed there are triggered abilities the engine installs from the
/// keyword).
fn installed_by_a_weighed_keyword(source: &GameObject, trigger: &TriggerDefinition) -> bool {
    source
        .keywords
        .iter()
        .filter(|keyword| {
            matches!(
                keyword,
                Keyword::Annihilator(_)
                    | Keyword::Melee
                    | Keyword::Mobilize(_)
                    | Keyword::Dethrone
                    | Keyword::Myriad
                    | Keyword::Afflict(_)
                    | Keyword::Bushido(_)
                    | Keyword::Flanking
                    | Keyword::Frenzy(_)
                    | Keyword::Poisonous(_)
                    | Keyword::Ingest
                    | Keyword::Renown(_)
                    | Keyword::Exalted
                    | Keyword::Battlecry
                    | Keyword::Mentor
                    | Keyword::Training
                    | Keyword::Enlist
                    | Keyword::Provoke
                    | Keyword::Rampage(_)
            )
        })
        .any(|keyword| KeywordTriggerInstaller::trigger_matches_keyword_kind(trigger, keyword))
}

/// Whether `trigger`, functioning on `source`, fires for a lone `attacker`'s
/// attack at or after `stage`, and its condition holds for that attack
/// ([`lone_attack_condition`]):
/// * an attack trigger (CR 508.3a, CR 508.3b, CR 508.3d) only before
///   attackers are declared ([`attack_trigger_fires`]);
/// * a blocked or unblocked trigger (CR 509.3c, CR 509.3d, CR 509.1h) only
///   before blockers are declared, for an attacker its filter admits — or
///   with no filter, the source itself — attacking a target its
///   attack-target filter admits ([`attacked_target_fits`]);
/// * a combat-damage trigger only when the attacker's damage reaches a
///   recipient its filter admits, in an amount it admits
///   ([`damage_trigger_fires`]), from a source its filter admits.
fn trigger_pays_off_attack(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    trigger: &TriggerDefinition,
    attacker: &GameObject,
    stage: CombatStage,
    reach: &DamageReach,
) -> bool {
    if trigger
        .condition
        .as_ref()
        .is_some_and(|condition| lone_attack_condition(condition) != Some(true))
    {
        return false;
    }
    let context = FilterContext::from_source(ctx.state, source.id);
    let admits_attacker =
        |filter: &TargetFilter| matches_target_filter(ctx.state, attacker.id, filter, &context);
    match trigger.mode {
        TriggerMode::Attacks
        | TriggerMode::EntersOrAttacks
        | TriggerMode::AttacksOrBlocks
        | TriggerMode::AttackersDeclared
        | TriggerMode::AttackersDeclaredOneTarget
        | TriggerMode::YouAttack => {
            stage == CombatStage::BeforeAttacks
                && attack_trigger_fires(ctx, source, trigger, attacker)
        }
        TriggerMode::YouAttackUnblocked => {
            stage != CombatStage::BlockersDeclared
                && trigger.valid_card.as_ref().is_none_or(admits_attacker)
                && attacked_target_fits(ctx, source, trigger, reach.attack_target, true)
        }
        TriggerMode::AttackerBlocked
        | TriggerMode::AttackerBlockedOnce
        | TriggerMode::AttackerBlockedByCreature
        | TriggerMode::AttackerUnblocked
        | TriggerMode::AttackerUnblockedOnce
        | TriggerMode::BecomesBlocked
        | TriggerMode::BlocksOrBecomesBlocked => {
            stage != CombatStage::BlockersDeclared
                && trigger
                    .valid_card
                    .as_ref()
                    .map_or(source.id == attacker.id, admits_attacker)
                && attacked_target_fits(ctx, source, trigger, reach.attack_target, false)
        }
        TriggerMode::DamageDone
        | TriggerMode::DamageDoneOnce
        | TriggerMode::DamageDealtOnce
        | TriggerMode::DamageDoneOnceByController => {
            trigger.damage_kind != DamageKindFilter::NoncombatOnly
                && trigger.valid_source.as_ref().is_none_or(admits_attacker)
                && damage_trigger_fires(ctx, source, trigger, reach, &context)
        }
        _ => false,
    }
}

/// CR 603.4: whether `condition` holds when a creature attacks alone. A
/// count of the other attackers reads the lone attack (CR 506.5: there are
/// none), and "and", "or", "not" and an event-time reading combine such
/// counts. Any other condition reads something the attack can't settle
/// beforehand: `None`, and the trigger is not counted.
fn lone_attack_condition(condition: &TriggerCondition) -> Option<bool> {
    match condition {
        TriggerCondition::MinCoAttackers { minimum, .. } => Some(*minimum == 0),
        TriggerCondition::Not { condition } => lone_attack_condition(condition).map(|holds| !holds),
        TriggerCondition::EventTime { condition } => lone_attack_condition(condition),
        TriggerCondition::And { conditions } => {
            let mut all = Some(true);
            for holds in conditions.iter().map(lone_attack_condition) {
                match holds {
                    Some(false) => return Some(false),
                    None => all = None,
                    Some(true) => {}
                }
            }
            all
        }
        TriggerCondition::Or { conditions } => {
            let mut any = Some(false);
            for holds in conditions.iter().map(lone_attack_condition) {
                match holds {
                    Some(true) => return Some(true),
                    None => any = None,
                    Some(false) => {}
                }
            }
            any
        }
        _ => None,
    }
}

/// CR 510.1a + CR 120.8: whether a combat-damage `trigger` on `source` fires
/// for the damage in `reach`: a player it can still hit (an opponent before
/// attackers are declared, then the player it attacks), dealt more than 0,
/// or a permanent its damage reaches, each matching the trigger's recipient
/// filter, in an amount its threshold admits (CR 120.1 + CR 603.2c).
fn damage_trigger_fires(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    trigger: &TriggerDefinition,
    reach: &DamageReach,
    context: &FilterContext<'_>,
) -> bool {
    let amount_fits = |amount: i32| {
        amount > 0
            && trigger.damage_amount.as_ref().is_none_or(|amount_filter| {
                amount_filter.comparator.evaluate(
                    amount,
                    i32::try_from(amount_filter.threshold).unwrap_or(i32::MAX),
                )
            })
    };
    let player_hit = amount_fits(reach.to_player)
        && match reach.defender() {
            Some(defender) => trigger.valid_target.as_ref().is_none_or(|filter| {
                player_matches_target_filter_in_state(
                    ctx.state,
                    filter,
                    defender,
                    Some(source.controller),
                    Some(source.id),
                )
            }),
            None => opponent_fits(ctx, source, trigger.valid_target.as_ref()),
        };
    let permanent_hit = amount_fits(reach.dealt)
        && reach.permanents.iter().any(|permanent| {
            trigger
                .valid_target
                .as_ref()
                .is_none_or(|filter| matches_target_filter(ctx.state, *permanent, filter, context))
        });
    player_hit || permanent_hit
}

/// CR 508.1b + CR 509.1h: whether a blocked or unblocked trigger's
/// attack-target filter ("attacks a player and isn't blocked") admits what
/// the attacker attacks: once declared, that target; before, an opponent.
/// With `reads_defender`, for "attack [a player] and aren't blocked", the
/// trigger's player filter must also admit the defending player.
fn attacked_target_fits(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    trigger: &TriggerDefinition,
    attack_target: Option<AttackTarget>,
    reads_defender: bool,
) -> bool {
    let fits = |target: AttackTarget| {
        trigger
            .attack_target_filter
            .as_ref()
            .is_none_or(|filter| attack_target_admits(ctx, filter, target))
            && (!reads_defender
                || trigger.valid_target.as_ref().is_none_or(|filter| {
                    defending_player_for_target(ctx.state, target).is_some_and(|defender| {
                        player_matches_target_filter_in_state(
                            ctx.state,
                            filter,
                            defender,
                            Some(source.controller),
                            Some(source.id),
                        )
                    })
                }))
    };
    match attack_target {
        Some(target) => fits(target),
        None => players::opponents(ctx.state, ctx.ai_player)
            .into_iter()
            .any(|opponent| fits(AttackTarget::Player(opponent))),
    }
}

/// CR 508.1b + CR 508.3a: whether a trigger's attack-target filter admits an
/// attack on `target`, as the engine's attack matcher reads it: a player, a
/// planeswalker, either, a battle (CR 310.5), or the monarch (CR 725.1).
/// A filter naming a planeswalker subtype, or one that only restricts attacks,
/// admits none.
fn attack_target_admits(
    ctx: &PolicyContext<'_>,
    filter: &AttackTargetFilter,
    target: AttackTarget,
) -> bool {
    match (filter, target) {
        (AttackTargetFilter::Player, AttackTarget::Player(_))
        | (AttackTargetFilter::Planeswalker { subtype: None }, AttackTarget::Planeswalker(_))
        | (
            AttackTargetFilter::PlayerOrPlaneswalker,
            AttackTarget::Player(_) | AttackTarget::Planeswalker(_),
        )
        | (AttackTargetFilter::Battle, AttackTarget::Battle(_)) => true,
        (AttackTargetFilter::Monarch, AttackTarget::Player(player)) => {
            ctx.state.monarch == Some(player)
        }
        _ => false,
    }
}

/// CR 508.3a + CR 508.3b + CR 508.3d: whether an attack trigger on `source`
/// fires when the AI declares `attacker` alone against an opponent. "Whenever
/// you attack" reads the attacking player against its player scope (CR 109.5:
/// with none, the source's controller), "whenever [a player] is attacked"
/// reads that opponent, each with the trigger's attack-target filter
/// ([`attack_target_admits`]), and every other shape goes through the
/// engine's per-attack matcher (`attack_trigger_matches_attack`).
fn attack_trigger_fires(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    trigger: &TriggerDefinition,
    attacker: &GameObject,
) -> bool {
    let context = FilterContext::from_source(ctx.state, source.id);
    let attacker_fits = trigger
        .valid_card
        .as_ref()
        .is_none_or(|filter| matches_target_filter(ctx.state, attacker.id, filter, &context));
    let player_fits = |filter: &TargetFilter, player: PlayerId| {
        player_matches_target_filter_in_state(
            ctx.state,
            filter,
            player,
            Some(source.controller),
            Some(source.id),
        )
    };
    let player_scope = trigger
        .valid_source
        .as_ref()
        .filter(|filter| filter.is_player_scope());
    let attacked_scope = trigger
        .valid_target
        .as_ref()
        .filter(|_| trigger.valid_card.is_none() && trigger.valid_source.is_none());
    players::opponents(ctx.state, ctx.ai_player)
        .into_iter()
        .any(|opponent| {
            let target = AttackTarget::Player(opponent);
            let target_fits = || {
                trigger
                    .attack_target_filter
                    .as_ref()
                    .is_none_or(|filter| attack_target_admits(ctx, filter, target))
            };
            if trigger.mode == TriggerMode::YouAttack {
                attacker_fits
                    && target_fits()
                    && trigger
                        .valid_target
                        .as_ref()
                        .map_or(attacker.controller == source.controller, |scope| {
                            player_fits(scope, attacker.controller)
                        })
            } else if let Some(scope) = player_scope {
                attacker_fits && target_fits() && player_fits(scope, attacker.controller)
            } else if let Some(attacked) = attacked_scope {
                target_fits() && player_fits(attacked, opponent)
            } else {
                engine::game::triggers::attack_trigger_matches_attack(
                    ctx.state,
                    source,
                    trigger,
                    attacker.id,
                    target,
                )
            }
        })
}

/// Whether some opponent of the AI fits `scope`, a trigger's player filter
/// read from `source` (CR 109.5); no filter admits any opponent.
fn opponent_fits(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    scope: Option<&TargetFilter>,
) -> bool {
    players::opponents(ctx.state, ctx.ai_player)
        .into_iter()
        .any(|opponent| {
            scope.is_none_or(|filter| {
                player_matches_target_filter_in_state(
                    ctx.state,
                    filter,
                    opponent,
                    Some(source.controller),
                    Some(source.id),
                )
            })
        })
}

/// CR 903.10a: whether the combat damage commander `attacker` can still deal
/// a player brings the player it attacks (before attackers are declared, an
/// opponent) to 21 damage from it.
fn commander_damage_is_lethal(
    ctx: &PolicyContext<'_>,
    attacker: &GameObject,
    reach: &DamageReach,
) -> bool {
    attacker.is_commander
        && reach.to_player > 0
        && players::opponents(ctx.state, ctx.ai_player)
            .into_iter()
            .filter(|opponent| {
                reach
                    .defender()
                    .is_none_or(|defender| defender == *opponent)
            })
            .any(|opponent| {
                let taken = ctx
                    .state
                    .commander_damage
                    .iter()
                    .filter(|entry| entry.player == opponent && entry.commander == attacker.id)
                    .fold(0u32, |sum, entry| sum.saturating_add(entry.damage));
                taken.saturating_add(reach.to_player.unsigned_abs()) >= COMMANDER_DAMAGE_TO_LOSE
            })
}

/// CR 903.10a: combat damage from one commander that makes a player lose.
const COMMANDER_DAMAGE_TO_LOSE: u32 = 21;

/// All the combat damage `attacker` deals this combat: a double striker
/// counts its power twice (CR 702.4b: it deals damage in both combat damage
/// steps).
fn combat_damage_of(attacker: &GameObject) -> i32 {
    let power = attacker.power.unwrap_or(0).max(0);
    if attacker.has_keyword(&Keyword::DoubleStrike) {
        power.saturating_mul(2)
    } else {
        power
    }
}

/// The combat damage `attacker` has left to deal: once the first-strike
/// combat damage step is done, a creature with first strike but not double
/// strike deals none in the regular one (CR 702.7b + CR 510.4).
fn combat_damage_left(attacker: &GameObject, first_strike_done: bool) -> i32 {
    if first_strike_done
        && attacker.has_keyword(&Keyword::FirstStrike)
        && !attacker.has_keyword(&Keyword::DoubleStrike)
    {
        0
    } else {
        combat_damage_of(attacker)
    }
}

/// Whether a stack entry is something a prohibition cast now would shield.
/// An opponent's spell or ability is the live window the prohibition answers
/// (CR 117.7: cast in response). So is the AI's own triggered or activated
/// ability, and its own spell when that spell is high-stakes: impact worth a
/// counter ([`COUNTER_IMPACT_THRESHOLD`], [`assess_spell_impact`]), a card of
/// a combo the seat pursues ([`crate::combo::plan::PursuitView::names`]), or a
/// card that wins the game or makes a player lose it (CR 104.2b + CR 104.3e).
/// An ordinary cheap spell of its own on the stack is not worth a card's
/// protection.
fn stack_entry_worth_shielding(ctx: &PolicyContext<'_>, entry: &StackEntry) -> bool {
    if entry.controller != ctx.ai_player {
        return true;
    }
    if !matches!(entry.kind, StackEntryKind::Spell { .. }) {
        return true;
    }
    if assess_spell_impact(ctx.state, entry) >= COUNTER_IMPACT_THRESHOLD {
        return true;
    }
    let Some(spell) = ctx.state.objects.get(&entry.id) else {
        return false;
    };
    ctx.context
        .pursuit
        .names(ctx.state, ctx.ai_player, &spell.name)
        || decides_the_game(spell)
}

/// Whether `object`'s spell or triggered abilities include an effect that
/// wins the game (CR 104.2b) or makes a chosen player lose it (CR 104.3e).
fn decides_the_game(object: &GameObject) -> bool {
    let triggered = object
        .trigger_definitions
        .iter_unchecked()
        .filter_map(|entry| entry.definition.execute.as_deref());
    object
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .chain(triggered)
        .flat_map(collect_chain_effects)
        .any(|effect| {
            matches!(
                effect,
                Effect::WinTheGame { .. } | Effect::LoseTheGame { target: Some(_) }
            )
        })
}

/// Whether `object` is a reactive-only spell with nothing to answer right now,
/// so casting it is not a proactive play this window. It is when it is an
/// instant (or flash card) every one of whose modes (CR 700.2) is idle
/// ([`mode_is_idle`]): a [`ReactiveMode`] whose answer is absent, where the
/// absent answer is one of:
///
/// * a counter or redirect — targets only a spell or ability on the stack
///   (CR 601.2c + CR 701.6a) — with no opponent's entry on the stack;
/// * a combat trick (a power/toughness bonus or a combat keyword grant) with no
///   attack under way; no damage, toughness loss, or fight on the stack,
///   whoever controls it, against a creature it can pump that its bonus
///   answers, and no harmful spell or ability whose target or filter the
///   trick takes that creature out of, by raising a bounded side or granting
///   the keyword it excludes ([`trick_meets_pending_removal`]); and nothing
///   else the AI may use in this window that reads the power or toughness it
///   raises, such as a spell dealing damage equal to a sacrificed creature's
///   power ([`trick_feeds_noncombat_payoff`]);
/// * colour hate — a target restricted to a colour, or an effect that happens
///   only if its target has a colour ("if it's blue") — with no opponent's
///   permanent or spell of that colour.
///
/// A counter or colour-hate target with no answer idles the mode whatever
/// riders follow it. A mode that answers something else — removal such as a
/// -X/-X, or a condition on mana value — is not reactive, so the spell is a
/// real play.
pub(super) fn reactive_spell_is_idle(
    state: &GameState,
    player: PlayerId,
    object: &GameObject,
) -> bool {
    reactive_spell_is_idle_in(state, player, object, &CombatTrickWindow::AttackUnderWay)
}

/// When a combat trick has its answer ([`ReactiveMode::CombatTrick`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CombatTrickWindow {
    /// An attack under way, from declare attackers until regular combat
    /// damage is dealt.
    AttackUnderWay,
    /// An attack still to come this turn: the trick is cast in the main phase
    /// before combat with mana that empties when that phase ends (CR 106.4),
    /// so it cannot wait for the attack, and `attackers` are the creatures
    /// that can attack to take it. Ritual-funded casts only; the timing
    /// policy's own judgement keeps [`CombatTrickWindow::AttackUnderWay`].
    AttackToCome { attackers: Vec<ObjectId> },
}

/// [`reactive_spell_is_idle`] with combat tricks answered in `window`.
pub(super) fn reactive_spell_is_idle_in(
    state: &GameState,
    player: PlayerId,
    object: &GameObject,
    window: &CombatTrickWindow,
) -> bool {
    reactive_face_is_idle(
        state,
        player,
        object.id,
        &object.card_types,
        has_flash(object),
        &object.abilities,
        window,
    )
}

/// [`reactive_spell_is_idle_in`] for one face's characteristics, such as an
/// Adventure or the back face of a split card, which is cast with its own
/// characteristics (CR 709.3b + CR 715.3b). `source` is the card.
pub(super) fn reactive_face_is_idle(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    card_types: &CardType,
    flash: bool,
    abilities: &[AbilityDefinition],
    window: &CombatTrickWindow,
) -> bool {
    let instant_speed = card_types.core_types.contains(&CoreType::Instant) || flash;
    let mut modes = abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .peekable();
    instant_speed
        && modes.peek().is_some()
        && modes.all(|mode| mode_is_idle(state, player, source, mode, window))
}

/// What a reactive spell mode answers ([`reactive_spell_is_idle`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReactiveMode<'a> {
    /// A spell or ability on the stack, as the target of a counter or redirect.
    StackObject,
    /// An attack for the creature `trick` pumps, or removal pending against
    /// that creature ([`trick_meets_pending_removal`]).
    CombatTrick { trick: &'a Effect },
    /// An opposing permanent or spell of one of these colours, as the only
    /// legal target ("target blue permanent").
    ColourTarget(Vec<ManaColor>),
    /// An opposing permanent or spell of one of these colours, as the
    /// condition for the effect to happen ("if it's blue").
    ColourCondition(Vec<ManaColor>),
}

impl ReactiveMode<'_> {
    /// Whether the mode needs this answer as a target to be cast at all
    /// (CR 601.2c): without it, riders on the same mode never happen either.
    fn is_required_target(&self) -> bool {
        match self {
            Self::StackObject | Self::ColourTarget(_) => true,
            Self::CombatTrick { .. } | Self::ColourCondition(_) => false,
        }
    }

    fn has_answer(
        &self,
        state: &GameState,
        player: PlayerId,
        source: ObjectId,
        window: &CombatTrickWindow,
    ) -> bool {
        match (self, window) {
            (Self::StackObject, _) => state.stack.iter().any(|entry| entry.controller != player),
            (Self::CombatTrick { trick }, window) => {
                let target = extract_target_filter(trick);
                let meets_combat = match window {
                    // CR 601.2c: a targeted trick cast before combat needs a
                    // creature that will attack among its legal targets now;
                    // "target attacking creature" has none. An untargeted
                    // trick reaches them all.
                    CombatTrickWindow::AttackToCome { attackers } => attackers
                        .iter()
                        .any(|id| trick_can_target(state, player, source, target, *id)),
                    // CR 508 / CR 509 / CR 510.4: an attack is under way from
                    // declare attackers until regular combat damage is dealt.
                    CombatTrickWindow::AttackUnderWay => {
                        state.combat.as_ref().is_some_and(|combat| {
                            !combat.attackers.is_empty()
                                && (matches!(
                                    state.phase,
                                    Phase::DeclareAttackers | Phase::DeclareBlockers
                                ) || (state.phase == Phase::CombatDamage
                                    && !combat.regular_damage_done))
                        })
                    }
                };
                meets_combat
                    || trick_meets_pending_removal(state, player, source, trick, target)
                    || trick_feeds_noncombat_payoff(state, player, source, trick, target)
            }
            (Self::ColourTarget(colours) | Self::ColourCondition(colours), _) => {
                let opposing_spells = state
                    .stack
                    .iter()
                    .filter(|entry| {
                        entry.controller != player
                            && matches!(entry.kind, StackEntryKind::Spell { .. })
                    })
                    .map(|entry| entry.id);
                state
                    .battlefield
                    .iter()
                    .copied()
                    .chain(opposing_spells)
                    .filter_map(|id| state.objects.get(&id))
                    .filter(|object| object.controller != player)
                    .any(|object| object.color.iter().any(|colour| colours.contains(colour)))
            }
        }
    }
}

/// Whether a spell mode has nothing to do now ([`reactive_spell_is_idle`]).
///
/// When any effect of its chain needs a target that is absent — a spell to
/// counter, a permanent of a colour — the mode cannot be cast (CR 601.2c), so
/// it is idle whatever riders follow (a counter that also draws or gains
/// life). Otherwise it is idle only when every effect of its chain is
/// reactive and none has its answer: a pump that then deals damage, or a
/// trick that also draws a card, acts on its own. A colour condition on the
/// mode ("if it's blue") makes its first effect conditional colour hate.
fn mode_is_idle(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    ability: &AbilityDefinition,
    window: &CombatTrickWindow,
) -> bool {
    let condition_colours = match &ability.condition {
        Some(AbilityCondition::TargetMatchesFilter { filter, .. }) => filter_colours(filter),
        _ => Vec::new(),
    };
    let mut answers = Vec::new();
    let mut every_effect_reactive = true;
    for (index, effect) in collect_chain_effects(ability).into_iter().enumerate() {
        let reactive = reactive_effect(effect);
        if reactive.as_ref().is_some_and(|answer| {
            answer.is_required_target() && !answer.has_answer(state, player, source, window)
        }) {
            return true;
        }
        if index == 0 && !condition_colours.is_empty() {
            answers.push(ReactiveMode::ColourCondition(condition_colours.clone()));
        } else if let Some(answer) = reactive {
            answers.push(answer);
        } else {
            every_effect_reactive = false;
        }
    }
    every_effect_reactive
        && !answers.is_empty()
        && answers
            .iter()
            .all(|answer| !answer.has_answer(state, player, source, window))
}

/// Whether a trick cast by `player` from `source` can pump `creature`: its
/// target filter matches it (CR 601.2c), or it has no target.
fn trick_can_target(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    target: Option<&TargetFilter>,
    creature: ObjectId,
) -> bool {
    target.is_none_or(|filter| {
        let context = FilterContext::from_source_with_controller(source, player);
        matches_target_filter(state, creature, filter, &context)
    })
}

/// Which side of a creature's power and toughness a pump raises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PtSide {
    Power,
    Toughness,
}

/// What an opponent's spell or ability on the stack does to a creature that a
/// pump can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingRemoval {
    /// Damage to it (CR 120.3e), lethal once it reaches its toughness (CR
    /// 704.5g).
    Damage,
    /// A toughness reduction, lethal at 0 (CR 704.5f).
    ToughnessLoss,
    /// A fight (CR 701.14a): each creature deals damage equal to its power
    /// to the other, at the same time.
    Fight,
    /// Damage a named object deals (CR 120.2b), such as a creature dealing
    /// damage equal to its power: the creature may deal it or be dealt it.
    DealtBy,
}

impl PendingRemoval {
    /// More toughness survives each of these. More power answers a fight
    /// only: both creatures deal their damage, and damage destroys neither
    /// until state-based actions are checked (CR 701.14a + CR 120.5), so more
    /// power does not save the AI's creature, but lets it kill or trade with
    /// the other.
    fn answered_by(self, side: PtSide) -> bool {
        match (self, side) {
            (_, PtSide::Toughness) | (Self::Fight | Self::DealtBy, PtSide::Power) => true,
            (Self::Damage | Self::ToughnessLoss, PtSide::Power) => false,
        }
    }
}

/// Which creatures a stack node's [`PendingRemoval`] reaches.
enum Threatened<'a> {
    /// Its object targets, and the object named besides them, if any.
    Targets(Option<ObjectId>),
    /// Every creature matching a filter.
    Matching(&'a TargetFilter),
}

/// Whether a combat trick has removal to answer outside combat: a spell or
/// ability on the stack, whoever controls it, would damage, shrink, or fight
/// a creature `player` controls that the trick can target, or have it deal
/// damage, and the trick raises the side that answers it
/// ([`PendingRemoval::answered_by`]). It also answers one whose filter the
/// trick takes that creature out of ([`trick_evades_filter`]): an opponent's
/// spell or ability that harms its target ([`targeted_harm`]) and then finds
/// it illegal, doing nothing to it (CR 608.2b), or a mass harmful effect of
/// anyone's, which affects only what matches its filter as it resolves
/// (CR 115.10 + CR 608.2h).
///
/// A conservative liveness check, not a survival solve: it compares no
/// damage or toughness amounts and ignores deathtouch (CR 704.5h), so a pump
/// too small to save the creature still counts, the stand-down direction.
/// A stack of more than [`MAX_STACK_SCAN`] objects or a battlefield of more
/// than [`MAX_BATTLEFIELD_SCAN`] permanents is not walked, and the trick is
/// taken to answer something on it.
fn trick_meets_pending_removal(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    trick: &Effect,
    target: Option<&TargetFilter>,
) -> bool {
    if state.stack.is_empty() {
        return false;
    }
    if state.stack.len() > MAX_STACK_SCAN || state.battlefield.len() > MAX_BATTLEFIELD_SCAN {
        return true;
    }
    let sides: Vec<PtSide> = [PtSide::Power, PtSide::Toughness]
        .into_iter()
        .filter(|side| trick_raises(trick, *side))
        .collect();
    if sides.is_empty() && !trick_grants_keywords(trick) {
        return false;
    }
    let threatened = |id: ObjectId| {
        state.objects.get(&id).is_some_and(|object| {
            object.zone == Zone::Battlefield
                && object.controller == player
                && object.card_types.core_types.contains(&CoreType::Creature)
        }) && trick_can_target(state, player, source, target, id)
    };
    let threatened_matching = |node: &ResolvedAbility, filter: &TargetFilter| {
        let context = FilterContext::from_ability(node);
        state
            .battlefield
            .iter()
            .any(|&id| threatened(id) && matches_target_filter(state, id, filter, &context))
    };
    let evades = |node: &ResolvedAbility, creature: ObjectId, filter: &TargetFilter| {
        let context = FilterContext::from_ability(node);
        let reading = FilterReading {
            state,
            creature,
            context: &context,
        };
        trick_evades_filter(&reading, trick, filter, false)
    };
    state
        .stack
        .iter()
        .filter_map(|entry| entry.ability().map(|ability| (entry.controller, ability)))
        .flat_map(|(controller, ability)| {
            collect_resolved_abilities(ability)
                .into_iter()
                .map(move |node| (controller, node))
        })
        .any(|(controller, node)| {
            let answered = pending_removal(state, node).is_some_and(|(removal, reach)| {
                sides.iter().any(|side| removal.answered_by(*side))
                    && match reach {
                        Threatened::Targets(named) => {
                            named.is_some_and(threatened)
                                || node.targets.iter().any(|target_ref| {
                                    matches!(target_ref, TargetRef::Object(id) if threatened(*id))
                                })
                        }
                        Threatened::Matching(filter) => threatened_matching(node, filter),
                    }
            });
            let escapes_its_target = controller != player
                && targeted_harm(&node.effect)
                && node.targets.iter().any(|target_ref| {
                    matches!(target_ref, TargetRef::Object(id) if threatened(*id)
                        && target_filters(node).any(|filter| evades(node, *id, filter)))
                });
            let escapes_its_sweep = mass_harm_filter(&node.effect).is_some_and(|filter| {
                let context = FilterContext::from_ability(node);
                state.battlefield.iter().any(|&id| {
                    threatened(id)
                        && matches_target_filter(state, id, filter, &context)
                        && evades(node, id, filter)
                })
            });
            answered || escapes_its_target || escapes_its_sweep
        })
}

/// The filters a stack node's object targets must match as it resolves
/// (CR 608.2b), and a condition its target must meet ("if it has mana value
/// 2 or less"), which gates the node's own effect (CR 608.2c).
fn target_filters(node: &ResolvedAbility) -> impl Iterator<Item = &TargetFilter> {
    let condition = match &node.condition {
        Some(AbilityCondition::TargetMatchesFilter { filter, .. }) => Some(filter),
        _ => None,
    };
    extract_target_filter(&node.effect)
        .into_iter()
        .chain(condition)
}

/// Whether an effect harms the object it targets, so a target that leaves
/// its filter is spared (CR 608.2b): destruction, a move off the
/// battlefield or into its owner's library, a change or exchange of
/// control, damage, a fight, a power or toughness loss, -1/-1 counters,
/// setting its base power and toughness (CR 613.4b), tapping, phasing
/// out, goading, or removing its counters. A rider such as "can't block"
/// isn't harm.
fn targeted_harm(effect: &Effect) -> bool {
    match effect {
        Effect::Destroy { .. }
        | Effect::Bounce { .. }
        | Effect::GainControl { .. }
        | Effect::ExchangeControl { .. }
        | Effect::PutAtLibraryPosition { .. }
        | Effect::DealDamage { .. }
        | Effect::Fight { .. }
        | Effect::PhaseOut { .. }
        | Effect::Goad { .. }
        | Effect::RemoveCounter { .. } => true,
        Effect::ChangeZone { destination, .. } => *destination != Zone::Battlefield,
        Effect::Pump {
            power, toughness, ..
        } => !pt_value_is_non_negative(power) || !pt_value_is_non_negative(toughness),
        Effect::SetTapState {
            state: TapStateChange::Tap,
            ..
        } => true,
        Effect::PutCounter { counter_type, .. } => *counter_type == CounterType::Minus1Minus1,
        Effect::Animate {
            power, toughness, ..
        } => power.is_some() || toughness.is_some(),
        Effect::GenericEffect {
            static_abilities, ..
        } => static_abilities.iter().any(|definition| {
            definition.modifications.iter().any(|modification| {
                matches!(
                    modification,
                    ContinuousModification::SetPower { .. }
                        | ContinuousModification::SetToughness { .. }
                        | ContinuousModification::SetPowerDynamic { .. }
                        | ContinuousModification::SetToughnessDynamic { .. }
                )
            })
        }),
        _ => false,
    }
}

/// The filter of an untargeted effect that harms every permanent matching it
/// as it resolves (CR 115.10 + CR 608.2h): destruction, damage, a toughness
/// or power loss, a move off the battlefield, a change of control (CR
/// 611.2c), tapping, goading.
fn mass_harm_filter(effect: &Effect) -> Option<&TargetFilter> {
    match effect {
        Effect::DestroyAll { target, .. }
        | Effect::DamageAll { target, .. }
        | Effect::BounceAll { target, .. }
        | Effect::GainControlAll { target }
        | Effect::GoadAll { target } => Some(target),
        Effect::ChangeZoneAll {
            destination,
            target,
            ..
        } if *destination != Zone::Battlefield => Some(target),
        Effect::PumpAll {
            power,
            toughness,
            target,
        } if !pt_value_is_non_negative(power) || !pt_value_is_non_negative(toughness) => {
            Some(target)
        }
        Effect::SetTapState {
            target,
            scope: EffectScope::All,
            state: TapStateChange::Tap,
        } => Some(target),
        _ => None,
    }
}

/// A threatened creature, against which a stack node's filters are read.
struct FilterReading<'a> {
    state: &'a GameState,
    creature: ObjectId,
    context: &'a FilterContext<'a>,
}

impl FilterReading<'_> {
    fn holds(&self, filter: &TargetFilter) -> bool {
        matches_target_filter(self.state, self.creature, filter, self.context)
    }

    fn holds_property(&self, property: &FilterProp) -> bool {
        self.holds(&TargetFilter::Typed(TypedFilter {
            properties: vec![property.clone()],
            ..TypedFilter::default()
        }))
    }
}

/// CR 608.2b + CR 608.2h: whether a trick may take the threatened creature
/// out of `filter`, or, `negated` once for each `Not` above, into it. More
/// power or toughness leaves an upper bound on the current value, and a
/// keyword it grants leaves a filter for creatures without it; base power
/// and toughness don't change (CR 208.4b + CR 613.4b + CR 613.4c). Leaving a
/// conjunction takes leaving one part; leaving a disjunction takes leaving
/// every part the creature matches now, so a 2/2 under "power or toughness
/// 2 or less" needs both raised, and a 2/4 only its power. Under `negated`
/// the two swap (CR 608.2b's legality is the whole filter's).
fn trick_evades_filter(
    reading: &FilterReading<'_>,
    trick: &Effect,
    filter: &TargetFilter,
    negated: bool,
) -> bool {
    let every_part_now = |parts: &[TargetFilter]| {
        let now: Vec<&TargetFilter> = parts
            .iter()
            .filter(|part| reading.holds(part) != negated)
            .collect();
        !now.is_empty()
            && now
                .iter()
                .all(|part| trick_evades_filter(reading, trick, part, negated))
    };
    match filter {
        TargetFilter::Typed(typed) if negated => {
            let types_only = TargetFilter::Typed(TypedFilter {
                properties: Vec::new(),
                ..typed.clone()
            });
            let unmet: Vec<&FilterProp> = typed
                .properties
                .iter()
                .filter(|property| !reading.holds_property(property))
                .collect();
            reading.holds(&types_only)
                && !unmet.is_empty()
                && unmet
                    .iter()
                    .all(|property| trick_evades_property(reading, trick, property, true))
        }
        TargetFilter::Typed(typed) => typed
            .properties
            .iter()
            .any(|property| trick_evades_property(reading, trick, property, false)),
        TargetFilter::Not { filter } => trick_evades_filter(reading, trick, filter, !negated),
        TargetFilter::And { filters } if !negated => filters
            .iter()
            .any(|filter| trick_evades_filter(reading, trick, filter, false)),
        TargetFilter::Or { filters } if negated => filters
            .iter()
            .any(|filter| trick_evades_filter(reading, trick, filter, true)),
        TargetFilter::And { filters } | TargetFilter::Or { filters } => every_part_now(filters),
        _ => false,
    }
}

/// See [`trick_evades_filter`].
fn trick_evades_property(
    reading: &FilterReading<'_>,
    trick: &Effect,
    property: &FilterProp,
    negated: bool,
) -> bool {
    match property {
        FilterProp::Not { prop } => trick_evades_property(reading, trick, prop, !negated),
        FilterProp::AnyOf { props } if negated => props
            .iter()
            .any(|property| trick_evades_property(reading, trick, property, true)),
        FilterProp::AnyOf { props } => {
            let now: Vec<&FilterProp> = props
                .iter()
                .filter(|property| reading.holds_property(property))
                .collect();
            !now.is_empty()
                && now
                    .iter()
                    .all(|property| trick_evades_property(reading, trick, property, false))
        }
        FilterProp::PtComparison {
            stat,
            scope: PtValueScope::Current,
            comparator,
            ..
        } => {
            let bounded_above = if negated {
                matches!(comparator, Comparator::GE | Comparator::GT | Comparator::NE)
            } else {
                matches!(comparator, Comparator::LE | Comparator::LT | Comparator::EQ)
            };
            let raised = match stat {
                PtStat::Power => trick_raises(trick, PtSide::Power),
                PtStat::Toughness => trick_raises(trick, PtSide::Toughness),
                PtStat::TotalPowerToughness => {
                    trick_raises(trick, PtSide::Power) || trick_raises(trick, PtSide::Toughness)
                }
            };
            bounded_above && raised
        }
        FilterProp::ToughnessGTPower => trick_raises(
            trick,
            if negated {
                PtSide::Toughness
            } else {
                PtSide::Power
            },
        ),
        FilterProp::PowerExceedsBase | FilterProp::PowerGTSource => {
            negated && trick_raises(trick, PtSide::Power)
        }
        FilterProp::WithoutKeyword { value } => {
            !negated && trick_grants_keyword(trick, |keyword| keyword == value)
        }
        FilterProp::WithKeyword { value } => {
            negated && trick_grants_keyword(trick, |keyword| keyword == value)
        }
        FilterProp::WithoutKeywordKind { value } => {
            !negated && trick_grants_keyword_kind(trick, *value)
        }
        FilterProp::HasKeywordKind { value } => negated && trick_grants_keyword_kind(trick, *value),
        _ => false,
    }
}

/// Whether more power or toughness on a creature `player` controls, as
/// `trick` gives it, feeds something else the AI may use outside combat in
/// this window (CR 208.1): a spell it may cast, other than the trick, or an
/// ability or keyword of a permanent it controls, read first, that reads
/// the side the trick raises ([`ability_reads_sides`]). Sorcery-speed spells and
/// abilities count only in a main phase of the AI's own turn (CR 307.1 +
/// CR 602.5d). It needs a creature the trick can pump; a battlefield of more
/// than [`MAX_BATTLEFIELD_SCAN`] permanents or more than
/// [`MAX_SINK_SCAN_OBJECTS`] castable cards is not walked, and the trick is
/// taken to feed one. A liveness check: what it feeds may not be worth the
/// trick, or may want a different creature.
fn trick_feeds_noncombat_payoff(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    trick: &Effect,
    target: Option<&TargetFilter>,
) -> bool {
    let sides: Vec<PtSide> = [PtSide::Power, PtSide::Toughness]
        .into_iter()
        .filter(|side| trick_raises(trick, *side))
        .collect();
    if sides.is_empty() {
        return false;
    }
    if state.battlefield.len() > MAX_BATTLEFIELD_SCAN {
        return true;
    }
    let pumpable = state.battlefield.iter().any(|&id| {
        state.objects.get(&id).is_some_and(|object| {
            object.controller == player
                && object.card_types.core_types.contains(&CoreType::Creature)
        }) && trick_can_target(state, player, source, target, id)
    });
    if !pumpable {
        return false;
    }
    let main_phase = turn_control::turn_decision_maker(state) == player
        && matches!(state.phase, Phase::PreCombatMain | Phase::PostCombatMain);
    // The AI's permanents are read first: the castable list is only made
    // when none of them pays the trick off.
    let permanent_reads = state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|permanent| permanent.controller == player)
        .any(|permanent| permanent_reads_sides(state, player, permanent, main_phase, &sides));
    if permanent_reads {
        return true;
    }
    let castable = spell_objects_available_to_cast(state, player);
    if castable.len() > MAX_SINK_SCAN_OBJECTS {
        return true;
    }
    castable
        .iter()
        .filter(|&&id| id != source)
        .filter_map(|id| state.objects.get(id))
        .any(|spell| {
            (main_phase || !spell_confined_to_sorcery_timing(state, player, spell.id))
                && spell
                    .abilities
                    .iter()
                    .filter(|ability| ability.kind == AbilityKind::Spell)
                    .any(|ability| ability_reads_sides(ability, &sides))
        })
}

/// Whether a permanent the AI controls reads `sides` of a creature: crew,
/// or saddle in the AI's main phase, which tap creatures with enough total
/// power (CR 702.122a + CR 702.171a); an activated ability it may
/// activate in this window, a mana ability (CR 605.1a) included; or a
/// trigger or static ability.
fn permanent_reads_sides(
    state: &GameState,
    player: PlayerId,
    permanent: &GameObject,
    main_phase: bool,
    sides: &[PtSide],
) -> bool {
    let taps_for_power = sides.contains(&PtSide::Power)
        && permanent.keywords.iter().any(|keyword| match keyword {
            Keyword::Crew { .. } => true,
            Keyword::Saddle(_) => main_phase,
            _ => false,
        });
    let activation_reads = permanent
        .abilities
        .iter()
        .enumerate()
        .any(|(index, ability)| {
            ability.kind == AbilityKind::Activated
                && (main_phase
                    || !ability
                        .activation_restrictions
                        .iter()
                        .any(|restriction| matches!(restriction, ActivationRestriction::AsSorcery))
                    || !ability_confined_to_sorcery_timing(state, player, permanent.id, index))
                && ability_reads_sides(ability, sides)
        });
    taps_for_power
        || activation_reads
        || active_trigger_definitions(state, permanent)
            .any(|active| trigger_reads_sides(active.definition, sides))
        || permanent
            .static_definitions
            .iter_all()
            .any(|definition| static_reads_sides(definition, sides))
}

/// Whether an ability, through any effect, cost or condition it carries,
/// reads `sides` of a creature: a quantity of its current power or
/// toughness ([`quantity_reads_sides`], not its base power, CR 208.4b), a
/// fight (CR 701.14a), creatures dealing damage equal to their power (CR
/// 120.2b), or a lower bound on its current power or toughness
/// ([`filter_rewards_sides`], [`effect_reads_sides`]).
fn ability_reads_sides(ability: &AbilityDefinition, sides: &[PtSide]) -> bool {
    let effect_reads = ability_visit::visit_ability_def(ability, &mut |effect| {
        if effect_reads_sides(effect, sides) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_break();
    effect_reads
        || ability_visit::nodes::visit_ability_def(ability, &mut |node| {
            if definition_node_reads_sides(node, sides) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
}

fn trigger_reads_sides(trigger: &TriggerDefinition, sides: &[PtSide]) -> bool {
    let effect_reads = ability_visit::visit_trigger(trigger, &mut |effect| {
        if effect_reads_sides(effect, sides) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_break();
    effect_reads
        || ability_visit::nodes::visit_trigger(trigger, &mut |node| {
            if definition_node_reads_sides(node, sides) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
}

fn static_reads_sides(definition: &StaticDefinition, sides: &[PtSide]) -> bool {
    let effect_reads = ability_visit::visit_static(definition, &mut |effect| {
        if effect_reads_sides(effect, sides) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_break();
    effect_reads
        || ability_visit::nodes::visit_static(definition, &mut |node| {
            if definition_node_reads_sides(node, sides) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
}

/// The costs, conditions and filters of one definition node that read
/// `sides` ([`ability_reads_sides`]); its effects are walked apart.
fn definition_node_reads_sides(node: DefinitionNode<'_>, sides: &[PtSide]) -> bool {
    match node {
        DefinitionNode::Ability(ability) => {
            ability
                .cost
                .as_ref()
                .is_some_and(|cost| cost_reads_sides(cost, sides))
                || ability
                    .condition
                    .as_ref()
                    .is_some_and(|condition| ability_condition_reads_sides(condition, sides))
                || ability
                    .activation_restrictions
                    .iter()
                    .any(|restriction| match restriction {
                        ActivationRestriction::RequiresCondition {
                            condition: Some(condition),
                        } => parsed_condition_reads_sides(condition, sides),
                        _ => false,
                    })
        }
        DefinitionNode::Trigger(trigger) => trigger.condition.as_ref().is_some_and(|condition| {
            condition.any_leaf(|leaf| trigger_condition_leaf_reads_sides(leaf, sides))
        }),
        DefinitionNode::Static(definition) => {
            definition
                .affected
                .as_ref()
                .is_some_and(|filter| filter_rewards_sides(filter, false, sides))
                || definition
                    .condition
                    .as_ref()
                    .is_some_and(|condition| static_condition_reads_sides(condition, sides))
        }
        DefinitionNode::Replacement(_) => false,
    }
}

/// CR 602.1b: an activation restriction that reads `sides`: a quantity of
/// power or toughness, the source's power at least a number, or the source
/// matching a filter with a lower bound on one.
fn parsed_condition_reads_sides(condition: &ParsedCondition, sides: &[PtSide]) -> bool {
    match condition {
        ParsedCondition::QuantityComparison { lhs, rhs, .. } => {
            quantity_reads_sides(lhs, sides) || quantity_reads_sides(rhs, sides)
        }
        ParsedCondition::SourcePowerAtLeast { .. } => sides.contains(&PtSide::Power),
        ParsedCondition::SourceMatchesFilter { filter } => {
            filter_rewards_sides(filter, false, sides)
        }
        _ => false,
    }
}

/// CR 702.122a + CR 702.171a: a cost that taps creatures with enough total
/// power, or one that taps creatures with a lower bound of power or
/// toughness.
fn cost_reads_sides(cost: &AbilityCost, sides: &[PtSide]) -> bool {
    let mut reads = false;
    cost.for_each_cost_node(&mut |node| {
        reads |= match node {
            AbilityCost::TapCreatures {
                requirement:
                    TapCreaturesRequirement::Aggregate {
                        stat: TapCreaturesAggregateStat::TotalPower,
                        ..
                    },
                ..
            } => sides.contains(&PtSide::Power),
            AbilityCost::TapCreatures { filter, .. } => filter_rewards_sides(filter, false, sides),
            _ => false,
        };
    });
    reads
}

fn ability_condition_reads_sides(condition: &AbilityCondition, sides: &[PtSide]) -> bool {
    condition.any_quantity_expr(&|quantity| quantity_reads_sides(quantity, sides))
        || condition.any_filter_grammar(&|node| match node {
            FilterGrammarNode::Filter(filter) => filter_rewards_sides(filter, false, sides),
            FilterGrammarNode::Prop(_) | FilterGrammarNode::Player(_) => false,
        })
}

fn static_condition_reads_sides(condition: &StaticCondition, sides: &[PtSide]) -> bool {
    match condition {
        StaticCondition::IsPresent {
            filter: Some(filter),
        }
        | StaticCondition::SourceMatchesFilter { filter } => {
            filter_rewards_sides(filter, false, sides)
        }
        StaticCondition::QuantityComparison { lhs, rhs, .. } => {
            quantity_reads_sides(lhs, sides) || quantity_reads_sides(rhs, sides)
        }
        StaticCondition::QuantityQuality { quantity, .. } => quantity_reads_sides(quantity, sides),
        StaticCondition::And { conditions } | StaticCondition::Or { conditions } => conditions
            .iter()
            .any(|condition| static_condition_reads_sides(condition, sides)),
        StaticCondition::Not { condition } => static_condition_reads_sides(condition, sides),
        _ => false,
    }
}

fn trigger_condition_leaf_reads_sides(leaf: &TriggerCondition, sides: &[PtSide]) -> bool {
    match leaf {
        TriggerCondition::ControlsType { filter }
        | TriggerCondition::ControlCount { filter, .. }
        | TriggerCondition::SourceMatchesFilter { filter } => {
            filter_rewards_sides(filter, false, sides)
        }
        TriggerCondition::QuantityComparison { lhs, rhs, .. } => {
            quantity_reads_sides(lhs, sides) || quantity_reads_sides(rhs, sides)
        }
        TriggerCondition::QuantityQuality { quantity, .. } => quantity_reads_sides(quantity, sides),
        _ => false,
    }
}

/// Whether one effect reads `sides`: a fight (CR 701.14a), creatures each
/// dealing damage equal to their power (CR 120.2b), a quantity it resolves
/// with ([`effect_quantities`]), such as damage a creature deals equal to
/// its power, or a lower bound in the filter of a target it doesn't harm
/// ([`targeted_harm`]) that the AI's creature may be
/// ([`filter_admits_own_creature`]).
fn effect_reads_sides(effect: &Effect, sides: &[PtSide]) -> bool {
    let deals_power = match effect {
        Effect::Fight { .. } => true,
        Effect::EachDealsDamageEqualToPower { .. } => sides.contains(&PtSide::Power),
        _ => false,
    };
    deals_power
        || effect_quantities(effect)
            .into_iter()
            .any(|quantity| quantity_reads_sides(quantity, sides))
        || (!targeted_harm(effect)
            && extract_target_filter(effect).is_some_and(|filter| {
                filter_admits_own_creature(filter) && filter_rewards_sides(filter, false, sides)
            }))
}

/// Whether `filter` may admit a creature the AI controls: not one limited
/// to an opponent's: a target is chosen from what its description admits
/// (CR 601.2c).
fn filter_admits_own_creature(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::Typed(typed) => !matches!(
            typed.controller,
            Some(ControllerRef::Opponent | ControllerRef::TargetOpponent)
        ),
        TargetFilter::And { filters } => filters.iter().all(filter_admits_own_creature),
        TargetFilter::Or { filters } => filters.iter().any(filter_admits_own_creature),
        _ => true,
    }
}

/// The quantities an effect resolves with (CR 608.2h), for the effects
/// whose amount commonly follows a creature's power or toughness: damage,
/// life, cards drawn, milled, discarded, scried, surveiled or looked at,
/// counters, tokens, a power and toughness change, and mana.
fn effect_quantities(effect: &Effect) -> Vec<&QuantityExpr> {
    match effect {
        Effect::DealDamage { amount, .. }
        | Effect::DamageAll { amount, .. }
        | Effect::DamageEachPlayer { amount, .. }
        | Effect::EachSourceDealsDamage { amount, .. }
        | Effect::GainLife { amount, .. }
        | Effect::LoseLife { amount, .. } => vec![amount],
        Effect::Draw { count, .. }
        | Effect::Mill { count, .. }
        | Effect::Discard { count, .. }
        | Effect::Scry { count, .. }
        | Effect::Surveil { count, .. }
        | Effect::PutCounter { count, .. }
        | Effect::PutCounterAll { count, .. }
        | Effect::RemoveCounter { count, .. } => vec![count],
        Effect::Dig {
            count,
            keep_count_expr,
            ..
        } => std::iter::once(count).chain(keep_count_expr).collect(),
        Effect::Token {
            count,
            power,
            toughness,
            ..
        } => std::iter::once(count)
            .chain(pt_quantity(power))
            .chain(pt_quantity(toughness))
            .collect(),
        Effect::Pump {
            power, toughness, ..
        }
        | Effect::PumpAll {
            power, toughness, ..
        } => pt_quantity(power)
            .into_iter()
            .chain(pt_quantity(toughness))
            .collect(),
        Effect::Mana {
            produced:
                ManaProduction::Colorless { count, .. }
                | ManaProduction::AnyOneColor { count, .. }
                | ManaProduction::AnyCombination { count, .. }
                | ManaProduction::ChosenColor { count, .. },
            ..
        } => vec![count],
        _ => Vec::new(),
    }
}

fn pt_quantity(value: &PtValue) -> Option<&QuantityExpr> {
    match value {
        PtValue::Quantity(quantity) => Some(quantity),
        PtValue::Fixed(_) | PtValue::Variable(_) => None,
    }
}

/// Whether a quantity reads a creature's current power or toughness on one
/// of `sides`, directly, as an aggregate over creatures, or as a count of
/// objects with a lower bound on it ("for each creature you control with
/// power 4 or greater"); its base power doesn't change (CR 208.4b + CR
/// 613.4b + CR 613.4c).
fn quantity_reads_sides(quantity: &QuantityExpr, sides: &[PtSide]) -> bool {
    let power = sides.contains(&PtSide::Power);
    let toughness = sides.contains(&PtSide::Toughness);
    let counts_by_sides = quantity_expr_grammar_any(quantity, &|node| match node {
        FilterGrammarNode::Filter(filter) => filter_rewards_sides(filter, false, sides),
        FilterGrammarNode::Prop(_) | FilterGrammarNode::Player(_) => false,
    });
    counts_by_sides
        || quantity.any_ref(&mut |reference| match reference {
            QuantityRef::Power { .. } => power,
            QuantityRef::Toughness { .. } => toughness,
            QuantityRef::PropertyAggregate(aggregate) => match aggregate.property() {
                ObjectProperty::Power => power,
                ObjectProperty::Toughness => toughness,
                ObjectProperty::ManaValue | ObjectProperty::ManaSymbolCount(_) => false,
            },
            _ => false,
        })
}

/// Whether `filter`, read with `negated` once for each `Not` above, has a
/// lower bound on a creature's current power or toughness on one of
/// `sides`, which more of it may come to meet: "power 4 or greater",
/// "power greater than its base power", "toughness greater than its power".
fn filter_rewards_sides(filter: &TargetFilter, negated: bool, sides: &[PtSide]) -> bool {
    match filter {
        TargetFilter::Typed(typed) => typed
            .properties
            .iter()
            .any(|property| property_rewards_sides(property, negated, sides)),
        TargetFilter::Not { filter } => filter_rewards_sides(filter, !negated, sides),
        TargetFilter::And { filters } | TargetFilter::Or { filters } => filters
            .iter()
            .any(|filter| filter_rewards_sides(filter, negated, sides)),
        _ => false,
    }
}

fn property_rewards_sides(property: &FilterProp, negated: bool, sides: &[PtSide]) -> bool {
    let power = sides.contains(&PtSide::Power);
    let toughness = sides.contains(&PtSide::Toughness);
    match property {
        FilterProp::Not { prop } => property_rewards_sides(prop, !negated, sides),
        FilterProp::AnyOf { props } => props
            .iter()
            .any(|property| property_rewards_sides(property, negated, sides)),
        FilterProp::PtComparison {
            stat,
            scope: PtValueScope::Current,
            comparator,
            ..
        } => {
            let bounded_below = if negated {
                matches!(comparator, Comparator::LE | Comparator::LT | Comparator::NE)
            } else {
                matches!(comparator, Comparator::GE | Comparator::GT | Comparator::EQ)
            };
            bounded_below
                && match stat {
                    PtStat::Power => power,
                    PtStat::Toughness => toughness,
                    PtStat::TotalPowerToughness => power || toughness,
                }
        }
        FilterProp::PowerExceedsBase | FilterProp::PowerGTSource => !negated && power,
        FilterProp::ToughnessGTPower => {
            if negated {
                power
            } else {
                toughness
            }
        }
        _ => false,
    }
}

/// The keyword grants of a combat-trick payload: their keywords and, for a
/// keyword whose number is computed later, its kind.
fn granted_keywords(trick: &Effect) -> impl Iterator<Item = &ContinuousModification> {
    let static_abilities: &[StaticDefinition] = match trick {
        Effect::GenericEffect {
            static_abilities, ..
        } => static_abilities,
        _ => &[],
    };
    static_abilities
        .iter()
        .flat_map(|definition| &definition.modifications)
        .filter(|modification| {
            matches!(
                modification,
                ContinuousModification::AddKeyword { .. }
                    | ContinuousModification::AddDynamicKeyword { .. }
            )
        })
}

fn trick_grants_keywords(trick: &Effect) -> bool {
    granted_keywords(trick).next().is_some()
}

fn trick_grants_keyword(trick: &Effect, granted: impl Fn(&Keyword) -> bool) -> bool {
    granted_keywords(trick).any(|modification| {
        matches!(modification, ContinuousModification::AddKeyword { keyword } if granted(keyword))
    })
}

fn trick_grants_keyword_kind(trick: &Effect, kind: KeywordKind) -> bool {
    granted_keywords(trick).any(|modification| match modification {
        ContinuousModification::AddKeyword { keyword } => keyword.kind() == kind,
        ContinuousModification::AddDynamicKeyword { kind: dynamic, .. } => {
            dynamic.with_value(0).kind() == kind
        }
        _ => false,
    })
}

/// What a stack node does to creatures a pump can answer, and which ones
/// ([`Threatened`]). A fight's subject is its source (CR 701.14a), or the
/// creature its source is attached to, when not a target; damage a named
/// object deals (CR 120.2b) reaches its targets and its source, either of
/// which may be the creature dealing it.
fn pending_removal<'a>(
    state: &GameState,
    node: &'a ResolvedAbility,
) -> Option<(PendingRemoval, Threatened<'a>)> {
    match &node.effect {
        Effect::DealDamage {
            damage_source: Some(_),
            ..
        } => Some((
            PendingRemoval::DealtBy,
            Threatened::Targets(Some(node.source_id)),
        )),
        Effect::DealDamage {
            damage_source: None,
            ..
        } => Some((PendingRemoval::Damage, Threatened::Targets(None))),
        Effect::Fight { subject, .. } => {
            let subject = match subject {
                TargetFilter::SelfRef => Some(node.source_id),
                TargetFilter::AttachedTo => state
                    .objects
                    .get(&node.source_id)
                    .and_then(|source| source.attached_to.as_ref())
                    .and_then(|host| host.as_object()),
                _ => None,
            };
            Some((PendingRemoval::Fight, Threatened::Targets(subject)))
        }
        Effect::Pump { toughness, .. } if !pt_value_is_non_negative(toughness) => {
            Some((PendingRemoval::ToughnessLoss, Threatened::Targets(None)))
        }
        Effect::DamageAll { target, .. } => {
            Some((PendingRemoval::Damage, Threatened::Matching(target)))
        }
        Effect::PumpAll {
            toughness, target, ..
        } if !pt_value_is_non_negative(toughness) => {
            Some((PendingRemoval::ToughnessLoss, Threatened::Matching(target)))
        }
        _ => None,
    }
}

/// Whether a combat-trick payload raises `side` of its creature's power and
/// toughness.
fn trick_raises(trick: &Effect, side: PtSide) -> bool {
    let raises = |value: &PtValue| pt_value_is_non_negative(value) && *value != PtValue::Fixed(0);
    match trick {
        Effect::Pump {
            power, toughness, ..
        } => match side {
            PtSide::Power => raises(power),
            PtSide::Toughness => raises(toughness),
        },
        Effect::DoublePT { mode, .. } => match (mode, side) {
            (DoublePTMode::PowerAndToughness, _)
            | (DoublePTMode::Power, PtSide::Power)
            | (DoublePTMode::Toughness, PtSide::Toughness) => true,
            (DoublePTMode::Power, PtSide::Toughness) | (DoublePTMode::Toughness, PtSide::Power) => {
                false
            }
        },
        Effect::GenericEffect {
            static_abilities, ..
        } => static_abilities
            .iter()
            .flat_map(|definition| &definition.modifications)
            .any(|modification| match (modification, side) {
                (ContinuousModification::AddPower { value }, PtSide::Power)
                | (ContinuousModification::AddToughness { value }, PtSide::Toughness) => *value > 0,
                _ => false,
            }),
        _ => false,
    }
}

/// See [`mode_is_idle`].
fn reactive_effect(effect: &Effect) -> Option<ReactiveMode<'_>> {
    if effect_is_positive_combat_trick(effect) {
        return Some(ReactiveMode::CombatTrick { trick: effect });
    }
    let filter = extract_target_filter(effect)?;
    if filter_targets_stack(filter) {
        return Some(ReactiveMode::StackObject);
    }
    filter_requires_color(filter).then(|| ReactiveMode::ColourTarget(filter_colours(filter)))
}

/// A combat-trick payload ([`effect_is_combat_trick_payload`]) that helps the
/// creature it targets: a `Pump` only when neither change lowers
/// ([`pt_value_is_non_negative`]; a -X/-X is removal, not a trick), a
/// doubling, or a temporary combat modifier.
fn effect_is_positive_combat_trick(effect: &Effect) -> bool {
    match effect {
        Effect::Pump {
            power, toughness, ..
        } => {
            pt_value_is_non_negative(power)
                && pt_value_is_non_negative(toughness)
                && !matches!((power, toughness), (PtValue::Fixed(0), PtValue::Fixed(0)))
        }
        other => effect_is_combat_trick_payload(other),
    }
}

/// Every colour a `HasColor` property names anywhere in `filter`.
fn filter_colours(filter: &TargetFilter) -> Vec<ManaColor> {
    let mut colours = Vec::new();
    collect_filter_colours(filter, &mut colours);
    colours
}

fn collect_filter_colours(filter: &TargetFilter, colours: &mut Vec<ManaColor>) {
    match filter {
        TargetFilter::Typed(typed) => {
            for property in &typed.properties {
                if let FilterProp::HasColor { color } = property {
                    if !colours.contains(color) {
                        colours.push(*color);
                    }
                }
            }
        }
        TargetFilter::And { filters } | TargetFilter::Or { filters } => {
            for inner in filters {
                collect_filter_colours(inner, colours);
            }
        }
        _ => {}
    }
}

/// Whether every object `filter` matches is a spell or ability on the stack.
fn filter_targets_stack(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::StackSpell | TargetFilter::StackAbility { .. } => true,
        TargetFilter::And { filters } => filters.iter().any(filter_targets_stack),
        TargetFilter::Or { filters } => {
            !filters.is_empty() && filters.iter().all(filter_targets_stack)
        }
        _ => false,
    }
}

/// Whether every object `filter` matches must have a particular colour.
fn filter_requires_color(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::Typed(typed) => typed
            .properties
            .iter()
            .any(|property| matches!(property, FilterProp::HasColor { .. })),
        TargetFilter::And { filters } => filters.iter().any(filter_requires_color),
        TargetFilter::Or { filters } => {
            !filters.is_empty() && filters.iter().all(filter_requires_color)
        }
        _ => false,
    }
}

/// A non-mana activated ability (CR 605.1a) of `source` that the AI may
/// activate (CR 602.2: the engine's check of who may activate it and from
/// which zone), whose effective mana cost from
/// `activation_cost_before_target_selection` (CR 601.2f + CR 602.2b) fits in
/// `reach`, which may be activated in this window (CR 602.5d: "activate only
/// as a sorcery" needs a main phase of the AI's own turn, unless the engine
/// finds an effect lets the AI activate it as an instant), and which doesn't
/// sacrifice another player's permanent (CR 701.21a).
fn activation_fits(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
    reach: u32,
    main_phase: bool,
) -> bool {
    if ability.kind != AbilityKind::Activated
        || is_mana_ability(ability)
        || !activation_source_and_activator_are_structurally_eligible(
            ctx.state,
            ctx.ai_player,
            source.id,
            ability,
        )
    {
        return false;
    }
    if !main_phase
        && ability
            .activation_restrictions
            .iter()
            .any(|restriction| matches!(restriction, ActivationRestriction::AsSorcery))
        && ability_confined_to_sorcery_timing(ctx.state, ctx.ai_player, source.id, index)
    {
        return false;
    }
    let effective_mana = if ability.cost.is_some() {
        let Some(cost) =
            activation_cost_before_target_selection(ctx.state, ctx.ai_player, source.id, index)
        else {
            return false;
        };
        if sacrifices_a_source_the_ai_does_not_control(ctx, source, &cost) {
            return false;
        }
        activation_mana_value(&cost).unwrap_or(0)
    } else {
        0
    };
    effective_mana <= reach
}

/// Scores only an ordinary, one-slot activated ability that grants its creature
/// target bare, until-end-of-turn unblockability.
fn evasion_target_verdict(ctx: &PolicyContext<'_>, target: &TargetRef) -> PolicyVerdict {
    if !is_single_target_unblockable_activation(ctx) {
        return PolicyVerdict::neutral(PolicyReason::new("effect_timing_evasion_target_na"));
    }
    let TargetRef::Object(target_id) = target else {
        return PolicyVerdict::neutral(PolicyReason::new("effect_timing_evasion_target_na"));
    };

    // CR 509.1b + CR 508.1a: a grant that cannot reach a declare-blockers step
    // is wasted no matter which phase it was activated in, so this runs ahead
    // of the declare-attackers gate below rather than inside it.
    if target_cannot_attack_this_turn(ctx.state, ctx.ai_player, *target_id) {
        return PolicyVerdict::strong(
            -STRONG_MAX,
            PolicyReason::new("effect_timing_futile_unattacking_evasion_target"),
        );
    }

    if !matches!(ctx.state.phase, Phase::DeclareAttackers) || prompt_has_team_defender(ctx.state) {
        return PolicyVerdict::neutral(PolicyReason::new("effect_timing_evasion_target_na"));
    }

    if !matches!(
        ai_controlled_declared_attacker_blockability(ctx.state, ctx.ai_player, *target_id),
        MaximumBlockDeclarationBlockability::NotBlockable
    ) {
        return PolicyVerdict::neutral(PolicyReason::new(
            "effect_timing_pair_blockable_evasion_target",
        ));
    }

    if current_target_selection_targets(ctx.state)
        .into_iter()
        .flatten()
        .filter_map(|target| match target {
            TargetRef::Object(id) => Some(*id),
            _ => None,
        })
        .any(|sibling| {
            matches!(
                ai_controlled_declared_attacker_blockability(ctx.state, ctx.ai_player, sibling),
                MaximumBlockDeclarationBlockability::Blockable
            )
        })
    {
        PolicyVerdict::strong(
            -STRONG_MAX,
            PolicyReason::new("effect_timing_futile_evasion_target"),
        )
    } else {
        PolicyVerdict::neutral(PolicyReason::new(
            "effect_timing_no_pair_blockable_evasion_target",
        ))
    }
}

fn is_single_target_unblockable_activation(ctx: &PolicyContext<'_>) -> bool {
    let WaitingFor::TargetSelection {
        pending_cast,
        target_slots,
        selection,
        ..
    } = &ctx.decision.waiting_for
    else {
        return false;
    };
    if pending_cast.activation_ability_index.is_none()
        || pending_cast.activation_cost.is_none()
        || !matches!(target_slots.as_slice(), [_])
        || selection.current_slot != 0
        || target_slots[0].optional
        || target_slots[0].chooser.is_some()
        || !matches!(
            pending_cast.ability.kind,
            engine::types::ability::AbilityKind::Activated
        )
        || pending_cast.ability.condition.is_some()
        || pending_cast.ability.optional_targeting
        || pending_cast.ability.optional
        || pending_cast.ability.optional_player.is_some()
        || pending_cast.ability.optional_for.is_some()
        || pending_cast.ability.multi_target.is_some()
        || !pending_cast.ability.target_constraints.is_empty()
    {
        return false;
    }

    let effects = collect_ability_effects(&pending_cast.ability);
    let [Effect::GenericEffect {
        static_abilities,
        duration: Some(Duration::UntilEndOfTurn),
        target: Some(_),
        end_cost: None,
    }] = effects.as_slice()
    else {
        return false;
    };
    targets_creatures_only(effects[0])
        && extract_target_filter(effects[0]).is_some()
        && matches!(static_abilities.as_slice(), [static_ability] if bare_cant_be_blocked(static_ability))
}

/// Ignores display text, but rejects every non-default field that changes a
/// static definition's applicability or semantics.
fn bare_cant_be_blocked(static_ability: &StaticDefinition) -> bool {
    matches!(
        static_ability,
        StaticDefinition {
            mode: engine::types::statics::StaticMode::CantBeBlocked,
            affected: Some(engine::types::ability::TargetFilter::ParentTarget),
            modifications,
            condition: None,
            per_player_condition: None,
            affected_zone: None,
            effect_zone: None,
            active_zones,
            characteristic_defining: false,
            attack_defended: None,
            source_controller: None,
            source_object: None,
            bypass_beneficiary: None,
            protection_does_not_remove: None,
            room_door: None,
            ..
        } if active_zones.is_empty()
            && matches!(
                modifications.as_slice(),
                [ContinuousModification::AddStaticMode {
                    mode: engine::types::statics::StaticMode::CantBeBlocked,
                }]
            )
    )
}

/// CR 805.10d: a defending team declares blockers together, so the ordinary
/// blocker map's exact-controller relation is insufficient when a live teammate
/// could also block. `teammates` excludes the queried player and dead teammates.
fn prompt_has_team_defender(state: &GameState) -> bool {
    let Some(combat) = state.combat.as_ref() else {
        return false;
    };
    current_target_selection_targets(state)
        .into_iter()
        .flatten()
        .filter_map(|target| match target {
            TargetRef::Object(id) => Some(*id),
            _ => None,
        })
        .filter_map(|target_id| {
            combat
                .attackers
                .iter()
                .find(|attacker| attacker.object_id == target_id)
        })
        .any(|attacker| !players::teammates(state, attacker.defending_player).is_empty())
}

/// CR 509.1b-c: in a non-team game, whether the target attacker can appear in
/// some tax-free maximum-requirement declaration for its defending player.
fn declared_attacker_blockability(
    state: &GameState,
    target_id: engine::types::identifiers::ObjectId,
) -> MaximumBlockDeclarationBlockability {
    defending_player_for_attacker(state, target_id).map_or(
        MaximumBlockDeclarationBlockability::NotBlockable,
        |defender| attacker_blockability_in_maximum_free_declaration(state, defender, target_id),
    )
}

fn ai_controlled_declared_attacker_blockability(
    state: &GameState,
    ai_player: PlayerId,
    target_id: engine::types::identifiers::ObjectId,
) -> MaximumBlockDeclarationBlockability {
    if state
        .objects
        .get(&target_id)
        .is_some_and(|object| object.controller == ai_player)
    {
        declared_attacker_blockability(state, target_id)
    } else {
        MaximumBlockDeclarationBlockability::NotBlockable
    }
}

/// CR 509.1b: "can't be blocked" is an evasion restriction, and a restriction is
/// only ever checked when blockers are declared against an attacking creature.
/// A target that cannot be an attacker in this turn's combat therefore gains
/// nothing from the grant, in any phase — which is why this guard sits ahead of
/// the declare-attackers phase gate rather than behind it.
///
/// Gated on `is_on_attacking_team(state, ai_player)` first: the guard suppresses
/// itself on turns when the AI's own team is not the attacking team, since
/// `attacker_declaration_pending_for` answers only about the team that would
/// attack this turn (CR 508.1a + CR 805.10a) and says nothing about a
/// non-attacking-team creature's ability to attack a future turn's combat.
///
/// The per-creature question goes to `combat::attacker_declaration_pending_for`,
/// never to `tapped`: that authority is the single place where every declaration
/// still ahead this turn — the current phase's and each scheduled combat's, each
/// under its own CR 508.1c restriction — is checked against this one object.
///
/// CR 508.1k + CR 511.3: a creature that is currently an attacking creature in
/// the combat in progress is exempt — the exemption reads the live
/// `CombatState`, which CR 511.3 empties at end of combat.
fn target_cannot_attack_this_turn(
    state: &GameState,
    ai_player: PlayerId,
    target_id: engine::types::identifiers::ObjectId,
) -> bool {
    is_on_attacking_team(state, ai_player)
        && defending_player_for_attacker(state, target_id).is_none()
        && !attacker_declaration_pending_for(state, target_id)
}

fn score_action_shape(ctx: &PolicyContext<'_>) -> f64 {
    match &ctx.candidate.action {
        GameAction::PlayLand { .. } => 1.0,
        GameAction::CastSpell { .. } | GameAction::ActivateAbility { .. } => {
            let Some(object) = ctx.source_object() else {
                return 0.0;
            };

            let mut score = 0.0;

            let is_pre_combat_preferred =
                object.card_types.core_types.contains(&CoreType::Creature)
                    || object.card_types.subtypes.iter().any(|s| s == "Aura");
            if is_pre_combat_preferred {
                if matches!(ctx.state.phase, Phase::PreCombatMain) {
                    score += 0.35;

                    // Haste creatures get extra pre-combat bonus — can attack immediately
                    if object.has_keyword(&Keyword::Haste)
                        && object.card_types.core_types.contains(&CoreType::Creature)
                    {
                        score += 0.2;
                    }
                } else {
                    score += 0.1;
                }
            }

            // Removal pre-combat bonus: opens combat lanes by removing blockers.
            // Uses effect_profile so activated removal abilities also benefit.
            // Only applies when untapped creatures exist — tapped creatures can't block.
            if matches!(ctx.state.phase, Phase::PreCombatMain) {
                if let Some(profile) = ctx.effect_profile() {
                    if profile.has_direct_removal_text
                        && untapped_opponent_blocker_value(ctx.state, ctx.ai_player) > 0.0
                    {
                        score += 0.2;
                    }
                }
            }

            // Draw post-combat bonus: draw after combat decisions are resolved
            if matches!(ctx.state.phase, Phase::PostCombatMain) {
                if let Some(profile) = ctx.effect_profile() {
                    if profile.has_draw {
                        score += 0.15;
                    }
                }
            }

            score
        }
        _ => 0.0,
    }
}

fn removal_score(ctx: &PolicyContext<'_>) -> f64 {
    // If the spell exclusively targets creatures, only consider creatures it can hit.
    // For broad/non-creature removal (Vindicate, "destroy target enchantment"), fall
    // back to all opponent creatures — targetable_threat_value only evaluates creatures
    // and would return 0.0 for non-creature-exclusive filters.
    let effects = ctx.effects();
    let max_threat = if let Some(source) = ctx.source_object() {
        let creature_filter = effects
            .iter()
            .filter(|e| targets_creatures_only(e))
            .find_map(|e| extract_target_filter(e));
        if let Some(filter) = creature_filter {
            targetable_threat_value(ctx.state, ctx.ai_player, filter, source.id)
        } else {
            all_opponent_creature_threat(ctx)
        }
    } else {
        all_opponent_creature_threat(ctx)
    };

    let stabilize_bonus = if matches!(ctx.strategic_intent(), StrategicIntent::Stabilize) {
        0.25
    } else {
        0.0
    };

    // Incentivize casting removal now when opponent has pump spells on the stack —
    // killing the pumped creature wastes both the creature and the pump (2-for-1).
    // This asks whether a pump is on the stack, not whether combat is its whole value, so it
    // reads any payload on the entry.
    let pump_response = if !ctx.state.stack.is_empty()
        && ctx.state.stack.iter().any(|entry| {
            entry.controller != ctx.ai_player
                && entry
                    .ability()
                    .map(|a| {
                        collect_ability_effects(a)
                            .iter()
                            .any(|e| effect_is_combat_trick_payload(e))
                    })
                    .unwrap_or(false)
        }) {
        0.5
    } else {
        0.0
    };

    0.3 + (max_threat / 25.0).min(0.8) + stabilize_bonus + pump_response
}

/// Fallback: max threat across all opponent creatures (no filter applied).
fn all_opponent_creature_threat(ctx: &PolicyContext<'_>) -> f64 {
    visible_opponent_creature_value(ctx.state, ctx.ai_player)
}

fn burn_score(ctx: &PolicyContext<'_>) -> f64 {
    let lethal_bias = if matches!(ctx.strategic_intent(), StrategicIntent::PushLethal) {
        0.35
    } else {
        0.0
    };

    removal_score(ctx) + lethal_bias
}

fn counterspell_score(ctx: &PolicyContext<'_>) -> f64 {
    let is_own_turn = turn_control::turn_decision_maker(ctx.state) == ctx.ai_player;
    let patience = ctx.config.profile.interaction_patience;
    let intent_bonus = match ctx.strategic_intent() {
        StrategicIntent::PreserveAdvantage => 0.15,
        StrategicIntent::Stabilize => 0.2,
        _ => 0.0,
    };

    // Creature spells on the stack represent recurring damage — urgency to counter
    // scales with existing opponent board pressure (each additional creature compounds).
    let creature_urgency = if !ctx.state.stack.is_empty() {
        let has_creature_on_stack = ctx.state.stack.iter().any(|entry| {
            entry.controller != ctx.ai_player
                && ctx.state.objects.get(&entry.source_id).is_some_and(|obj| {
                    obj.card_types
                        .core_types
                        .contains(&engine::types::card_type::CoreType::Creature)
                })
        });
        if has_creature_on_stack {
            let opponent_creatures = ctx
                .state
                .battlefield
                .iter()
                .filter(|&&id| {
                    ctx.state.objects.get(&id).is_some_and(|obj| {
                        obj.controller != ctx.ai_player
                            && obj
                                .card_types
                                .core_types
                                .contains(&engine::types::card_type::CoreType::Creature)
                    })
                })
                .count();
            // Base urgency + scaling per existing creature
            0.3 + 0.1 * (opponent_creatures as f64).min(3.0)
        } else {
            0.0
        }
    } else {
        0.0
    };

    // CR 601.2c: a counter's target is chosen while it is being cast, so the cast
    // decision is the last point at which the AI can decline — scale the stack
    // bracket by what the counter would actually hit rather than by the mere
    // presence of a stack.
    let best_impact = best_counter_impact(ctx);
    let stack_pressure = if best_impact < COUNTER_BREAK_EVEN_IMPACT {
        // Nothing on the stack is worth the card the counter itself costs.
        0.0
    } else {
        let impact_factor = ((best_impact - COUNTER_BREAK_EVEN_IMPACT)
            / (COUNTER_IMPACT_THRESHOLD - COUNTER_BREAK_EVEN_IMPACT))
            .clamp(0.0, 1.0);
        impact_factor * ((0.8 * patience) + intent_bonus) + creature_urgency
    };

    // Boost incentive to cast a counter when opponent is countering one of our spells
    let protect_bonus = threatened_own_spell_value(ctx.state, ctx.ai_player)
        * ctx.penalties().protect_spell_bonus_mult;

    if matches!(ctx.decision.waiting_for, WaitingFor::Priority { .. }) {
        if !is_own_turn && stack_pressure > 0.0 {
            stack_pressure + protect_bonus
        } else if protect_bonus > 0.0 {
            // Even on own turn, protect a threatened spell
            protect_bonus
        } else {
            -0.6 * patience
        }
    } else {
        stack_pressure + protect_bonus
    }
}

/// What countering `entry` is worth to the AI, on the [`assess_spell_impact`]
/// scale. A foreign counter is worth only the AI spell it threatens (CR 701.6a —
/// countering it un-cancels that spell); everything else is worth its own impact.
fn counter_target_worth(ctx: &PolicyContext<'_>, entry: &StackEntry) -> f64 {
    foreign_counter_target_of_ai(ctx.state, entry, ctx.ai_player)
        .unwrap_or_else(|| assess_spell_impact(ctx.state, entry))
}

/// Best impact a counter cast right now could remove: the maximum worth over
/// every stack entry the AI does not control.
///
/// Approximation: the counter's own target filter is not applied (the engine
/// matcher is not reachable from here), so a counter that can only hit
/// noncreature spells still sees a creature entry's impact. Accepted — the
/// filter narrows the set, so this can only over-estimate. Target selection
/// picks legally, but "legally" can mean the AI's own spell when that is all
/// the filter reaches; that cast is vetoed in `tactical_gate`
/// (`counter_reaches_nothing_foreign`), not here.
fn best_counter_impact(ctx: &PolicyContext<'_>) -> f64 {
    ctx.state
        .stack
        .iter()
        .filter(|entry| entry.controller != ctx.ai_player)
        .map(|entry| counter_target_worth(ctx, entry))
        .fold(0.0_f64, f64::max)
}

/// Check if any opponent counter spell on the stack threatens one of the AI's spells.
/// Returns the impact value of the most valuable threatened spell, or 0.0 if none.
fn threatened_own_spell_value(state: &GameState, ai_player: PlayerId) -> f64 {
    state
        .stack
        .iter()
        .filter(|entry| entry.controller != ai_player)
        .filter_map(|entry| foreign_counter_target_of_ai(state, entry, ai_player))
        .fold(0.0_f64, f64::max)
}

fn combat_trick_score(ctx: &PolicyContext<'_>) -> f64 {
    // CR 514.2: until-end-of-turn effects end in the cleanup step.
    // Pump effects expire at cleanup — casting outside combat has no lasting impact.
    // Penalty must exceed max search continuation bonus to prevent selection.
    if matches!(
        ctx.state.phase,
        Phase::End | Phase::Cleanup | Phase::Untap | Phase::Upkeep | Phase::Draw
    ) {
        return -2.0;
    }

    // CR 505.1a + CR 307.1 + CR 307.5: a payload the candidate can deliver only at sorcery
    // speed has no later window before this turn's combat, and it lasts through that combat
    // (CR 611.2a + CR 514.2), so timing has nothing to price. Whether it is worth casting is
    // the continuation's and the other policies' question.
    if TimingSubject::of_candidate(ctx).is_some_and(|subject| {
        precombat_main_is_last_trick_window(ctx.state, ctx.ai_player, subject)
    }) {
        return 0.0;
    }

    // Main phases with no active combat: in the precombat main an instant-speed trick can wait
    // for combat, and a postcombat main usually has the turn's combat behind it (CR 505.1a); an
    // added combat phase (CR 500.8) is not read here.
    // Apply a strong penalty that overrides other positive signals.
    if matches!(
        ctx.state.phase,
        Phase::PreCombatMain | Phase::PostCombatMain
    ) && ctx.state.combat.is_none()
    {
        return -2.0;
    }

    let patience = ctx.config.profile.interaction_patience;
    let intent_bonus = match ctx.strategic_intent() {
        StrategicIntent::PushLethal => 0.2,
        StrategicIntent::PreserveAdvantage => 0.1,
        _ => 0.0,
    };
    if matches!(
        ctx.state.phase,
        Phase::BeginCombat | Phase::DeclareAttackers | Phase::DeclareBlockers | Phase::CombatDamage
    ) {
        (0.8 * patience.max(0.5)) + intent_bonus
    } else {
        // EndCombat or any unrecognized phase — mild penalty
        -0.5 * patience
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast_facts::{collect_definition_effects_with, ModeWalk};
    use crate::config::AiConfig;
    use crate::policies::effect_classify::effect_is_temporary_combat_modifier;
    use crate::policies::self_protection_classify::{
        effect_has_defensive_payload, is_self_protection_effect,
    };
    use engine::ai_support::{
        build_decision_context, validated_candidate_actions_for_semantic_owner, ActionMetadata,
        AiDecisionContext, CandidateAction, TacticalClass,
    };
    use engine::game::combat::{
        get_valid_attacker_ids, get_valid_block_targets, AttackTarget, AttackerInfo, CombatState,
    };
    use engine::game::layers::evaluate_layers;
    use engine::game::restrictions::{
        ability_confined_to_sorcery_timing, spell_confined_to_sorcery_timing,
    };
    use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
    use engine::game::zones::create_object;
    use engine::types::ability::{
        AbilityCondition, AbilityCost, AbilityDefinition, AbilityKind, ContinuousModification,
        ControllerRef, Duration, ExtraPhaseAnchor, ExtraPhaseRecipient, MultiTargetSpec,
        ResolvedAbility, StaticDefinition, TargetFilter, TargetRef, TypeFilter, TypedFilter,
    };
    use engine::types::format::FormatConfig;
    use engine::types::game_state::{
        ExtraPhase, GameState, PendingCast, StackEntryKind, TargetEffectDetail,
        TargetSelectionProgress, TargetSelectionSlot, WaitingFor,
    };
    use engine::types::identifiers::{CardId, ExtraPhaseId, ObjectId};
    use engine::types::mana::ManaCostShard::{Black, Blue, Green, Red, White};
    use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
    use engine::types::phase::{PhaseGroup, TurnSegment};
    use engine::types::player::PlayerId;
    use engine::types::statics::StaticMode;
    use engine::types::zones::Zone;
    use rand::rngs::SmallRng;
    use rand::SeedableRng;

    /// The AI's seat in the counterspell fixtures; every other seat is foreign.
    const AI: PlayerId = PlayerId(1);

    fn cant_be_blocked_ability(
        affected: TargetFilter,
        target: Option<TargetFilter>,
        cost: AbilityCost,
    ) -> AbilityDefinition {
        AbilityDefinition::new(
            AbilityKind::Activated,
            Effect::GenericEffect {
                static_abilities: vec![StaticDefinition::new(StaticMode::CantBeBlocked)
                    .affected(affected)
                    .modifications(vec![ContinuousModification::AddStaticMode {
                        mode: StaticMode::CantBeBlocked,
                    }])],
                duration: Some(Duration::UntilEndOfTurn),
                target,
                end_cost: None,
            },
        )
        .cost(cost)
    }

    #[test]
    fn migrated_printed_evasion_does_not_enter_the_bare_timing_gate() {
        use engine::parser::oracle::parse_oracle_text;
        let bare = whirler_ability();
        let Effect::GenericEffect {
            static_abilities, ..
        } = bare.effect.as_ref()
        else {
            panic!("expected existing bare timing fixture");
        };
        assert!(bare_cant_be_blocked(&static_abilities[0]));
        for (name, oracle, card_type) in [
            (
                "Surge Engine",
                r#"Defender
{U}: This creature loses defender and gains "This creature can't be blocked."
{2}{U}: This creature becomes blue and has base power and toughness 5/4. Activate only if this creature doesn't have defender.
{4}{U}{U}: Draw three cards. Activate only if this creature is blue and only once."#,
                "Creature",
            ),
            (
                "Vronos, Masked Inquisitor",
                r#"[+1]: Up to two other target planeswalkers you control phase out at the beginning of the next end step. (Treat them and anything attached to them as though they don't exist until your next turn.)
[−2]: For each opponent, return up to one target nonland permanent that player controls to its owner's hand.
[−7]: Target artifact you control becomes a 9/9 Construct artifact creature and gains vigilance, indestructible, and "This creature can't be blocked.""#,
                "Planeswalker",
            ),
            (
                "Wilson, Subtle Bear",
                r#"Reach, trample
Ward {2}
Wilson, Subtle Bear can't be blocked.
{1}{G}{U}, Exile Wilson from your graveyard: Target creature you control perpetually gains "This creature can't be blocked." Activate only as a sorcery."#,
                "Creature",
            ),
            (
                "Ogre Marauder",
                r#"Whenever this creature attacks, it gains "this creature can't be blocked" until end of turn unless defending player sacrifices a creature of their choice."#,
                "Creature",
            ),
        ] {
            let parsed = parse_oracle_text(oracle, name, &[], &[card_type.into()], &[]);
            let mut found = false;
            let mut check = |effect: &Effect| {
                if let Effect::GenericEffect {
                    static_abilities, ..
                } = effect
                {
                    for outer in static_abilities {
                        if outer.modifications.iter().any(|modification| {
                            matches!(
                                modification,
                                ContinuousModification::GrantStaticAbility { definition }
                                    if definition.mode == StaticMode::CantBeBlocked
                            ) || matches!(
                                modification,
                                ContinuousModification::AddStaticMode {
                                    mode: StaticMode::CantBeBlocked
                                }
                            )
                        }) {
                            found = true;
                            assert_eq!(outer.mode, StaticMode::Continuous, "{name}");
                            assert!(!bare_cant_be_blocked(outer), "{name}");
                        }
                    }
                }
                std::ops::ControlFlow::Continue(())
            };
            for ability in &parsed.abilities {
                let _ = engine::types::ability_visit::visit_ability_def(ability, &mut check);
            }
            for trigger in &parsed.triggers {
                let _ = engine::types::ability_visit::visit_trigger(trigger, &mut check);
            }
            assert!(found, "{name}: parsed evasion payload");
        }
    }

    fn whirler_ability() -> AbilityDefinition {
        cant_be_blocked_ability(
            TargetFilter::ParentTarget,
            Some(TargetFilter::Typed(TypedFilter::creature())),
            AbilityCost::TapCreatures {
                requirement: engine::types::ability::TapCreaturesRequirement::Count { count: 2 },
                filter: TargetFilter::Typed(
                    TypedFilter::new(TypeFilter::Artifact).controller(ControllerRef::You),
                ),
            },
        )
    }

    fn effect_timing_verdict(
        state: &GameState,
        candidate: &CandidateAction,
        config: &AiConfig,
    ) -> PolicyVerdict {
        let decision = build_decision_context(state);
        let context = crate::context::AiContext::empty(&config.weights);
        crate::policies::registry::PolicyRegistry::shared()
            .verdicts(&PolicyContext {
                state,
                decision: &decision,
                candidate,
                ai_player: P0,
                config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            })
            .into_iter()
            .find_map(|(id, verdict)| (id == PolicyId::EffectTiming).then_some(verdict))
            .expect("EffectTimingPolicy must be registered for this production decision")
    }

    fn creature(state: &mut GameState, controller: PlayerId, name: &str) -> ObjectId {
        let id = create_object(
            state,
            CardId(state.next_object_id),
            controller,
            name.to_string(),
            Zone::Battlefield,
        );
        state
            .objects
            .get_mut(&id)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Creature);
        id
    }

    fn install_whirler_prompt(state: &mut GameState, source: ObjectId, targets: Vec<ObjectId>) {
        let mut ability = ResolvedAbility::new(*whirler_ability().effect, Vec::new(), source, P0);
        ability.kind = AbilityKind::Activated;
        let legal_targets: Vec<_> = targets.into_iter().map(TargetRef::Object).collect();
        let mut pending = PendingCast::new(source, CardId(99), ability, ManaCost::zero());
        pending.activation_ability_index = Some(0);
        pending.activation_cost = Some(AbilityCost::Tap);
        state.waiting_for = WaitingFor::TargetSelection {
            player: P0,
            pending_cast: Box::new(pending),
            target_slots: vec![TargetSelectionSlot {
                legal_targets: legal_targets.clone(),
                optional: false,
                chooser: None,
                effect_kind: engine::types::ability::EffectKind::GenericEffect,
                effect_detail: TargetEffectDetail::None,
            }],
            mode_labels: Vec::new(),
            selection: TargetSelectionProgress {
                current_slot: 0,
                selected_slots: Vec::new(),
                current_legal_targets: legal_targets,
                repair: None,
            },
        };
    }

    fn declared_attacker(object_id: ObjectId, defender: PlayerId) -> AttackerInfo {
        AttackerInfo {
            object_id,
            defending_player: defender,
            attack_target: AttackTarget::Player(defender),
            blocked: false,
            band_id: None,
        }
    }

    fn target_candidate(target: ObjectId) -> CandidateAction {
        CandidateAction {
            action: GameAction::ChooseTarget {
                target: Some(TargetRef::Object(target)),
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Target),
        }
    }

    #[test]
    fn whirler_rogue_prefers_the_tapped_declared_blockable_attacker() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 2, 2)
            .with_ability_definition(whirler_ability())
            .id();
        let futile = scenario.add_creature(P0, "Tapped Sick Sibling", 3, 3).id();
        let useful = scenario.add_creature(P0, "Declared Attacker", 3, 3).id();
        let blocker = scenario
            .add_creature(PlayerId(1), "Ready Blocker", 2, 2)
            .id();
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();
        let state = runner.state_mut();
        let futile_object = state.objects.get_mut(&futile).unwrap();
        futile_object.tapped = true;
        futile_object.summoning_sick = true;
        runner.advance_to_phase(Phase::DeclareAttackers);
        assert!(matches!(
            runner.state().waiting_for,
            WaitingFor::DeclareAttackers { .. }
        ));
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![(useful, AttackTarget::Player(PlayerId(1)))],
                bands: Vec::new(),
            })
            .expect("reach guard: declared attacker must be engine-legal");
        let state = runner.state();
        assert!(
            state.objects[&useful].tapped,
            "declaring an attacker must tap it"
        );
        assert!(state.objects[&futile].tapped && state.objects[&futile].summoning_sick);
        assert!(state.combat.as_ref().is_some_and(|combat| {
            combat
                .attackers
                .iter()
                .any(|attacker| attacker.object_id == useful)
        }));
        assert!(
            engine::game::combat::get_valid_block_targets(state)
                .get(&blocker)
                .is_some_and(|targets| targets.contains(&useful)),
            "reach guard: the engine must identify the declared attacker as blockable"
        );
        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();
        let WaitingFor::TargetSelection {
            pending_cast,
            selection,
            ..
        } = &state.waiting_for
        else {
            panic!("Whirler Rogue's ordinary activation must reach TargetSelection");
        };
        assert_eq!(
            pending_cast.activation_ability_index,
            Some(0),
            "reach guard: target prompt must retain the activated-ability index"
        );
        assert!(selection
            .current_legal_targets
            .contains(&TargetRef::Object(futile)));
        assert!(selection
            .current_legal_targets
            .contains(&TargetRef::Object(useful)));

        let config = AiConfig::default();
        let mut rng = SmallRng::seed_from_u64(0);
        assert_eq!(
            crate::choose_action(state, P0, &config, &mut rng),
            Some(GameAction::ChooseTarget {
                target: Some(TargetRef::Object(useful)),
            }),
            "the production chooser must rank Whirler Rogue's blockable declared attacker above a futile sibling"
        );
        let futile_candidate = CandidateAction {
            action: GameAction::ChooseTarget {
                target: Some(TargetRef::Object(futile)),
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Target),
        };
        assert!(matches!(
            effect_timing_verdict(state, &futile_candidate, &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0 && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    #[test]
    fn whirler_rogue_refuses_a_main_phase_evasion_grant_to_a_creature_that_cannot_attack() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 1, 1)
            .with_ability_definition(whirler_ability())
            .id();
        let futile = scenario.add_creature(P0, "Tapped Sick Body", 3, 3).id();
        let useful = scenario.add_creature(P0, "Ready Attacker", 1, 1).id();
        let new_sick = scenario
            .add_creature(P0, "Sick Rookie", 1, 1)
            .with_summoning_sickness()
            .id();
        let blocker = scenario
            .add_creature(PlayerId(1), "Ready Blocker", 2, 2)
            .id();
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();
        let state = runner.state_mut();
        let futile_object = state.objects.get_mut(&futile).unwrap();
        futile_object.tapped = true;
        futile_object.summoning_sick = true;
        // `futile` needs both `tapped` and `summoning_sick`, and there is no
        // `tapped` builder, so it is set post-`build()` here; `new_sick` uses
        // `CardBuilder::with_summoning_sickness()` above instead.

        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();
        assert_eq!(
            state.phase,
            Phase::PreCombatMain,
            "this pins the old phase gate as the defect"
        );
        let WaitingFor::TargetSelection {
            pending_cast,
            selection,
            ..
        } = &state.waiting_for
        else {
            panic!("Whirler Rogue's ordinary activation must reach TargetSelection");
        };
        assert_eq!(
            pending_cast.activation_ability_index,
            Some(0),
            "reach guard: target prompt must retain the activated-ability index"
        );
        assert!(
            pending_cast.activation_cost.is_some(),
            "reach guard: target prompt must retain the activation cost"
        );
        assert!(selection
            .current_legal_targets
            .contains(&TargetRef::Object(futile)));
        assert!(selection
            .current_legal_targets
            .contains(&TargetRef::Object(useful)));
        assert!(
            selection
                .current_legal_targets
                .contains(&TargetRef::Object(blocker)),
            "reach guard: the opponent's creature must be a production-reachable candidate, \
             not merely a synthetic candidate built by hand"
        );
        assert!(selection
            .current_legal_targets
            .contains(&TargetRef::Object(new_sick)));
        assert_eq!(
            selection.current_legal_targets.len(),
            5,
            "pre-beam guard: a sixth legal target would truncate the root beam at \
             max_branching, dropping the lowest beam_priority candidate and silently \
             changing the ranking basis assertion 4 asserts against"
        );

        assert!(get_valid_attacker_ids(state).contains(&useful));
        assert!(!get_valid_attacker_ids(state).contains(&futile));
        assert!(!state.objects[&new_sick].tapped);
        assert!(!get_valid_attacker_ids(state).contains(&new_sick));

        let config = AiConfig::default();

        // Assertion 1 (primary revert-failing assertion): pre-fix this is
        // `Score { delta: 0.0, kind: "effect_timing_evasion_target_na" }`,
        // deterministic and independent of search and softmax.
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(futile), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));

        // Assertion 2 (paired negative sibling / negative control): proves the
        // guard discriminates rather than blanket-penalising.
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(useful), &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_evasion_target_na"
        ));

        // Assertion 3 (the enumerated opponent-controlled cell, measured
        // reachable): on the AI's own turn the opponent's creature genuinely
        // cannot attack either, and `whirler_ability()` imposes no controller
        // restriction on its target.
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(blocker), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));

        // Assertion 4 (chooser-level, deterministic).
        let mut rng = SmallRng::seed_from_u64(0); // any seed: rank/score/probability are seed-invariant here
        let selection = crate::search::choose_action_with_session_diagnostic(
            state,
            &config,
            &mut rng,
            &crate::AiSession::arc_from_game(state),
            &engine::ai_support::AiDecisionContract::issue(state, P0),
        );
        let receipt = selection
            .receipt
            .expect("reach guard: the ranked chooser must emit a receipt");
        assert_eq!(
            receipt.candidates.len(),
            5,
            "reach guard: nothing was gated out below the beam width. This canNOT detect a \
             sixth candidate -- the root beam truncates to max_branching before the receipt \
             is built; current_legal_targets.len() is the guard for that"
        );
        let row = receipt
            .candidates
            .iter()
            .find(|c| {
                c.action
                    == GameAction::ChooseTarget {
                        target: Some(TargetRef::Object(futile)),
                    }
            })
            .expect("reach guard: the futile candidate must appear in the receipt");
        assert_eq!(row.rank, Some(3));
        assert!(!row.is_top_ranked);

        // Assertion 5 (the untapped / summoning-sick axis).
        // Assertion 1 cannot reach this axis, because `futile` is tapped as
        // well as sick, so a `.tapped` substitute still fires on it.
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(new_sick), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    #[test]
    fn a_declared_attacker_is_exempt_from_the_unattacking_evasion_guard() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 1, 1)
            .with_ability_definition(whirler_ability())
            .id();
        let futile = scenario.add_creature(P0, "Tapped Sick Body", 3, 3).id();
        let useful = scenario.add_creature(P0, "Ready Attacker", 1, 1).id();
        scenario
            .add_creature(P0, "Sick Rookie", 1, 1)
            .with_summoning_sickness();
        scenario.add_creature(PlayerId(1), "Ready Blocker", 2, 2);
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();
        let state = runner.state_mut();
        let futile_object = state.objects.get_mut(&futile).unwrap();
        futile_object.tapped = true;
        futile_object.summoning_sick = true;

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![(useful, AttackTarget::Player(PlayerId(1)))],
                bands: Vec::new(),
            })
            .expect("reach guard: declared attacker must be engine-legal");
        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();

        // Do NOT assert `.is_empty()` -- the untapped, non-sick Whirler Rogue
        // source remains eligible.
        assert!(state.objects[&useful].tapped);
        assert!(!get_valid_attacker_ids(state).contains(&useful));
        assert!(!get_valid_attacker_ids(state).contains(&futile));

        let config = AiConfig::default();
        // Two authorities on one board, opposite verdicts: `useful` is a
        // legitimately declared (and therefore tapped) attacker, exempt from
        // the new guard and judged instead by the unchanged blockability
        // comparison; `futile` is not a declared attacker and is judged by
        // the new guard.
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(useful), &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_pair_blockable_evasion_target"
        ));
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(futile), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    #[test]
    fn an_opponents_turn_evasion_target_is_not_judged_by_the_attacking_teams_authority() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::DeclareAttackers;
        state.active_player = PlayerId(1);
        let source = creature(&mut state, P0, "Whirler Rogue");
        let own_ready = creature(&mut state, P0, "Own Ready Nonattacker");
        let enemy_attacker = creature(&mut state, PlayerId(1), "Enemy Attacker");
        let blocker = creature(&mut state, P0, "Ready Blocker");
        state.combat = Some(CombatState {
            attackers: vec![declared_attacker(enemy_attacker, P0)],
            ..Default::default()
        });
        install_whirler_prompt(&mut state, source, vec![own_ready, enemy_attacker]);

        assert!(get_valid_block_targets(&state)
            .get(&blocker)
            .is_some_and(|targets| targets.contains(&enemy_attacker)));

        // (a) Asserted directly so the reason for the team gate is legible
        // from the test: on the opponent's turn
        // `get_valid_attacker_ids` answers about the *opponent's* attacking
        // team, so `own_ready`'s absence from that team-scoped set says
        // nothing about whether `own_ready` itself could attack — it is
        // excluded purely because its controller's team is not this turn's
        // attacking team.
        assert!(!state.objects[&own_ready].tapped);
        assert!(!get_valid_attacker_ids(&state).contains(&own_ready));

        let own_candidate = target_candidate(own_ready);
        let config = AiConfig::default();

        // (b) The instrument has no standing here (exact kind, not a bare
        // "neutral" check): the guard abstains because `is_on_attacking_team`
        // is false for the AI on the opponent's turn, so the verdict falls
        // through to the unchanged blockability comparison, matching the
        // adjacent
        // `opponent_combat_does_not_penalize_own_target_for_enemy_blockable_attacker`
        // fixture this test extends.
        assert!(matches!(
            effect_timing_verdict(&state, &own_candidate, &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_no_pair_blockable_evasion_target"
        ));
    }

    #[test]
    fn opponent_combat_does_not_penalize_own_target_for_enemy_blockable_attacker() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::DeclareAttackers;
        state.active_player = PlayerId(1);
        let source = creature(&mut state, P0, "Whirler Rogue");
        let own_target = creature(&mut state, P0, "Own Nonattacker");
        let enemy_attacker = creature(&mut state, PlayerId(1), "Enemy Attacker");
        let blocker = creature(&mut state, P0, "Ready Blocker");
        state.combat = Some(CombatState {
            attackers: vec![declared_attacker(enemy_attacker, P0)],
            ..Default::default()
        });
        install_whirler_prompt(&mut state, source, vec![own_target, enemy_attacker]);

        assert!(get_valid_block_targets(&state)
            .get(&blocker)
            .is_some_and(|targets| targets.contains(&enemy_attacker)));
        let legal_actions = validated_candidate_actions_for_semantic_owner(&state, P0);
        assert!(legal_actions.iter().any(|candidate| {
            candidate.action
                == GameAction::ChooseTarget {
                    target: Some(TargetRef::Object(own_target)),
                }
        }));
        assert!(legal_actions.iter().any(|candidate| {
            candidate.action
                == GameAction::ChooseTarget {
                    target: Some(TargetRef::Object(enemy_attacker)),
                }
        }));

        let own_candidate = target_candidate(own_target);
        let decision = build_decision_context(&state);
        let config = AiConfig::default();
        let context = crate::context::AiContext::empty(&config.weights);
        assert!(is_single_target_unblockable_activation(&PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &own_candidate,
            ai_player: P0,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        }));
        assert!(matches!(
            effect_timing_verdict(&state, &own_candidate, &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_no_pair_blockable_evasion_target"
        ));
    }

    /// Each attacker must use its actual FFA defender's declaration. The Player
    /// One pair is unrelated; Player Two's blocker can block only its ground
    /// attacker, not the flying Player Two attacker.
    #[test]
    fn declared_attacker_blockability_uses_the_actual_defender() {
        let mut state = GameState::new(FormatConfig::free_for_all(), 3, 42);
        state.phase = Phase::DeclareAttackers;
        let player_one_attacker = creature(&mut state, P0, "Player One Attacker");
        let player_two_attacker = creature(&mut state, P0, "Player Two Attacker");
        let player_two_flying_attacker = creature(&mut state, P0, "Player Two Flyer");
        state
            .objects
            .get_mut(&player_two_flying_attacker)
            .unwrap()
            .keywords
            .push(Keyword::Flying);
        let player_one_blocker = creature(&mut state, PlayerId(1), "Player One Blocker");
        let player_two_blocker = creature(&mut state, PlayerId(2), "Player Two Blocker");
        state.combat = Some(CombatState {
            attackers: vec![
                declared_attacker(player_one_attacker, PlayerId(1)),
                declared_attacker(player_two_attacker, PlayerId(2)),
                declared_attacker(player_two_flying_attacker, PlayerId(2)),
            ],
            ..Default::default()
        });

        let targets = get_valid_block_targets(&state);
        assert!(targets
            .get(&player_one_blocker)
            .is_some_and(|targets| targets.contains(&player_one_attacker)));
        assert!(targets.get(&player_two_blocker).is_some_and(|targets| {
            targets.contains(&player_two_attacker) && !targets.contains(&player_two_flying_attacker)
        }));
        assert_eq!(
            declared_attacker_blockability(&state, player_two_attacker),
            MaximumBlockDeclarationBlockability::Blockable
        );
        assert_eq!(
            declared_attacker_blockability(&state, player_two_flying_attacker),
            MaximumBlockDeclarationBlockability::NotBlockable
        );
    }

    #[test]
    fn team_defender_prompt_stands_down_despite_a_mapped_sibling() {
        let mut state = GameState::new(FormatConfig::two_headed_giant(), 4, 42);
        state.phase = Phase::DeclareAttackers;
        let source = creature(&mut state, P0, "Source");
        let mapped = creature(&mut state, P0, "Mapped Attacker");
        let futile = creature(&mut state, P0, "Futile Target");
        let defender_blocker = creature(&mut state, PlayerId(2), "Defender Blocker");
        let teammate_blocker = creature(&mut state, PlayerId(3), "Teammate Blocker");
        state
            .objects
            .get_mut(&futile)
            .unwrap()
            .keywords
            .push(Keyword::Flying);
        state.combat = Some(CombatState {
            attackers: vec![
                declared_attacker(mapped, PlayerId(2)),
                declared_attacker(futile, PlayerId(2)),
            ],
            ..Default::default()
        });
        install_whirler_prompt(&mut state, source, vec![futile, mapped]);

        assert!(players::teammates(&state, PlayerId(2)).contains(&PlayerId(3)));
        assert!(get_valid_block_targets(&state)
            .get(&defender_blocker)
            .is_some_and(|targets| targets.contains(&mapped)));
        assert!(engine::game::combat::validate_blockers_for_player(
            &state,
            PlayerId(3),
            &[(teammate_blocker, mapped)],
        )
        .is_ok());
        assert_eq!(
            declared_attacker_blockability(&state, futile),
            MaximumBlockDeclarationBlockability::NotBlockable
        );
        assert_eq!(
            declared_attacker_blockability(&state, mapped),
            MaximumBlockDeclarationBlockability::Blockable
        );
        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(futile), &AiConfig::default()),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_evasion_target_na"
        ));
    }

    /// Pins the guard-before-stand-down ordering in
    /// `evasion_target_verdict` -- `target_cannot_attack_this_turn` must run
    /// ahead of `prompt_has_team_defender`'s stand-down, not behind it.
    /// `futile` is tapped here, so it genuinely cannot attack this
    /// turn regardless of the team-blockability ambiguity affecting its
    /// sibling `mapped`. Hoisting `prompt_has_team_defender` above the guard
    /// must flip this assertion to neutral -- verified by mutation.
    #[test]
    fn team_defender_stand_down_does_not_mask_a_genuinely_unattacking_sibling() {
        let mut state = GameState::new(FormatConfig::two_headed_giant(), 4, 42);
        state.phase = Phase::DeclareAttackers;
        let source = creature(&mut state, P0, "Source");
        let mapped = creature(&mut state, P0, "Mapped Attacker");
        let futile = creature(&mut state, P0, "Futile Target");
        let defender_blocker = creature(&mut state, PlayerId(2), "Defender Blocker");
        let teammate_blocker = creature(&mut state, PlayerId(3), "Teammate Blocker");
        state.combat = Some(CombatState {
            attackers: vec![declared_attacker(mapped, PlayerId(2))],
            ..Default::default()
        });
        state.objects.get_mut(&futile).unwrap().tapped = true;
        install_whirler_prompt(&mut state, source, vec![futile, mapped]);

        assert!(players::teammates(&state, PlayerId(2)).contains(&PlayerId(3)));
        assert!(get_valid_block_targets(&state)
            .get(&defender_blocker)
            .is_some_and(|targets| targets.contains(&mapped)));
        assert!(engine::game::combat::validate_blockers_for_player(
            &state,
            PlayerId(3),
            &[(teammate_blocker, mapped)],
        )
        .is_ok());

        // Reach guard: the stand-down condition is genuinely live in this
        // fixture -- `mapped`'s defending player 2 has a teammate, exactly as
        // in the sibling fixture above, so a reviewer cannot dismiss this as
        // testing a fixture where the stand-down never applied.
        assert!(prompt_has_team_defender(&state));

        assert!(state.objects[&futile].tapped);
        assert!(!get_valid_attacker_ids(&state).contains(&futile));

        // Primary revert-failing assertion: with the guard checked ahead of
        // the stand-down (current code), `futile` scores strongly negative
        // even though `prompt_has_team_defender` is true. If the ordering is
        // reverted (stand-down checked first), this becomes
        // `Score { delta: 0.0, "effect_timing_evasion_target_na" }` instead.
        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(futile), &AiConfig::default()),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    /// The `players::teammates(...).contains(&player)` arm of
    /// `is_on_attacking_team` is reachable only in a team format (Two-Headed
    /// Giant here) when the AI itself is not the active player but is the
    /// active player's teammate. Nothing else in this file exercises it —
    /// every other fixture either has the AI as the active player or on the
    /// opponent's (non-teammate) side.
    #[test]
    fn two_headed_giant_teammate_evasion_target_is_judged_by_the_attacking_teams_authority() {
        let mut state = GameState::new(FormatConfig::two_headed_giant(), 4, 42);
        state.phase = Phase::BeginCombat;
        state.active_player = PlayerId(1);
        let source = creature(&mut state, P0, "Source");
        let futile = creature(&mut state, P0, "Futile Teammate Target");
        let ready = creature(&mut state, P0, "Ready Teammate Target");
        state.objects.get_mut(&futile).unwrap().tapped = true;
        install_whirler_prompt(&mut state, source, vec![futile, ready]);

        // Reach guard: P0 is not the active player but is its teammate, so
        // this fixture is on the teammate arm, not the `active_player ==
        // player` arm `team_defender_prompt_stands_down_despite_a_mapped_sibling`
        // and every other fixture above exercise.
        assert_ne!(state.active_player, P0);
        assert!(players::teammates(&state, PlayerId(1)).contains(&P0));
        assert!(!get_valid_attacker_ids(&state).contains(&futile));

        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(futile), &AiConfig::default()),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));

        // Negative control: `ready` is untapped and unrestricted, so on the
        // team-scoped `get_valid_attacker_ids` authority it IS eligible
        // to be declared. A regression that made the eligible-attacker scan
        // active-player-only (instead of whole-team, CR 508.1a + CR 805.10a)
        // would make the guard misfire on every creature P0 controls on its
        // teammate's turn; this sibling assertion would catch that even
        // though the primary assertion above stays green.
        assert!(get_valid_attacker_ids(&state).contains(&ready));
        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(ready), &AiConfig::default()),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_evasion_target_na"
        ));
    }

    #[test]
    fn a_ready_undeclared_creature_is_penalised_once_attackers_have_been_declared() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 2, 2)
            .with_ability_definition(whirler_ability())
            .id();
        let raider = scenario
            .add_creature(P0, "Skyway Raider", 2, 2)
            .flying()
            .id();
        let serra = scenario
            .add_creature(P0, "Watchful Serra", 2, 2)
            .flying()
            .vigilance()
            .id();
        let ready = scenario.add_creature(P0, "Ready Undeclared", 2, 2).id();
        scenario.add_creature(PlayerId(1), "Ground Blocker", 2, 2);
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![
                    (raider, AttackTarget::Player(PlayerId(1))),
                    (serra, AttackTarget::Player(PlayerId(1))),
                ],
                bands: Vec::new(),
            })
            .expect("reach guard: both fliers must be an engine-legal declaration");
        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();

        assert!(matches!(state.phase, Phase::DeclareAttackers));
        assert!(matches!(
            state.waiting_for,
            WaitingFor::TargetSelection { .. }
        ));
        assert!(state.combat.as_ref().is_some_and(|combat| {
            combat.attackers.iter().any(|a| a.object_id == raider)
                && combat.attackers.iter().any(|a| a.object_id == serra)
        }));
        assert!(!state.objects[&ready].tapped && !state.objects[&ready].summoning_sick);
        assert!(get_valid_attacker_ids(state).contains(&ready));
        assert!(defending_player_for_attacker(state, ready).is_none());

        // Vacuity guard: without this, the pre-existing relative-futility
        // sibling comparison in `evasion_target_verdict` fires ahead of the
        // guard under test and the primary assertion below would be green at
        // HEAD too.
        assert_eq!(
            declared_attacker_blockability(state, raider),
            MaximumBlockDeclarationBlockability::NotBlockable
        );
        assert_eq!(
            declared_attacker_blockability(state, serra),
            MaximumBlockDeclarationBlockability::NotBlockable
        );

        let config = AiConfig::default();
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(ready), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));

        // Cell 2, vigilance: `serra` is a currently-attacking creature and
        // stays untapped, so it is exempt and judged by the unchanged
        // blockability comparison rather than by this guard.
        assert!(!state.objects[&serra].tapped);
        assert!(get_valid_attacker_ids(state).contains(&serra));
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(serra), &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_no_pair_blockable_evasion_target"
        ));

        // Cell 2, non-vigilant: `raider` is tapped by the declaration but is
        // exempt for the same reason -- it is currently an attacking
        // creature.
        assert!(state.objects[&raider].tapped);
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(raider), &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_no_pair_blockable_evasion_target"
        ));
    }

    /// Drives past the declare-attackers step to postcombat main, answering
    /// `WaitingFor::DeclareBlockers` if the board's opponent chooses to block.
    /// Bounded loop: a combat phase has finitely many priority windows.
    fn drive_to_postcombat_main(runner: &mut engine::game::scenario::GameRunner) {
        for _ in 0..40 {
            if runner.state().phase == Phase::PostCombatMain {
                return;
            }
            if matches!(
                runner.state().waiting_for,
                WaitingFor::DeclareBlockers { .. }
            ) {
                runner
                    .declare_blockers(&[])
                    .expect("reach guard: declining to block must be legal");
                continue;
            }
            if runner.act(GameAction::PassPriority).is_err() {
                break;
            }
        }
        assert_eq!(
            runner.state().phase,
            Phase::PostCombatMain,
            "drive_to_postcombat_main must reach PostCombatMain within its bounded loop"
        );
    }

    #[test]
    fn a_ready_creature_is_penalised_in_postcombat_main_after_its_combat() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 2, 2)
            .with_ability_definition(whirler_ability())
            .id();
        let declared = scenario.add_creature(P0, "Declared Attacker", 2, 2).id();
        let ready = scenario.add_creature(P0, "Ready Undeclared", 2, 2).id();
        scenario.add_creature(PlayerId(1), "Ready Opposing Blocker", 2, 2);
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![(declared, AttackTarget::Player(PlayerId(1)))],
                bands: Vec::new(),
            })
            .expect("reach guard: the declaration must be engine-legal");
        drive_to_postcombat_main(&mut runner);
        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();

        assert!(matches!(state.phase, Phase::PostCombatMain));
        assert!(state.combat.is_none());
        assert!(get_valid_attacker_ids(state).contains(&ready));
        assert!(!state.objects[&ready].tapped);

        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(ready), &AiConfig::default()),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    #[test]
    fn a_creature_that_already_attacked_is_penalised_in_postcombat_main() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 2, 2)
            .with_ability_definition(whirler_ability())
            .id();
        let raider = scenario
            .add_creature(P0, "Skyway Raider", 2, 2)
            .flying()
            .id();
        let serra = scenario
            .add_creature(P0, "Watchful Serra", 2, 2)
            .flying()
            .vigilance()
            .id();
        let ready = scenario.add_creature(P0, "Ready Undeclared", 2, 2).id();
        scenario.add_creature(PlayerId(1), "Ground Blocker", 2, 2);
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![
                    (raider, AttackTarget::Player(PlayerId(1))),
                    (serra, AttackTarget::Player(PlayerId(1))),
                ],
                bands: Vec::new(),
            })
            .expect("reach guard: both fliers must be an engine-legal declaration");
        drive_to_postcombat_main(&mut runner);
        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();

        assert!(matches!(state.phase, Phase::PostCombatMain));
        assert!(state.combat.is_none());
        // The CR 511.3 teardown, asserted rather than assumed: neither
        // creature that attacked this turn remains a live attacking creature
        // once the combat phase is over.
        assert!(defending_player_for_attacker(state, serra).is_none());
        assert!(defending_player_for_attacker(state, raider).is_none());
        assert!(!state.objects[&serra].tapped);
        assert!(get_valid_attacker_ids(state).contains(&serra));

        let config = AiConfig::default();
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(serra), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ), "primary, revert-failing: the vigilant attacker is no longer exempt once combat is over");
        assert!(
            matches!(
                effect_timing_verdict(state, &target_candidate(ready), &config),
                PolicyVerdict::Score { delta, reason }
                    if delta < 0.0
                        && reason.kind == "effect_timing_futile_unattacking_evasion_target"
            ),
            "paired sibling: the never-declared creature is penalised the same way"
        );
        // Negative control, not revert-failing: `raider` is already tapped
        // and already absent from the eligible set at HEAD, so this row is
        // unchanged by the fix -- included so a reader does not mistake it
        // for discrimination.
        assert!(state.objects[&raider].tapped);
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(raider), &config),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    #[test]
    fn a_scheduled_additional_combat_phase_keeps_a_ready_creature_unpenalised() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 2, 2)
            .with_ability_definition(whirler_ability())
            .id();
        let declared = scenario.add_creature(P0, "Declared Attacker", 2, 2).id();
        let ready = scenario.add_creature(P0, "Ready Undeclared", 2, 2).id();
        let extra_combat_source = scenario
            .add_creature(P0, "Aggravated Assault Stand-In", 1, 1)
            .with_ability_definition(
                AbilityDefinition::new(
                    AbilityKind::Activated,
                    Effect::AdditionalPhase {
                        recipient: ExtraPhaseRecipient::Controller,
                        segment: TurnSegment::Phase(PhaseGroup::Combat),
                        after: ExtraPhaseAnchor::this_main_phase(),
                        followed_by: vec![TurnSegment::Phase(PhaseGroup::PostcombatMain)],
                        count: engine::types::ability::QuantityExpr::Fixed { value: 1 },
                        attacker_restriction: None,
                    },
                )
                .cost(AbilityCost::Tap),
            )
            .id();
        scenario.add_creature(PlayerId(1), "Ready Opposing Blocker", 2, 2);
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        let mut runner = scenario.build();

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![(declared, AttackTarget::Player(PlayerId(1)))],
                bands: Vec::new(),
            })
            .expect("reach guard: the declaration must be engine-legal");
        drive_to_postcombat_main(&mut runner);
        runner
            .act(GameAction::ActivateAbility {
                source_id: extra_combat_source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: the extra-combat activation must be legal");
        runner.advance_until_stack_empty();
        assert!(runner
            .state()
            .extra_phases
            .iter()
            .any(|extra| extra.segment == TurnSegment::Phase(PhaseGroup::Combat)));
        assert!(get_valid_attacker_ids(runner.state()).contains(&ready));

        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");
        let state = runner.state();
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(ready), &AiConfig::default()),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_evasion_target_na"
        ));
    }

    /// CR 508.1c + CR 611.2c: a restriction attached to a scheduled (not yet
    /// begun) combat phase penalises a creature it excludes, even though the
    /// current phase's own declare-attackers step is closed. Cast Last Night
    /// Together through the real pipeline — the `attacker_restriction` this
    /// row depends on is only produced by `additional_phase.rs::resolve`
    /// concretizing the spell's chosen targets into a `TrackedSet`, not by any
    /// hand-built `ExtraPhase`.
    #[test]
    fn a_restricted_scheduled_combat_penalises_a_creature_it_excludes() {
        use engine::types::mana::{ManaType, ManaUnit};

        const LNT_ORACLE: &str = "Choose two target creatures. Untap them. Put two +1/+1 \
            counters on each of them. They gain vigilance, indestructible, and haste until end \
            of turn. After this main phase, there is an additional combat phase. Only the \
            chosen creatures can attack during that combat phase.";

        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PostCombatMain);
        let source = scenario
            .add_creature(P0, "Whirler Rogue", 2, 2)
            .with_ability_definition(whirler_ability())
            .id();
        let chosen_a = scenario.add_creature(P0, "Chosen A", 2, 2).id();
        let chosen_b = scenario.add_creature(P0, "Chosen B", 2, 2).id();
        let unchosen = scenario.add_creature(P0, "Unchosen", 2, 2).id();
        scenario
            .add_creature(P0, "Thopter Payment One", 1, 1)
            .as_artifact();
        scenario
            .add_creature(P0, "Thopter Payment Two", 1, 1)
            .as_artifact();
        scenario.add_creature(PlayerId(1), "Ready Opposing Blocker", 2, 2);
        let lnt = scenario
            .add_spell_to_hand_from_oracle(P0, "Last Night Together", false, LNT_ORACLE)
            .with_mana_cost(ManaCost::generic(2))
            .id();
        scenario.with_mana_pool(
            P0,
            vec![
                ManaUnit::new(ManaType::Colorless, ObjectId(0), false, vec![]),
                ManaUnit::new(ManaType::Colorless, ObjectId(0), false, vec![]),
            ],
        );
        let mut runner = scenario.build();

        let outcome = runner
            .cast(lnt)
            .target_objects(&[chosen_a, chosen_b])
            .resolve();

        // Reach guards.
        assert!(outcome.state().stack.is_empty());
        assert!(runner.state().extra_phases.iter().any(|extra| extra.segment
            == TurnSegment::Phase(PhaseGroup::Combat)
            && extra.attacker_restriction.is_some()));
        assert!(get_valid_attacker_ids(runner.state()).contains(&unchosen));

        runner
            .act(GameAction::ActivateAbility {
                source_id: source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: Whirler Rogue's two-artifact activation must be payable");

        let state = runner.state();
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(unchosen), &AiConfig::default()),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
        // Paired positive row: the restriction, not any queued combat and not
        // any creature, is what moved the verdict.
        assert!(matches!(
            effect_timing_verdict(state, &target_candidate(chosen_a), &AiConfig::default()),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_evasion_target_na"
        ));
    }

    /// CR 508.1c + CR 500.8: a restriction CURRENT on the combat in progress
    /// must not penalise a creature an UNRESTRICTED queued combat would still
    /// admit — the false-penalty direction, at the policy verdict rather than
    /// at the engine predicate (V4's board, one layer up).
    #[test]
    fn a_queued_unrestricted_combat_keeps_a_creature_the_live_restriction_excludes_unpenalised() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::BeginCombat;
        let source = creature(&mut state, P0, "Source");
        let plain = creature(&mut state, P0, "Plain");
        let land_creature = creature(&mut state, P0, "Land Creature");
        state
            .objects
            .get_mut(&land_creature)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Land);
        install_whirler_prompt(&mut state, source, vec![plain, land_creature]);

        state.current_combat_attacker_restriction = Some(TargetFilter::Typed(
            TypedFilter::land().with_type(TypeFilter::Creature),
        ));
        state.current_combat_attacker_restriction_source = Some(source);
        state.extra_phases.push(ExtraPhase {
            anchor: Phase::PostCombatMain,
            segment: TurnSegment::Phase(PhaseGroup::Combat),
            attacker_restriction: None,
            attacker_restriction_source: None,
            id: ExtraPhaseId::default(),
        });

        // Reach guard: this is exactly the value HEAD's conjunct reads, so
        // with it false HEAD cannot produce the asserted verdict.
        assert!(!get_valid_attacker_ids(&state).contains(&plain));

        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(plain), &AiConfig::default()),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_evasion_target_na"
        ));

        // Paired positive control: without the queued unrestricted combat,
        // `plain` IS penalised -- proving `plain` is otherwise attack-eligible
        // on this board and that the primary assertion above is not vacuous.
        state.extra_phases.clear();
        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(plain), &AiConfig::default()),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0
                    && reason.kind == "effect_timing_futile_unattacking_evasion_target"
        ));
    }

    #[test]
    fn a_scheduled_additional_combat_phase_is_actually_entered() {
        let mut scenario = GameScenario::new_n_player(2, 42);
        scenario.at_phase(Phase::PreCombatMain);
        let declared = scenario.add_creature(P0, "Declared Attacker", 2, 2).id();
        // A creature that stays untapped through the first combat: without a
        // potential attacker, the engine auto-skips the extra combat's
        // declare-attackers step entirely (straight to EndCombat), and this
        // test would never reach the state it is pinning.
        scenario.add_creature(P0, "Ready Undeclared", 2, 2);
        let extra_combat_source = scenario
            .add_creature(P0, "Aggravated Assault Stand-In", 1, 1)
            .with_ability_definition(
                AbilityDefinition::new(
                    AbilityKind::Activated,
                    Effect::AdditionalPhase {
                        recipient: ExtraPhaseRecipient::Controller,
                        segment: TurnSegment::Phase(PhaseGroup::Combat),
                        after: ExtraPhaseAnchor::this_main_phase(),
                        followed_by: vec![TurnSegment::Phase(PhaseGroup::PostcombatMain)],
                        count: engine::types::ability::QuantityExpr::Fixed { value: 1 },
                        attacker_restriction: None,
                    },
                )
                .cost(AbilityCost::Tap),
            )
            .id();
        scenario.add_creature(PlayerId(1), "Ready Opposing Blocker", 2, 2);
        let mut runner = scenario.build();

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .act(GameAction::DeclareAttackers {
                attacks: vec![(declared, AttackTarget::Player(PlayerId(1)))],
                bands: Vec::new(),
            })
            .expect("reach guard: the declaration must be engine-legal");
        drive_to_postcombat_main(&mut runner);
        runner
            .act(GameAction::ActivateAbility {
                source_id: extra_combat_source,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach guard: the extra-combat activation must be legal");
        runner.advance_until_stack_empty();

        for _ in 0..40 {
            if runner.state().phase == Phase::DeclareAttackers {
                break;
            }
            if matches!(
                runner.state().waiting_for,
                WaitingFor::DeclareBlockers { .. }
            ) {
                runner
                    .declare_blockers(&[])
                    .expect("reach guard: declining to block must be legal");
                continue;
            }
            if runner.act(GameAction::PassPriority).is_err() {
                break;
            }
        }
        let state = runner.state();

        assert_eq!(state.phase, Phase::DeclareAttackers);
        assert!(!state
            .extra_phases
            .iter()
            .any(|e| e.segment == TurnSegment::Phase(PhaseGroup::Combat)));
        assert!(state
            .combat
            .as_ref()
            .is_some_and(|combat| combat.attackers.is_empty()));
    }

    #[test]
    fn menace_with_one_blocker_is_not_a_maximum_declaration_block() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::DeclareAttackers;
        let source = creature(&mut state, P0, "Source");
        let normal = creature(&mut state, P0, "Normal Attacker");
        let menace = creature(&mut state, P0, "Menace Attacker");
        state
            .objects
            .get_mut(&menace)
            .unwrap()
            .keywords
            .push(Keyword::Menace);
        let blocker = creature(&mut state, PlayerId(1), "Only Blocker");
        state.combat = Some(CombatState {
            attackers: vec![
                declared_attacker(normal, PlayerId(1)),
                declared_attacker(menace, PlayerId(1)),
            ],
            ..Default::default()
        });
        install_whirler_prompt(&mut state, source, vec![normal, menace]);

        assert!(get_valid_block_targets(&state)
            .get(&blocker)
            .is_some_and(|targets| targets.contains(&normal) && targets.contains(&menace)));
        assert_eq!(
            declared_attacker_blockability(&state, normal),
            MaximumBlockDeclarationBlockability::Blockable
        );
        assert_eq!(
            declared_attacker_blockability(&state, menace),
            MaximumBlockDeclarationBlockability::NotBlockable
        );
        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(menace), &AiConfig::default()),
            PolicyVerdict::Score { delta, reason }
                if delta < 0.0 && reason.kind == "effect_timing_futile_evasion_target"
        ));
    }

    #[test]
    fn menace_with_two_blockers_is_a_maximum_declaration_block() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::DeclareAttackers;
        let source = creature(&mut state, P0, "Source");
        let normal = creature(&mut state, P0, "Normal Attacker");
        let menace = creature(&mut state, P0, "Menace Attacker");
        state
            .objects
            .get_mut(&menace)
            .unwrap()
            .keywords
            .push(Keyword::Menace);
        let first_blocker = creature(&mut state, PlayerId(1), "First Blocker");
        let second_blocker = creature(&mut state, PlayerId(1), "Second Blocker");
        state.combat = Some(CombatState {
            attackers: vec![
                declared_attacker(normal, PlayerId(1)),
                declared_attacker(menace, PlayerId(1)),
            ],
            ..Default::default()
        });
        install_whirler_prompt(&mut state, source, vec![normal, menace]);

        for blocker in [first_blocker, second_blocker] {
            assert!(get_valid_block_targets(&state)
                .get(&blocker)
                .is_some_and(|targets| targets.contains(&normal) && targets.contains(&menace)));
        }
        assert_eq!(
            declared_attacker_blockability(&state, menace),
            MaximumBlockDeclarationBlockability::Blockable
        );
        assert!(matches!(
            effect_timing_verdict(&state, &target_candidate(menace), &AiConfig::default()),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_pair_blockable_evasion_target"
        ));
    }

    #[test]
    fn unsupported_target_selection_cannot_leak_an_old_removal_score() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::PreCombatMain;
        let source = creature(&mut state, P0, "Removal Source");
        let victim = creature(&mut state, PlayerId(1), "Removal Victim");
        let ability = ResolvedAbility::new(
            Effect::Destroy {
                target: TargetFilter::Typed(TypedFilter::creature()),
                cant_regenerate: false,
            },
            Vec::new(),
            source,
            P0,
        );
        let targets = vec![TargetRef::Object(victim)];
        state.waiting_for = WaitingFor::TargetSelection {
            player: P0,
            pending_cast: Box::new(PendingCast::new(
                source,
                CardId(100),
                ability,
                ManaCost::zero(),
            )),
            target_slots: vec![TargetSelectionSlot {
                legal_targets: targets.clone(),
                optional: true,
                chooser: None,
                effect_kind: engine::types::ability::EffectKind::Destroy,
                effect_detail: TargetEffectDetail::None,
            }],
            mode_labels: Vec::new(),
            selection: TargetSelectionProgress {
                current_slot: 0,
                selected_slots: Vec::new(),
                current_legal_targets: targets,
                repair: None,
            },
        };
        let candidate = CandidateAction {
            action: GameAction::ChooseTarget { target: None },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Target),
        };
        let config = AiConfig::default();
        let decision = build_decision_context(&state);
        let context = crate::context::AiContext::empty(&config.weights);
        assert!(
            EffectTimingPolicy.score(&PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: P0,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            }) > 0.0,
            "reach guard: the pre-SelectTarget timing score must be nonzero"
        );
        assert!(matches!(
            effect_timing_verdict(&state, &candidate, &config),
            PolicyVerdict::Score { delta: 0.0, reason }
                if reason.kind == "effect_timing_unsupported_target_selection"
        ));
    }

    fn whirler_prompt_is_classified(
        edit: impl FnOnce(&mut PendingCast, &mut TargetSelectionSlot),
    ) -> bool {
        let mut state = GameState::new_two_player(42);
        let source = creature(&mut state, P0, "Source");
        let target = creature(&mut state, P0, "Target");
        install_whirler_prompt(&mut state, source, vec![target]);
        let WaitingFor::TargetSelection {
            pending_cast,
            target_slots,
            ..
        } = &mut state.waiting_for
        else {
            unreachable!("fixture installs an ordinary target prompt");
        };
        edit(pending_cast, &mut target_slots[0]);

        let candidate = target_candidate(target);
        let decision = build_decision_context(&state);
        let config = AiConfig::default();
        let context = crate::context::AiContext::empty(&config.weights);
        is_single_target_unblockable_activation(&PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: P0,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    #[test]
    fn whirler_classifier_rejects_root_and_static_contract_variants() {
        assert!(whirler_prompt_is_classified(|_, _| {}));
        assert!(!whirler_prompt_is_classified(|pending, _| {
            pending.ability.condition = Some(AbilityCondition::EventOutcomeWon);
        }));
        assert!(!whirler_prompt_is_classified(|pending, _| {
            pending.ability.optional = true;
        }));
        assert!(!whirler_prompt_is_classified(|pending, _| {
            pending.ability.optional_targeting = true;
        }));
        assert!(!whirler_prompt_is_classified(|pending, _| {
            pending.ability.multi_target = Some(MultiTargetSpec::fixed(1, 1));
        }));
        assert!(!whirler_prompt_is_classified(|_, slot| {
            slot.chooser = Some(PlayerId(1));
        }));
        assert!(!whirler_prompt_is_classified(|pending, _| {
            let Effect::GenericEffect {
                static_abilities, ..
            } = &mut pending.ability.effect
            else {
                unreachable!("fixture installs a GenericEffect");
            };
            static_abilities[0].affected_zone = Some(Zone::Graveyard);
        }));
    }

    fn counter_effect() -> Effect {
        Effect::Counter {
            target: TargetFilter::StackSpell,
            source_rider: None,
            countered_spell_zone: None,
        }
    }

    /// Push a spell stack entry backed by a real object, so `assess_spell_impact`
    /// can read its mana value and (for `pt`) its creature stats. Returns the
    /// stack entry id.
    fn push_spell(
        state: &mut GameState,
        controller: PlayerId,
        mana_value: u32,
        pt: Option<(i32, i32)>,
        effect: Effect,
        targets: Vec<TargetRef>,
    ) -> ObjectId {
        let source_id = create_object(
            state,
            CardId(state.next_object_id),
            controller,
            "Spell".to_string(),
            Zone::Stack,
        );
        let obj = state.objects.get_mut(&source_id).unwrap();
        obj.mana_cost = ManaCost::generic(mana_value);
        if let Some((power, toughness)) = pt {
            obj.card_types.core_types.push(CoreType::Creature);
            obj.power = Some(power);
            obj.toughness = Some(toughness);
        }
        let ability = ResolvedAbility::new(effect, targets, source_id, controller);
        let id = source_id;
        state.stack.push_back(StackEntry {
            id,
            source_id,
            controller,
            kind: StackEntryKind::Spell {
                ability: Some(Box::new(ability)),
                card_id: CardId(id.0),
                casting_variant: Default::default(),
                actual_mana_spent: 0,
            },
        });
        id
    }

    /// A Priority decision on the opponent's turn with a `CastSpell` candidate —
    /// the seat from which `counterspell_score` is asked whether to hold up or fire.
    fn priority_fixture() -> (AiConfig, AiDecisionContext, CandidateAction) {
        let config = AiConfig::default();
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority { player: AI },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: ObjectId(0),
                card_id: CardId(1),
                targets: Vec::new(),

                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
        };
        (config, decision, candidate)
    }

    fn entry(state: &GameState, id: ObjectId) -> &StackEntry {
        state
            .stack
            .iter()
            .find(|e| e.id == id)
            .expect("stack entry exists")
    }

    #[test]
    fn counter_cast_scores_higher_against_commander_than_birds() {
        // Opponent's turn, one foreign creature spell on the stack in each case.
        let score_for = |mana_value: u32, pt: (i32, i32)| {
            let mut state = GameState::new_two_player(42);
            state.active_player = PlayerId(0);
            state.turn_number = 2;
            push_spell(
                &mut state,
                PlayerId(0),
                mana_value,
                Some(pt),
                Effect::NoOp,
                Vec::new(),
            );

            let (config, decision, candidate) = priority_fixture();
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &crate::context::AiContext::empty(&config.weights),
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            counterspell_score(&ctx)
        };

        // Birds of Paradise: 0.3 (mana value) + 0.3 (0/1 body) = 0.6 impact, under
        // the one-card break-even — the counter is held instead of cast.
        let birds = score_for(1, (0, 1));
        // A 5-mana 4/4: 1.5 + 3.0 = 4.5 impact, at or above the full-value threshold.
        let commander = score_for(5, (4, 4));

        let hold = -0.6 * AiConfig::default().profile.interaction_patience;
        assert!(
            (birds - hold).abs() < 1e-9,
            "A Birds-shaped spell is not worth a card; expected the hold value {hold}, got {birds}"
        );
        assert!(
            commander > birds,
            "Countering a 4/4 commander must beat countering Birds, got {commander} vs {birds}"
        );
        assert!(
            commander > 0.0,
            "A high-impact spell must still draw a positive cast score, got {commander}"
        );
    }

    #[test]
    fn counter_cast_ignores_rival_counter_on_third_party_spell() {
        // Three players: B (P0) counters C (P2)'s spell. Countering B's counter only
        // resolves C's spell — worth nothing to the AI (P1).
        let mut state = GameState::new(FormatConfig::free_for_all(), 3, 42);
        state.active_player = PlayerId(0);
        state.turn_number = 2;
        let c_spell = push_spell(&mut state, PlayerId(2), 4, None, Effect::NoOp, Vec::new());
        let b_counter = push_spell(
            &mut state,
            PlayerId(0),
            2,
            None,
            counter_effect(),
            vec![TargetRef::Object(c_spell)],
        );

        let (config, decision, candidate) = priority_fixture();
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let b_worth = counter_target_worth(&ctx, entry(&state, b_counter));
        assert!(
            b_worth.abs() < 1e-9,
            "A rival counter aimed at a third player's spell is worth nothing, got {b_worth}"
        );
        // Without that rule B's counter would price at 2.1 via Effect::Counter and
        // outrank C's spell (1.2), so this pins the max onto C's spell.
        let best = best_counter_impact(&ctx);
        let c_impact = assess_spell_impact(&state, entry(&state, c_spell));
        assert!(
            (best - c_impact).abs() < 1e-9,
            "Best counter impact must come from C's spell ({c_impact}), got {best}"
        );
    }

    #[test]
    fn counter_cast_values_rival_counter_on_own_spell() {
        // B (P0) counters the AI's own 1-mana trick (impact 0.3, below break-even):
        // the stack-pressure term is silent, but the protect bonus still fires.
        let mut state = GameState::new_two_player(42);
        state.active_player = PlayerId(0);
        state.turn_number = 2;
        let own_spell = push_spell(&mut state, AI, 1, None, Effect::NoOp, Vec::new());
        push_spell(
            &mut state,
            PlayerId(0),
            2,
            None,
            counter_effect(),
            vec![TargetRef::Object(own_spell)],
        );

        let (config, decision, candidate) = priority_fixture();
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let expected = assess_spell_impact(&state, entry(&state, own_spell))
            * ctx.penalties().protect_spell_bonus_mult;
        let score = counterspell_score(&ctx);
        assert!(
            expected > 0.0,
            "Fixture must actually threaten a spell, got {expected}"
        );
        assert!(
            (score - expected).abs() < 1e-9,
            "Protecting a threatened own spell must score exactly the protect bonus {expected}, got {score}"
        );
    }

    #[test]
    fn combat_trick_strongly_penalized_end_step() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::End;
        state.active_player = PlayerId(0);

        let config = AiConfig::default();
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority {
                player: PlayerId(0),
            },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: ObjectId(0),
                card_id: CardId(1),
                targets: Vec::new(),

                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Spell),
        };
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let score = combat_trick_score(&ctx);
        assert!(
            score < -1.5,
            "Combat trick should be strongly penalized during End step, got {score}"
        );
    }

    #[test]
    fn combat_trick_strongly_penalized_main_phase_no_combat() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::PreCombatMain;
        state.active_player = PlayerId(0);
        // No combat state — pump has no combat relevance
        state.combat = None;

        let config = AiConfig::default();
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority {
                player: PlayerId(0),
            },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: ObjectId(0),
                card_id: CardId(1),
                targets: Vec::new(),

                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Spell),
        };
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let score = combat_trick_score(&ctx);
        assert!(
            score < -1.5,
            "Combat trick should be strongly penalized during main phase with no combat, got {score}"
        );
    }

    #[test]
    fn combat_trick_strongly_penalized_postcombat_main() {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::PostCombatMain;
        state.active_player = PlayerId(0);
        state.combat = None;

        let config = AiConfig::default();
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority {
                player: PlayerId(0),
            },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: ObjectId(0),
                card_id: CardId(1),
                targets: Vec::new(),

                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Spell),
        };
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let score = combat_trick_score(&ctx);
        assert!(
            score < -1.5,
            "Combat trick should be strongly penalized during post-combat main with no combat, got {score}"
        );
    }
    /// CR 601.2b + CR 700.2a: a mode is chosen while the spell is being cast, so
    /// a `SelectModes` candidate is where a modal card's removal mode has to be
    /// priced. This policy is an UNGATED consumer of the S11 mode plumbing — it
    /// reads `ctx.effects()` at every search depth — so with mode visibility the
    /// Destroy mode earns `removal_score` while the gain-life mode earns
    /// nothing. REVERT-FAILING: without the `SelectModes` arm of
    /// `PolicyContext::effects` both modes report an empty effect list and both
    /// score exactly 0.0, which is the reported "every mode looks the same"
    /// defect.
    #[test]
    fn select_modes_prices_a_removal_mode_above_a_lifegain_mode() {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;

        // Something worth killing, so `removal_score`'s threat term is live.
        let victim = create_object(
            &mut state,
            CardId(31),
            PlayerId(1),
            "Goblin".to_string(),
            Zone::Battlefield,
        );
        let victim_obj = state.objects.get_mut(&victim).unwrap();
        victim_obj
            .card_types
            .core_types
            .push(engine::types::card_type::CoreType::Creature);
        victim_obj.power = Some(3);
        victim_obj.toughness = Some(3);

        // A two-mode spell on the stack: gain life, or destroy a creature.
        let spell_id = create_object(
            &mut state,
            CardId(32),
            PlayerId(0),
            "Modal Removal".to_string(),
            Zone::Stack,
        );
        let modes = vec![
            engine::types::ability::AbilityDefinition::new(
                engine::types::ability::AbilityKind::Spell,
                Effect::GainLife {
                    amount: engine::types::ability::QuantityExpr::Fixed { value: 4 },
                    player: TargetFilter::Controller,
                },
            ),
            engine::types::ability::AbilityDefinition::new(
                engine::types::ability::AbilityKind::Spell,
                Effect::Destroy {
                    target: TargetFilter::Typed(engine::types::ability::TypedFilter::creature()),
                    cant_regenerate: false,
                },
            ),
        ];
        *std::sync::Arc::make_mut(&mut state.objects.get_mut(&spell_id).unwrap().abilities) =
            modes.clone();

        let resolved =
            ResolvedAbility::new(*modes[0].effect.clone(), Vec::new(), spell_id, PlayerId(0));
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::ModeChoice {
                player: PlayerId(0),
                modal: engine::types::ability::ModalChoice {
                    min_choices: 1,
                    max_choices: 1,
                    mode_count: 2,
                    ..Default::default()
                },
                pending_cast: Box::new(engine::types::game_state::PendingCast::new(
                    spell_id,
                    CardId(32),
                    resolved,
                    ManaCost::zero(),
                )),
                unavailable_modes: Vec::new(),
            },
            candidates: Vec::new(),
        };

        let config = AiConfig::default();
        let ai_context = crate::context::AiContext::empty(&config.weights);
        let score_for = |indices: Vec<usize>| {
            let candidate = CandidateAction {
                action: GameAction::SelectModes { indices },
                metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Selection),
            };
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: PlayerId(0),
                config: &config,
                context: &ai_context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            EffectTimingPolicy.score(&ctx)
        };

        let removal = score_for(vec![1]);
        let lifegain = score_for(vec![0]);
        assert_eq!(
            lifegain, 0.0,
            "the gain-life mode carries no timing signal, got {lifegain}"
        );
        assert!(
            removal >= 0.3,
            "the removal mode must earn removal_score at the mode prompt, got {removal}"
        );
    }

    // ---- D1: a non-protective until-end-of-turn GenericEffect pump is a combat trick ----

    const COORDINATED_ASSAULT: &str = "Up to two target creatures each get +1/+0 and gain first strike until end of turn. (They deal combat damage before creatures without first strike.)";
    const GIANT_GROWTH: &str = "Target creature gets +3/+3 until end of turn.";
    const UNLEASH_FURY: &str = "Double the power of target creature until end of turn.";
    const DWARVEN_SONG: &str = "One or more target creatures become red until end of turn.";
    const HEROIC_INTERVENTION: &str =
        "Permanents you control gain hexproof and indestructible until end of turn.";
    const ADAMANT_WILL: &str = "Target creature gets +2/+2 and gains indestructible until end of turn. (Damage and effects that say \"destroy\" don't destroy it.)";
    const MURDER: &str = "Destroy target creature.";
    const MOTHER_OF_RUNES: &str = "{T}: Target creature you control gains protection from the color of your choice until end of turn.";
    const WELLWISHER: &str = "{T}: You gain 1 life for each Elf on the battlefield.";

    fn parsed(oracle_text: &str, name: &str, core_type: &str) -> Vec<AbilityDefinition> {
        engine::parser::oracle::parse_oracle_text(
            oracle_text,
            name,
            &[],
            &[core_type.to_string()],
            &[],
        )
        .abilities
    }

    /// The first ability's effect of an instant parsed from `oracle_text`.
    fn instant_effect(oracle_text: &str, name: &str) -> Effect {
        (*parsed(oracle_text, name, "Instant")[0].effect).clone()
    }

    /// An instant in `controller`'s hand, built from its verbatim Oracle text.
    fn oracle_instant(
        state: &mut GameState,
        controller: PlayerId,
        name: &str,
        oracle_text: &str,
    ) -> ObjectId {
        oracle_spell(state, controller, name, oracle_text, CoreType::Instant)
    }

    /// An instant or sorcery in `controller`'s hand, built from its verbatim Oracle text.
    fn oracle_spell(
        state: &mut GameState,
        controller: PlayerId,
        name: &str,
        oracle_text: &str,
        core_type: CoreType,
    ) -> ObjectId {
        let abilities = parsed(oracle_text, name, &core_type.to_string());
        let id = create_object(
            state,
            CardId(state.next_object_id),
            controller,
            name.to_string(),
            Zone::Hand,
        );
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(core_type);
        obj.abilities = std::sync::Arc::new(abilities);
        id
    }

    /// A creature on `controller`'s battlefield, able to tap, built from its verbatim Oracle text.
    fn oracle_creature(
        state: &mut GameState,
        controller: PlayerId,
        name: &str,
        oracle_text: &str,
    ) -> ObjectId {
        let abilities = parsed(oracle_text, name, "Creature");
        let id = creature(state, controller, name);
        let obj = state.objects.get_mut(&id).unwrap();
        obj.power = Some(1);
        obj.toughness = Some(1);
        obj.summoning_sick = false;
        obj.abilities = std::sync::Arc::new(abilities);
        id
    }

    fn cast_candidate(state: &GameState, object_id: ObjectId) -> CandidateAction {
        CandidateAction {
            action: GameAction::CastSpell {
                object_id,
                card_id: state.objects[&object_id].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Spell),
        }
    }

    fn activate_candidate(source_id: ObjectId) -> CandidateAction {
        CandidateAction {
            action: GameAction::ActivateAbility {
                source_id,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Ability),
        }
    }

    /// The registry-scaled EffectTiming delta for `candidate`.
    fn timing_delta(state: &GameState, candidate: &CandidateAction) -> f64 {
        match effect_timing_verdict(state, candidate, &AiConfig::default()) {
            PolicyVerdict::Score { delta, .. } => delta,
            PolicyVerdict::Reject { reason } => panic!("EffectTiming rejected: {}", reason.kind),
        }
    }

    /// P0 holds priority on an empty stack in `phase` of `active`'s turn, with a creature on each
    /// side. Turn 5, so the turn-phase activation is 1.0.
    fn d1_board(phase: Phase, active: PlayerId) -> GameState {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 5;
        state.phase = phase;
        state.active_player = active;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        creature(&mut state, P0, "Own Bear");
        creature(&mut state, PlayerId(1), "Opposing Bear");
        state
    }

    /// CR 611.2a + CR 514.2: Coordinated Assault's "+1/+0 and gain first strike until end of
    /// turn" (an until-end-of-turn `GenericEffect`, not a `Pump`) and Giant Growth's "+3/+3
    /// until end of turn" both end at cleanup, so EffectTiming prices them the same: the trick
    /// penalty in the own Draw step, the combat bonus in DeclareAttackers. Unleash Fury's
    /// doubled power (CR 701.10b: +X/+0) reads as Giant Growth does. Dwarven Song's colour
    /// change is not a trick in either row.
    #[test]
    fn effect_timing_prices_a_generic_effect_pump_as_a_combat_trick() {
        assert!(
            matches!(
                instant_effect(COORDINATED_ASSAULT, "Coordinated Assault"),
                Effect::GenericEffect {
                    duration: Some(Duration::UntilEndOfTurn),
                    ..
                }
            ),
            "premise: Coordinated Assault parses as an until-end-of-turn GenericEffect"
        );
        assert!(
            matches!(
                instant_effect(UNLEASH_FURY, "Unleash Fury"),
                Effect::DoublePT { .. }
            ),
            "premise: Unleash Fury parses as DoublePT"
        );
        assert!(
            matches!(
                instant_effect(GIANT_GROWTH, "Giant Growth"),
                Effect::Pump { .. }
            ),
            "premise: Giant Growth parses as Pump"
        );

        for (phase, combat) in [(Phase::Draw, false), (Phase::DeclareAttackers, true)] {
            let mut state = d1_board(phase, P0);
            if combat {
                state.combat = Some(CombatState::default());
            }
            let ca = oracle_instant(&mut state, P0, "Coordinated Assault", COORDINATED_ASSAULT);
            let gg = oracle_instant(&mut state, P0, "Giant Growth", GIANT_GROWTH);
            let uf = oracle_instant(&mut state, P0, "Unleash Fury", UNLEASH_FURY);
            let ds = oracle_instant(&mut state, P0, "Dwarven Song", DWARVEN_SONG);
            let d = |id| timing_delta(&state, &cast_candidate(&state, id));
            let (d_ca, d_gg, d_uf, d_ds) = (d(ca), d(gg), d(uf), d(ds));
            assert!(
                (d_ca - d_gg).abs() < 1e-9,
                "{phase:?}: Coordinated Assault {d_ca} must price as Giant Growth {d_gg}"
            );
            assert!(
                (d_uf - d_gg).abs() < 1e-9,
                "{phase:?}: Unleash Fury {d_uf} must price as Giant Growth {d_gg}"
            );
            if combat {
                assert!(d_gg > 0.0, "{phase:?}: the combat bonus fires, got {d_gg}");
            } else {
                assert!(d_gg < 0.0, "{phase:?}: the trick penalty fires, got {d_gg}");
            }
            assert_eq!(d_ds, 0.0, "{phase:?}: a colour change is not a trick");
        }
    }

    /// CR 608.2b: removal that kills a creature an opposing until-end-of-turn pump targets
    /// leaves the pump with nothing to do, so an opposing Coordinated Assault on the stack earns
    /// the AI's Murder the same response bonus as an opposing Giant Growth. The AI's own pump on
    /// the stack earns nothing.
    #[test]
    fn removal_answers_an_opposing_generic_effect_pump_on_the_stack() {
        let murder_delta = |stack: Option<(PlayerId, &str, &str)>| {
            let mut state = d1_board(Phase::PreCombatMain, PlayerId(1));
            let murder = oracle_instant(&mut state, P0, "Murder", MURDER);
            let own_target = creature(&mut state, P0, "Own Pump Target");
            let opposing_target = creature(&mut state, PlayerId(1), "Opposing Pump Target");
            if let Some((controller, name, oracle_text)) = stack {
                let target = if controller == P0 {
                    own_target
                } else {
                    opposing_target
                };
                push_spell(
                    &mut state,
                    controller,
                    1,
                    None,
                    instant_effect(oracle_text, name),
                    vec![TargetRef::Object(target)],
                );
            }
            timing_delta(&state, &cast_candidate(&state, murder))
        };
        let empty = murder_delta(None);
        let gg_bonus = murder_delta(Some((PlayerId(1), "Giant Growth", GIANT_GROWTH))) - empty;
        assert!(
            gg_bonus > 0.0,
            "reach: an opposing Giant Growth on the stack earns removal a bonus, got {gg_bonus}"
        );
        let ca_bonus = murder_delta(Some((
            PlayerId(1),
            "Coordinated Assault",
            COORDINATED_ASSAULT,
        ))) - empty;
        assert!(
            (ca_bonus - gg_bonus).abs() < 1e-9,
            "an opposing Coordinated Assault earns the Giant Growth bonus {gg_bonus}, got {ca_bonus}"
        );
        let undying = murder_delta(Some((PlayerId(1), "Undying Evil", UNDYING_EVIL))) - empty;
        assert!(
            undying.abs() < 1e-9,
            "a grant bound to no combat is not a pump to answer, got {undying}"
        );
        let own_ca = murder_delta(Some((P0, "Coordinated Assault", COORDINATED_ASSAULT))) - empty;
        assert!(
            own_ca.abs() < 1e-9,
            "the AI's own pump on the stack earns nothing, got {own_ca}"
        );
    }

    /// The opponent's main phase, with its Murder on the stack aimed at a creature of P0's.
    fn under_murder() -> GameState {
        let mut state = d1_board(Phase::PreCombatMain, PlayerId(1));
        let victim = creature(&mut state, P0, "Victim");
        push_spell(
            &mut state,
            PlayerId(1),
            3,
            None,
            instant_effect(MURDER, "Murder"),
            vec![TargetRef::Object(victim)],
        );
        state
    }

    /// CR 702.11b + CR 702.12b + CR 702.16b: hexproof, indestructible and protection pay off
    /// against removal in any phase, so a protective grant is not priced as a combat trick,
    /// whoever it affects. With an opposing Murder on the stack in the opponent's main phase,
    /// and in the AI's own End step, Heroic Intervention and Adamant Will price as Dwarven Song,
    /// and Mother of Runes' activation as Wellwisher's, while Coordinated Assault takes the
    /// trick penalty on the same boards.
    #[test]
    fn effect_timing_does_not_price_a_protective_grant_as_a_combat_trick() {
        let adamant = instant_effect(ADAMANT_WILL, "Adamant Will");
        assert!(
            effect_is_temporary_combat_modifier(&adamant) && effect_has_defensive_payload(&adamant),
            "premise: Adamant Will is a temporary combat modifier with a protective payload, so \
             its protective keyword is what refuses it: {adamant:?}"
        );
        assert!(
            !is_self_protection_effect(&adamant),
            "premise: Adamant Will is not self-scoped, so the boundary must be scope-free"
        );

        let boards = [
            ("opponent's main phase, Murder on the stack", under_murder()),
            ("own End step", d1_board(Phase::End, P0)),
        ];
        for (label, mut state) in boards {
            let hi = oracle_instant(&mut state, P0, "Heroic Intervention", HEROIC_INTERVENTION);
            let aw = oracle_instant(&mut state, P0, "Adamant Will", ADAMANT_WILL);
            let ds = oracle_instant(&mut state, P0, "Dwarven Song", DWARVEN_SONG);
            let ca = oracle_instant(&mut state, P0, "Coordinated Assault", COORDINATED_ASSAULT);
            let mor = oracle_creature(&mut state, P0, "Mother of Runes", MOTHER_OF_RUNES);
            let ww = oracle_creature(&mut state, P0, "Wellwisher", WELLWISHER);
            let cast = |id| timing_delta(&state, &cast_candidate(&state, id));
            let activate = |id| timing_delta(&state, &activate_candidate(id));
            let d_ds = cast(ds);
            assert!(
                cast(ca) < d_ds - 1.5,
                "{label}: reach: the trick penalty fires on this board"
            );
            assert!(
                (cast(hi) - d_ds).abs() < 1e-9,
                "{label}: Heroic Intervention must price as Dwarven Song"
            );
            assert!(
                (cast(aw) - d_ds).abs() < 1e-9,
                "{label}: Adamant Will must price as Dwarven Song"
            );
            assert!(
                (activate(mor) - activate(ww)).abs() < 1e-9,
                "{label}: Mother of Runes' activation must price as Wellwisher's"
            );
        }
    }

    const PAST_IN_FLAMES: &str = "Each instant and sorcery card in your graveyard gains flashback until end of turn. The flashback cost is equal to its mana cost.\nFlashback {4}{R} (You may cast this card from your graveyard for its flashback cost. Then exile it.)";
    const FLASHBACK: &str = "Target instant or sorcery card in your graveyard gains flashback until end of turn. The flashback cost is equal to its mana cost. (You may cast that card from your graveyard for its flashback cost. Then exile it.)";
    const UNDYING_EVIL: &str = "Target creature gains undying until end of turn. (When it dies, if it had no +1/+1 counters on it, return it to the battlefield under its owner's control with a +1/+1 counter on it.)";
    const CAULDRON_HAZE: &str = "Choose any number of target creatures. Each of those creatures gains persist until end of turn. (When it dies, if it had no -1/-1 counters on it, return it to the battlefield under its owner's control with a -1/-1 counter on it.)";
    const ANTLER_SKULKIN: &str = "{2}: Target white creature gains persist until end of turn. (When it dies, if it had no -1/-1 counters on it, return it to the battlefield under its owner's control with a -1/-1 counter on it.)";
    const AMOEBOID_CHANGELING: &str = "Changeling (This card is every creature type.)\n{T}: Target creature gains all creature types until end of turn.\n{T}: Target creature loses all creature types until end of turn.";
    const BLADES_OF_VELIS_VEL: &str = "Changeling (This card is every creature type.)\nUp to two target creatures each get +2/+0 and gain all creature types until end of turn.";
    const CORPOREAL_PROJECTION: &str = "Target creature you control gains myriad until end of turn. (Whenever it attacks, for each opponent other than defending player, you may create a token copy that's tapped and attacking that player or a planeswalker they control. Exile the tokens at end of combat.)\nOverload {3}{U}{U}{R}{R} (You may cast this spell for its overload cost. If you do, change \"target\" in its text to \"each.\")";

    /// CR 702.93a + CR 702.79a: undying and persist pay off when the creature dies, in whatever
    /// phase that happens, and CR 702.34a: flashback when the card is cast from the graveyard.
    /// None of that value is bound to this turn's combat, and a bare creature-type grant
    /// (CR 702.73a) has none there either, so each cast reads as Dwarven Song and each
    /// activation as Wellwisher's on every board. CR 702.116a: Corporeal Projection's myriad is
    /// paid out when the creature attacks, and Blades of Velis Vel still gives +2/+0, so both
    /// stay priced as Coordinated Assault is, and Akki Drillmaster's haste does too. The
    /// sorcery-speed row is exempt only in a precombat main, where no later window opens for it.
    #[test]
    fn effect_timing_does_not_price_a_grant_whose_value_lands_outside_combat() {
        for (name, oracle_text) in [
            ("Past in Flames", PAST_IN_FLAMES),
            ("Flashback", FLASHBACK),
            ("Undying Evil", UNDYING_EVIL),
            ("Cauldron Haze", CAULDRON_HAZE),
            ("Blades of Velis Vel", BLADES_OF_VELIS_VEL),
            ("Corporeal Projection", CORPOREAL_PROJECTION),
        ] {
            let abilities = parsed(oracle_text, name, "Instant");
            assert!(
                crate::cast_facts::collect_definition_effects(&abilities[0])
                    .into_iter()
                    .any(effect_is_temporary_combat_modifier),
                "premise: {name} resolves a temporary combat modifier, so the keyword is what \
                 refuses or keeps it: {abilities:?}"
            );
        }

        let boards = [
            ("own precombat main", d1_board(Phase::PreCombatMain, P0)),
            ("own postcombat main", d1_board(Phase::PostCombatMain, P0)),
            ("own End step", d1_board(Phase::End, P0)),
            ("opponent's main phase, Murder on the stack", under_murder()),
        ];
        for (label, mut state) in boards {
            let ds = oracle_instant(&mut state, P0, "Dwarven Song", DWARVEN_SONG);
            let ca = oracle_instant(&mut state, P0, "Coordinated Assault", COORDINATED_ASSAULT);
            let bv = oracle_instant(&mut state, P0, "Blades of Velis Vel", BLADES_OF_VELIS_VEL);
            let cp = oracle_spell(
                &mut state,
                P0,
                "Corporeal Projection",
                CORPOREAL_PROJECTION,
                CoreType::Sorcery,
            );
            let pif = oracle_spell(
                &mut state,
                P0,
                "Past in Flames",
                PAST_IN_FLAMES,
                CoreType::Sorcery,
            );
            let unpriced_casts = [
                ("Past in Flames", pif),
                (
                    "Flashback",
                    oracle_instant(&mut state, P0, "Flashback", FLASHBACK),
                ),
                (
                    "Undying Evil",
                    oracle_instant(&mut state, P0, "Undying Evil", UNDYING_EVIL),
                ),
                (
                    "Cauldron Haze",
                    oracle_instant(&mut state, P0, "Cauldron Haze", CAULDRON_HAZE),
                ),
            ];
            let ww = oracle_creature(&mut state, P0, "Wellwisher", WELLWISHER);
            let akki = oracle_creature(&mut state, P0, "Akki Drillmaster", AKKI_DRILLMASTER);
            let unpriced_activations = [
                (
                    "Antler Skulkin",
                    oracle_creature(&mut state, P0, "Antler Skulkin", ANTLER_SKULKIN),
                ),
                (
                    "Amoeboid Changeling",
                    oracle_creature(&mut state, P0, "Amoeboid Changeling", AMOEBOID_CHANGELING),
                ),
            ];
            let cast = |id| timing_delta(&state, &cast_candidate(&state, id));
            let activate = |id| timing_delta(&state, &activate_candidate(id));
            let (d_ds, d_ww) = (cast(ds), activate(ww));

            for (name, id) in unpriced_casts {
                let delta = cast(id);
                assert!(
                    (delta - d_ds).abs() < 1e-9,
                    "{label}: {name} {delta} must price as Dwarven Song {d_ds}"
                );
            }
            for (name, id) in unpriced_activations {
                let delta = activate(id);
                assert!(
                    (delta - d_ww).abs() < 1e-9,
                    "{label}: {name} {delta} must price as Wellwisher {d_ww}"
                );
            }

            assert!(
                cast(ca) < d_ds - 1.5,
                "{label}: reach: the trick penalty fires on this board"
            );
            assert!(
                (cast(bv) - cast(ca)).abs() < 1e-9,
                "{label}: Blades of Velis Vel's +2/+0 is a trick, whatever types it adds"
            );
            assert!(
                activate(akki) < d_ww - 1.5,
                "{label}: Akki Drillmaster's haste stays priced"
            );
            if state.phase == Phase::PreCombatMain {
                assert!(
                    (cast(cp) - d_ds).abs() < 1e-9,
                    "{label}: a sorcery's last window before combat prices nothing"
                );
            } else {
                assert!(
                    cast(cp) < d_ds - 1.5,
                    "{label}: Corporeal Projection's myriad stays priced"
                );
            }
        }
    }

    const AKKI_DRILLMASTER: &str = "{T}: Target creature gains haste until end of turn.";
    const SHIVAN_DRAGON: &str = "Flying\n{R}: This creature gets +1/+0 until end of turn.";

    /// A creature card in P0's hand with `mana_cost` and `abilities`.
    fn creature_in_hand(
        state: &mut GameState,
        name: &str,
        mana_cost: ManaCost,
        abilities: Vec<AbilityDefinition>,
    ) -> ObjectId {
        let id = create_object(
            state,
            CardId(state.next_object_id),
            P0,
            name.to_string(),
            Zone::Hand,
        );
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(CoreType::Creature);
        obj.mana_cost = mana_cost;
        obj.abilities = std::sync::Arc::new(abilities);
        id
    }

    /// CR 113.3b + CR 608.3a + CR 611.2a: a permanent spell's activated pump resolves only once
    /// it is activated, after the permanent has entered, so it does not make the cast a combat
    /// trick. Akki Drillmaster's "{T}: Target creature gains haste until end of turn." (an
    /// until-end-of-turn `GenericEffect`) and Shivan Dragon's "{R}: This creature gets +1/+0
    /// until end of turn." (a `Pump`) price their precombat-main cast as a vanilla creature of
    /// the same cost does, on a board where Coordinated Assault takes the trick penalty.
    #[test]
    fn effect_timing_does_not_price_a_permanent_spells_activated_pump_as_a_combat_trick() {
        let cost = |shards: Vec<_>, generic| ManaCost::Cost { shards, generic };
        for (name, oracle_text, keywords, mana_cost) in [
            (
                "Akki Drillmaster",
                AKKI_DRILLMASTER,
                &[][..],
                cost(vec![Red], 2),
            ),
            (
                "Shivan Dragon",
                SHIVAN_DRAGON,
                &["Flying"][..],
                cost(vec![Red, Red], 4),
            ),
        ] {
            let keywords: Vec<String> = keywords.iter().map(|k| k.to_string()).collect();
            let abilities = engine::parser::oracle::parse_oracle_text(
                oracle_text,
                name,
                &keywords,
                &["Creature".to_string()],
                &[],
            )
            .abilities;
            assert!(
                abilities.iter().all(|a| a.kind != AbilityKind::Spell)
                    && abilities.iter().any(|a| a.kind == AbilityKind::Activated
                        && effect_is_combat_trick_payload(&a.effect)),
                "premise: {name} carries a combat-trick payload in an activated ability and has \
                 no spell ability: {abilities:?}"
            );

            let mut state = d1_board(Phase::PreCombatMain, P0);
            let card = creature_in_hand(&mut state, name, mana_cost.clone(), abilities);
            let vanilla = creature_in_hand(&mut state, "Vanilla", mana_cost, Vec::new());
            let ca = oracle_instant(&mut state, P0, "Coordinated Assault", COORDINATED_ASSAULT);
            let d = |id| timing_delta(&state, &cast_candidate(&state, id));
            let d_vanilla = d(vanilla);
            assert!(
                d(ca) < d_vanilla - 1.5,
                "{name}: reach: the trick penalty fires on this board"
            );
            assert!(
                (d(card) - d_vanilla).abs() < 1e-9,
                "{name}: the cast {} must price as a vanilla creature's {d_vanilla}",
                d(card)
            );
        }
    }

    const BARGE_IN: &str = "Target attacking creature gets +2/+2 until end of turn. Each attacking non-Human creature gains trample until end of turn.";
    const ARM_THE_CATHARS: &str = "Until end of turn, target creature gets +3/+3, up to one other target creature gets +2/+2, and up to one other target creature gets +1/+1. Those creatures gain vigilance until end of turn.";

    /// The combat-trick payload effects in the spell ability chain of a card parsed from
    /// `oracle_text`.
    fn trick_payloads(oracle_text: &str, name: &str, core_type: CoreType) -> Vec<Effect> {
        parsed(oracle_text, name, &core_type.to_string())
            .iter()
            .filter(|a| a.kind == AbilityKind::Spell)
            .flat_map(crate::cast_facts::collect_definition_effects)
            .filter(|effect| effect_is_combat_trick_payload(effect))
            .cloned()
            .collect()
    }

    /// CR 611.2a + CR 514.2: one spell is one combat trick, however many until-end-of-turn
    /// payloads its resolution carries. Barge In's `Pump` plus trample grant, and Arm the
    /// Cathars' three `Pump`s plus vigilance grant, price as Giant Growth's single `Pump` does:
    /// the trick penalty out of combat, the combat bonus in DeclareAttackers. Arm the Cathars is a
    /// sorcery, so it is priced in its controller's postcombat main phase, a window it can be cast in (CR 307.1) with the turn's combat behind it (CR 505.1a).
    #[test]
    fn effect_timing_prices_a_multi_payload_trick_once() {
        let barge_in = trick_payloads(BARGE_IN, "Barge In", CoreType::Instant);
        assert!(
            barge_in.len() >= 2
                && barge_in.iter().any(|e| matches!(e, Effect::Pump { .. }))
                && barge_in
                    .iter()
                    .any(|e| matches!(e, Effect::GenericEffect { .. })),
            "premise: Barge In carries a Pump and a GenericEffect trick payload: {barge_in:?}"
        );
        let arm = trick_payloads(ARM_THE_CATHARS, "Arm the Cathars", CoreType::Sorcery);
        assert!(
            arm.iter()
                .filter(|e| matches!(e, Effect::Pump { .. }))
                .count()
                >= 2,
            "premise: Arm the Cathars carries several Pump trick payloads: {arm:?}"
        );

        for (phase, combat) in [(Phase::End, false), (Phase::DeclareAttackers, true)] {
            let mut state = d1_board(phase, P0);
            if combat {
                state.combat = Some(CombatState::default());
            }
            let bi = oracle_instant(&mut state, P0, "Barge In", BARGE_IN);
            let gg = oracle_instant(&mut state, P0, "Giant Growth", GIANT_GROWTH);
            let d = |id| timing_delta(&state, &cast_candidate(&state, id));
            let (d_bi, d_gg) = (d(bi), d(gg));
            if combat {
                assert!(d_gg > 0.0, "{phase:?}: the combat bonus fires, got {d_gg}");
            } else {
                assert!(d_gg < 0.0, "{phase:?}: the trick penalty fires, got {d_gg}");
            }
            assert!(
                (d_bi - d_gg).abs() < 1e-9,
                "{phase:?}: Barge In {d_bi} must price as Giant Growth {d_gg}"
            );
        }

        let mut state = d1_board(Phase::PostCombatMain, P0);
        let arm = oracle_spell(
            &mut state,
            P0,
            "Arm the Cathars",
            ARM_THE_CATHARS,
            CoreType::Sorcery,
        );
        let gg = oracle_instant(&mut state, P0, "Giant Growth", GIANT_GROWTH);
        let d = |id| timing_delta(&state, &cast_candidate(&state, id));
        let (d_arm, d_gg) = (d(arm), d(gg));
        assert!(d_gg < 0.0, "reach: the trick penalty fires, got {d_gg}");
        assert!(
            (d_arm - d_gg).abs() < 1e-9,
            "Arm the Cathars {d_arm} must price as Giant Growth {d_gg}"
        );
    }

    // ---- A payload confined to sorcery timing has no later window before combat ----

    const OVERRUN: &str = "Creatures you control get +3/+3 and gain trample until end of turn. (Each of those creatures can deal excess combat damage to the player or planeswalker it's attacking.)";
    const OVERCOME: &str = "Creatures you control get +2/+2 and gain trample until end of turn. (Each of those creatures can deal excess combat damage to the player or planeswalker it's attacking.)";
    const BURST_OF_SPEED: &str = "Creatures you control gain haste until end of turn. (They can attack and {T} even if they just came under your control.)";
    const DEAFENING_CLARION: &str = "Choose one or both —\n• Deafening Clarion deals 3 damage to each creature.\n• Creatures you control gain lifelink until end of turn.";
    const SWELTERING_SUNS: &str =
        "Sweltering Suns deals 3 damage to each creature.\nCycling {3} ({3}, Discard this card: Draw a card.)";
    const GARRUK_WILDSPEAKER: &str = "[+1]: Untap two target lands.\n[−1]: Create a 3/3 green Beast creature token.\n[−4]: Creatures you control get +3/+3 and gain trample until end of turn.";
    const BRAVE_KIN_DUO: &str =
        "{1}, {T}: Target creature gets +1/+1 until end of turn. Activate only as a sorcery.";
    const ROCKFACE_VILLAGE: &str = "{T}: Add {C}.\n{T}: Add {R}. Spend this mana only to cast a creature spell.\n{R}, {T}: Target Lizard, Mouse, Otter, or Raccoon you control gets +1/+0 and gains haste until end of turn. Activate only as a sorcery.";
    const ELSPETH_KNIGHT_ERRANT: &str = "[+1]: Create a 1/1 white Soldier creature token.\n[+1]: Target creature gets +3/+3 and gains flying until end of turn.\n[−8]: You get an emblem with \"Artifacts, creatures, enchantments, and lands you control have indestructible.\"";
    const SORIN_VAMPIRE_LORD: &str = "[+1]: Up to one target creature gets +2/+0 until end of turn.\n[−2]: Sorin deals 4 damage to any target. You gain 4 life.\n[−8]: Until end of turn, each Vampire you control gains \"{T}: Gain control of target creature.\"";
    const NISSA_GENESIS_MAGE: &str = "[+2]: Untap up to two target creatures and up to two target lands.\n[−3]: Target creature gets +5/+5 until end of turn.\n[−10]: Look at the top ten cards of your library. You may put any number of creature and/or land cards from among them onto the battlefield. Put the rest on the bottom of your library in a random order.";
    const ROWANS_TALENT: &str = "Enchant planeswalker\nEnchanted planeswalker has \"[+1]: Up to one target creature gets +2/+0 and gains first strike and trample until end of turn.\"\nWhenever you activate a loyalty ability of enchanted planeswalker, copy that ability. You may choose new targets for the copy.";
    const THE_WANDERING_EMPEROR: &str = "Flash\nAs long as The Wandering Emperor entered this turn, you may activate her loyalty abilities any time you could cast an instant.\n[+1]: Put a +1/+1 counter on up to one target creature. It gains first strike until end of turn.\n[−1]: Create a 2/2 white Samurai creature token with vigilance.\n[−2]: Exile target tapped creature. You gain 2 life.";
    const LEYLINE_OF_ANTICIPATION: &str = "If this card is in your opening hand, you may begin the game with it on the battlefield.\nYou may cast spells as though they had flash.";
    const HEROIC_REINFORCEMENTS: &str = "Create two 1/1 white Soldier creature tokens. Until end of turn, creatures you control get +1/+1 and gain haste. (They can attack and {T} this turn.)";
    const GOBLIN_WAR_PARTY: &str = "Choose one —\n• Create three 1/1 red Goblin creature tokens.\n• Creatures you control get +1/+1 and gain haste until end of turn.\nEntwine {2}{R} (Choose both if you pay the entwine cost.)";
    const MONSTROUS_RAGE: &str = "Target creature gets +2/+0 until end of turn. Create a Monster Role token attached to it. (If you control another Role on it, put that one into the graveyard. Enchanted creature gets +1/+1 and has trample.)";
    const AFFLICT: &str = "Target creature gets -1/-1 until end of turn.\nDraw a card.";
    const MOMENT_OF_TRIUMPH: &str =
        "Target creature gets +2/+2 until end of turn. You gain 2 life.";
    const GERRARDS_COMMAND: &str = "Untap target creature. It gets +3/+3 until end of turn.";
    const STABBING_PAIN: &str = "Target creature gets -1/-1 until end of turn. Tap that creature.";
    const ECHOING_COURAGE: &str = "Target creature and all other creatures with the same name as that creature get +2/+2 until end of turn.";
    const MONSTROUS_STEP: &str = "Target creature gets +7/+7 until end of turn. Up to one other target creature blocks it this turn if able.\nCycling {2} ({2}, Discard this card: Draw a card.)";
    const GIVE_NO_GROUND: &str = "Target creature gets +2/+6 until end of turn and can block any number of creatures this turn.";
    const EMERGENT_GROWTH: &str =
        "Target creature gets +5/+5 until end of turn and must be blocked this turn if able.";
    const INVIGORATED_RAMPAGE: &str = "Choose one —\n• Target creature gets +4/+0 and gains trample until end of turn.\n• Two target creatures each get +2/+0 and gain trample until end of turn.";
    const PYRIC_SALAMANDER: &str = "{R}: This creature gets +1/+0 until end of turn. Sacrifice this creature at the beginning of the next end step.";
    const VECTIS_AGENTS: &str =
        "{U}{B}: This creature gets -2/-0 until end of turn and can't be blocked this turn.";
    const MOBILE_FORT: &str = "Defender (This creature can't attack.)\n{3}: This creature gets +3/-1 until end of turn and can attack this turn as though it didn't have defender. Activate only once each turn.";
    const DRAGON_MASK: &str = "{3}, {T}: Target creature you control gets +2/+2 until end of turn. Return it to its owner's hand at the beginning of the next end step. (Return it only if it's on the battlefield.)";

    fn mana(generic: u32, shards: Vec<ManaCostShard>) -> ManaCost {
        ManaCost::Cost { shards, generic }
    }

    /// P0 at its precombat main with three of each basic land and a Bear on each side.
    fn trick_scenario() -> GameScenario {
        let mut s = GameScenario::new_n_player(2, 42);
        s.at_phase(Phase::PreCombatMain);
        for color in [
            ManaColor::White,
            ManaColor::Blue,
            ManaColor::Black,
            ManaColor::Red,
            ManaColor::Green,
        ] {
            for _ in 0..3 {
                s.add_basic_land(P0, color);
            }
        }
        s.add_creature(P0, "Bear", 2, 2);
        s.add_creature(P1, "Bear", 2, 2);
        s
    }

    fn add_spell(
        s: &mut GameScenario,
        name: &str,
        is_instant: bool,
        oracle_text: &str,
        cost: ManaCost,
    ) -> ObjectId {
        s.add_spell_to_hand_from_oracle(P0, name, is_instant, oracle_text)
            .with_mana_cost(cost)
            .id()
    }

    fn add_overrun(s: &mut GameScenario) -> ObjectId {
        add_spell(
            s,
            "Overrun",
            false,
            OVERRUN,
            mana(2, vec![Green, Green, Green]),
        )
    }

    fn add_assault(s: &mut GameScenario) -> ObjectId {
        add_spell(
            s,
            "Coordinated Assault",
            true,
            COORDINATED_ASSAULT,
            mana(0, vec![ManaCostShard::Red]),
        )
    }

    fn add_leyline(s: &mut GameScenario, controller: PlayerId) {
        s.add_enchantment_from_oracle(
            controller,
            "Leyline of Anticipation",
            LEYLINE_OF_ANTICIPATION,
        );
    }

    /// Turn 5, so the turn-phase activation is 1.0, and a layer pass, which refreshes the
    /// static-mode presence index the timing authorities read.
    fn settle(runner: &mut GameRunner) {
        let state = runner.state_mut();
        state.turn_number = 5;
        evaluate_layers(state);
    }

    /// As `granted_loyalty_ability_timing.rs` builds her: she has no planeswalker subtype, and
    /// "entered this turn" reads `entered_battlefield_turn`.
    fn set_emperor_entered(runner: &mut GameRunner, emperor: ObjectId, entered_this_turn: bool) {
        let state = runner.state_mut();
        let turn = state.turn_number;
        let obj = state.objects.get_mut(&emperor).unwrap();
        obj.card_types.subtypes.clear();
        obj.base_card_types = obj.card_types.clone();
        obj.entered_battlefield_turn = Some(if entered_this_turn { turn } else { turn - 1 });
    }

    fn loyalty_index(state: &GameState, id: ObjectId, amount: i32) -> usize {
        state.objects[&id]
            .abilities
            .iter()
            .position(|a| matches!(a.cost, Some(AbilityCost::Loyalty { amount: n }) if n == amount))
            .expect("the loyalty ability is printed")
    }

    /// The last ability at this loyalty cost: Elspeth's second [+1], or a granted one, which
    /// follows the printed abilities.
    fn last_loyalty_index(state: &GameState, id: ObjectId, amount: i32) -> usize {
        state.objects[&id]
            .abilities
            .iter()
            .rposition(
                |a| matches!(a.cost, Some(AbilityCost::Loyalty { amount: n }) if n == amount),
            )
            .expect("the loyalty ability is on the permanent")
    }

    /// The printed index of the card's last activated ability: its only one, or the one after
    /// its mana abilities.
    fn last_activated_index(state: &GameState, id: ObjectId) -> usize {
        state.objects[&id]
            .abilities
            .iter()
            .rposition(|a| a.kind == AbilityKind::Activated)
            .expect("the card prints an activated ability")
    }

    /// The engine's own candidate for casting `id`. A cast it does not offer is a reach failure.
    fn offered_cast(state: &GameState, id: ObjectId) -> CandidateAction {
        build_decision_context(state)
            .candidates
            .into_iter()
            .find(
                |c| matches!(c.action, GameAction::CastSpell { object_id, .. } if object_id == id),
            )
            .unwrap_or_else(|| panic!("reach: {}'s cast must be offered", state.objects[&id].name))
    }

    /// The engine's own candidate for activating `index` of `source`.
    fn offered_activation(state: &GameState, source: ObjectId, index: usize) -> CandidateAction {
        build_decision_context(state)
            .candidates
            .into_iter()
            .find(|c| {
                matches!(
                    c.action,
                    GameAction::ActivateAbility { source_id, ability_index, .. }
                        if source_id == source && ability_index == index
                )
            })
            .unwrap_or_else(|| {
                panic!(
                    "reach: {}'s ability {index} must be offered",
                    state.objects[&source].name
                )
            })
    }

    fn cast_delta(state: &GameState, id: ObjectId) -> f64 {
        timing_delta(state, &offered_cast(state, id))
    }

    fn activation_delta(state: &GameState, source: ObjectId, index: usize) -> f64 {
        timing_delta(state, &offered_activation(state, source, index))
    }

    /// CR 505.1a + CR 307.1 + CR 307.5: a sorcery's cast (Overrun, Overcome, Burst of Speed, Arm
    /// the Cathars), a loyalty ability (CR 606.3: Garruk's −4) and an "activate only as a
    /// sorcery" ability (CR 602.5d: Rockface Village, Brave-Kin Duo) have no later window before
    /// this turn's combat, and their until-end-of-turn payload lasts through it (CR 611.2a +
    /// CR 514.2), so timing prices them neutral in the precombat main, while the instants and the
    /// unrestricted Shivan Dragon on the same board keep the trick penalty. Deafening Clarion's
    /// cast reads as Sweltering Suns, which has only its damage clause. In a postcombat main the
    /// turn's combat is behind every one of them (CR 505.1a), so the penalty stands.
    #[test]
    fn sorcery_confined_trick_is_neutral_in_its_own_precombat_main() {
        let mut s = trick_scenario();
        let overrun = add_overrun(&mut s);
        let overcome = add_spell(
            &mut s,
            "Overcome",
            false,
            OVERCOME,
            mana(3, vec![Green, Green]),
        );
        let burst = add_spell(
            &mut s,
            "Burst of Speed",
            false,
            BURST_OF_SPEED,
            mana(0, vec![Red]),
        );
        let arm = add_spell(
            &mut s,
            "Arm the Cathars",
            false,
            ARM_THE_CATHARS,
            mana(1, vec![White, White]),
        );
        let clarion = add_spell(
            &mut s,
            "Deafening Clarion",
            false,
            DEAFENING_CLARION,
            mana(1, vec![Red, White]),
        );
        let suns = add_spell(
            &mut s,
            "Sweltering Suns",
            false,
            SWELTERING_SUNS,
            mana(1, vec![Red, Red]),
        );
        let assault = add_assault(&mut s);
        let giant_growth = add_spell(
            &mut s,
            "Giant Growth",
            true,
            GIANT_GROWTH,
            mana(0, vec![Green]),
        );
        // Printed loyalty 3; 4 is the first board that can pay the −4.
        let garruk = s
            .add_planeswalker_from_oracle(P0, "Garruk Wildspeaker", "Garruk", 4, GARRUK_WILDSPEAKER)
            .id();
        let brave_kin = s
            .add_creature_from_oracle(P0, "Brave-Kin Duo", 1, 1, BRAVE_KIN_DUO)
            .with_mana_cost(mana(0, vec![White]))
            .with_subtypes(vec!["Rabbit", "Mouse"])
            .id();
        let rockface = s
            .add_land_from_oracle(P0, "Rockface Village", ROCKFACE_VILLAGE)
            .id();
        let shivan = s
            .add_creature_from_oracle(P0, "Shivan Dragon", 5, 5, SHIVAN_DRAGON)
            .with_mana_cost(mana(4, vec![Red, Red]))
            .id();
        let wellwisher = s
            .add_creature_from_oracle(P0, "Wellwisher", 1, 1, WELLWISHER)
            .with_mana_cost(mana(1, vec![Green]))
            .with_subtypes(vec!["Elf"])
            .id();
        let mut runner = s.build();
        settle(&mut runner);
        let state = runner.state();
        assert!(
            matches!(
                *state.objects[&overrun].abilities[0].effect,
                Effect::GenericEffect {
                    duration: Some(Duration::UntilEndOfTurn),
                    ..
                }
            ),
            "premise: Overrun parses as an until-end-of-turn GenericEffect"
        );
        let minus_four = loyalty_index(state, garruk, -4);
        let brave_kin_ix = last_activated_index(state, brave_kin);
        let rockface_ix = last_activated_index(state, rockface);
        let shivan_ix = last_activated_index(state, shivan);
        let wellwisher_ix = last_activated_index(state, wellwisher);

        let d_wellwisher = activation_delta(state, wellwisher, wellwisher_ix);
        assert!(
            cast_delta(state, assault) < -1.5 && cast_delta(state, giant_growth) < -1.5,
            "reach: the instants keep the trick penalty on this board"
        );
        assert!(
            activation_delta(state, shivan, shivan_ix) < d_wellwisher - 1.5,
            "reach: the activation path fires on this board"
        );

        for (name, id) in [
            ("Overrun", overrun),
            ("Overcome", overcome),
            ("Burst of Speed", burst),
            ("Arm the Cathars", arm),
        ] {
            assert_eq!(cast_delta(state, id), 0.0, "{name} is neutral");
        }
        assert_eq!(
            activation_delta(state, garruk, minus_four),
            0.0,
            "Garruk's −4 is neutral"
        );
        assert_eq!(
            activation_delta(state, rockface, rockface_ix),
            0.0,
            "Rockface Village's ability is neutral"
        );
        assert!(
            (activation_delta(state, brave_kin, brave_kin_ix) - d_wellwisher).abs() < 1e-9,
            "Brave-Kin Duo's activation prices as Wellwisher's {d_wellwisher}"
        );
        assert!(
            (cast_delta(state, clarion) - cast_delta(state, suns)).abs() < 1e-9,
            "Deafening Clarion's cast prices as Sweltering Suns'"
        );

        // A stale candidate reads the object the cast authority falls back to, in hand.
        let stale = CandidateAction {
            action: GameAction::CastSpell {
                object_id: ObjectId(u64::MAX),
                card_id: state.objects[&overrun].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Spell),
        };
        assert_eq!(
            timing_delta(state, &stale),
            0.0,
            "the subject is the cast authority's object, not the candidate's id"
        );

        let mut postcombat = state.clone();
        postcombat.phase = Phase::PostCombatMain;
        let state = &postcombat;
        let d_giant_growth = cast_delta(state, giant_growth);
        assert!(d_giant_growth < -1.5, "reach, got {d_giant_growth}");
        for (name, delta) in [
            ("Overrun", cast_delta(state, overrun)),
            ("Arm the Cathars", cast_delta(state, arm)),
            ("Garruk's −4", activation_delta(state, garruk, minus_four)),
            (
                "Rockface Village",
                activation_delta(state, rockface, rockface_ix),
            ),
        ] {
            assert!(
                (delta - d_giant_growth).abs() < 1e-9,
                "{name} {delta} must price as Giant Growth {d_giant_growth} postcombat"
            );
        }
    }

    /// CR 601.3b + CR 702.8a + CR 304.5: the engine's authority decides, not the card type. With
    /// its controller's Leyline of Anticipation, Overrun can wait for combat and prices as
    /// Coordinated Assault; an opponent's Leyline opens nothing for P0. The Wandering Emperor's
    /// counter keeps her +1 neutral in both rows: the turn she entered, the permission's window,
    /// and a later turn.
    #[test]
    fn a_timing_permission_keeps_a_sorcery_speed_trick_priced() {
        for (leyline_controller, confined) in [(P0, false), (P1, true)] {
            let mut s = trick_scenario();
            let overrun = add_overrun(&mut s);
            let assault = add_assault(&mut s);
            add_leyline(&mut s, leyline_controller);
            let mut runner = s.build();
            settle(&mut runner);
            let state = runner.state();
            assert_eq!(
                spell_confined_to_sorcery_timing(state, P0, overrun),
                confined,
                "premise: the query, {leyline_controller:?}'s Leyline"
            );
            let (d_overrun, d_assault) = (cast_delta(state, overrun), cast_delta(state, assault));
            assert!(d_assault < -1.5, "reach: the instant is priced");
            if confined {
                assert_eq!(d_overrun, 0.0, "an opponent's Leyline opens nothing for P0");
            } else {
                assert!(
                    (d_overrun - d_assault).abs() < 1e-9,
                    "Overrun {d_overrun} under its Leyline must price as Assault {d_assault}"
                );
            }
        }

        for (entered_this_turn, confined) in [(true, false), (false, true)] {
            let mut s = trick_scenario();
            let emperor = s
                .add_planeswalker_from_oracle(
                    P0,
                    "The Wandering Emperor",
                    "",
                    3,
                    THE_WANDERING_EMPEROR,
                )
                .id();
            let shivan = s
                .add_creature_from_oracle(P0, "Shivan Dragon", 5, 5, SHIVAN_DRAGON)
                .with_mana_cost(mana(4, vec![ManaCostShard::Red, ManaCostShard::Red]))
                .id();
            let mut runner = s.build();
            settle(&mut runner);
            set_emperor_entered(&mut runner, emperor, entered_this_turn);
            settle(&mut runner);
            let state = runner.state();
            let plus_one = loyalty_index(state, emperor, 1);
            assert_eq!(
                ability_confined_to_sorcery_timing(state, P0, emperor, plus_one),
                confined,
                "premise: the query, entered this turn: {entered_this_turn}"
            );
            let d_shivan = activation_delta(state, shivan, last_activated_index(state, shivan));
            assert!(
                d_shivan < -1.5,
                "reach: Shivan Dragon is priced, {d_shivan}"
            );
            assert_eq!(
                activation_delta(state, emperor, plus_one),
                0.0,
                "her counter stays, entered this turn: {entered_this_turn}"
            );
        }
    }

    /// Own-turn sorcery `name`, cast in `phase` with no modes chosen: its `[0]`, `[1]` and
    /// `[0, 1]` deltas at the mode prompt. The prompt and all three candidates are unconditional.
    fn mode_deltas(
        phase: Phase,
        leyline: bool,
        name: &str,
        oracle_text: &str,
        cost: ManaCost,
    ) -> [f64; 3] {
        let mut s = trick_scenario();
        let spell = add_spell(&mut s, name, false, oracle_text, cost);
        if leyline {
            add_leyline(&mut s, P0);
        }
        let mut runner = s.build();
        runner.state_mut().phase = phase;
        settle(&mut runner);
        let card_id = runner.state().objects[&spell].card_id;
        runner
            .act(GameAction::CastSpell {
                object_id: spell,
                card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            })
            .expect("reach: the cast begins");
        let state = runner.state();
        let WaitingFor::ModeChoice {
            player,
            pending_cast,
            ..
        } = &state.waiting_for
        else {
            panic!("reach: expected the mode prompt: {:?}", state.waiting_for);
        };
        assert_eq!(*player, P0);
        assert_eq!(pending_cast.object_id, spell);
        assert_eq!(
            spell_confined_to_sorcery_timing(state, P0, spell),
            !leyline,
            "premise: the engine query, read mid-cast"
        );

        let candidates = build_decision_context(state).candidates;
        [vec![0], vec![1], vec![0, 1]].map(|indices| {
            let candidate = candidates
                .iter()
                .find(|c| {
                    c.action
                        == GameAction::SelectModes {
                            indices: indices.clone(),
                        }
                })
                .unwrap_or_else(|| panic!("reach: SelectModes {indices:?} must be offered"));
            timing_delta(state, candidate)
        })
    }

    fn clarion_mode_deltas(phase: Phase, leyline: bool) -> [f64; 3] {
        let cost = mana(1, vec![Red, White]);
        mode_deltas(phase, leyline, "Deafening Clarion", DEAFENING_CLARION, cost)
    }

    /// CR 601.2b + CR 700.2a: a spell's modes are chosen while it is being cast, so the mode
    /// prompt reads the pending cast's object. Deafening Clarion's lifelink mode (CR 611.2a +
    /// CR 514.2) has its last window in the precombat main and reads as its damage mode; a
    /// postcombat main keeps the penalty. The Leyline run reads the engine query mid-cast, and
    /// there a selection with a lasting mode is neutral.
    #[test]
    fn mode_prompt_of_a_sorcery_confined_spell_prices_its_pump_mode_neutral() {
        let [damage, lifelink, _] = clarion_mode_deltas(Phase::PostCombatMain, false);
        assert!(
            lifelink < damage - 1.5,
            "reach: the trick term fires on this path, {lifelink} vs {damage}"
        );

        let [damage, lifelink, both] = clarion_mode_deltas(Phase::PreCombatMain, false);
        assert_eq!(damage, 0.0, "the damage mode carries no timing term");
        assert_eq!(lifelink, 0.0, "the lifelink mode is in its last window");
        assert_eq!(both, 0.0, "both modes together are in their last window");

        let [damage, _, both] = clarion_mode_deltas(Phase::PreCombatMain, true);
        assert_eq!(damage, 0.0, "the damage mode carries no timing term");
        assert_eq!(both, 0.0, "the damage in both modes lands in any phase");
    }

    /// CR 700.2a: only the chosen modes are read at the prompt. A selection with a lasting mode
    /// is neutral out of combat (CR 611.2a: the tokens stay), the pump mode alone keeps the
    /// price, and entwine's `[0, 1]` (CR 702.42a) reads as any other pair.
    #[test]
    fn mode_prompt_prices_a_selection_by_its_own_modes() {
        let phase = Phase::PostCombatMain;
        for (name, [lasting, pump, both]) in [
            ("Deafening Clarion", clarion_mode_deltas(phase, false)),
            (
                "Goblin War Party",
                mode_deltas(
                    phase,
                    false,
                    "Goblin War Party",
                    GOBLIN_WAR_PARTY,
                    mana(3, vec![Red]),
                ),
            ),
        ] {
            assert_eq!(lasting, 0.0, "{name}: the lasting mode carries no price");
            assert!(pump < -1.5, "{name}: the pump mode is priced, {pump}");
            assert_eq!(both, 0.0, "{name}: both modes keep the lasting value");
        }
    }

    /// CR 611.2a + CR 514.2: the trick price needs combat to be the candidate's whole value. A
    /// counter, tokens, a card, life, a damage mode or a Role lands outside combat, so those
    /// candidates take no penalty there, while a pump with only riders does: an untap or a tap,
    /// a group pump, a forced block, an attack or block static, or a delayed removal of what was
    /// pumped. In combat the payload still earns the window (combat is priced by policy, so only
    /// the sign is the card's).
    #[test]
    fn trick_price_needs_combat_to_be_the_whole_value() {
        let mut s = trick_scenario();
        let reinforcements = add_spell(
            &mut s,
            "Heroic Reinforcements",
            false,
            HEROIC_REINFORCEMENTS,
            mana(2, vec![Red, White]),
        );
        let war_party = add_spell(
            &mut s,
            "Goblin War Party",
            false,
            GOBLIN_WAR_PARTY,
            mana(3, vec![Red]),
        );
        let clarion = add_spell(
            &mut s,
            "Deafening Clarion",
            false,
            DEAFENING_CLARION,
            mana(1, vec![Red, White]),
        );
        let suns = add_spell(
            &mut s,
            "Sweltering Suns",
            false,
            SWELTERING_SUNS,
            mana(1, vec![Red, Red]),
        );
        let rage = add_spell(
            &mut s,
            "Monstrous Rage",
            true,
            MONSTROUS_RAGE,
            mana(0, vec![Red]),
        );
        let triumph = add_spell(
            &mut s,
            "Moment of Triumph",
            true,
            MOMENT_OF_TRIUMPH,
            mana(0, vec![White]),
        );
        let afflict = add_spell(&mut s, "Afflict", true, AFFLICT, mana(2, vec![Black]));
        let assault = add_assault(&mut s);
        let giant_growth = add_spell(
            &mut s,
            "Giant Growth",
            true,
            GIANT_GROWTH,
            mana(0, vec![Green]),
        );
        let riders = [
            add_spell(
                &mut s,
                "Gerrard's Command",
                true,
                GERRARDS_COMMAND,
                mana(0, vec![Green, White]),
            ),
            add_spell(
                &mut s,
                "Echoing Courage",
                true,
                ECHOING_COURAGE,
                mana(1, vec![Green]),
            ),
            add_spell(
                &mut s,
                "Stabbing Pain",
                true,
                STABBING_PAIN,
                mana(0, vec![Black]),
            ),
            add_spell(
                &mut s,
                "Monstrous Step",
                false,
                MONSTROUS_STEP,
                mana(4, vec![Green]),
            ),
            add_spell(
                &mut s,
                "Give No Ground",
                true,
                GIVE_NO_GROUND,
                mana(3, vec![White]),
            ),
            add_spell(
                &mut s,
                "Emergent Growth",
                false,
                EMERGENT_GROWTH,
                mana(3, vec![Green]),
            ),
            add_spell(
                &mut s,
                "Invigorated Rampage",
                true,
                INVIGORATED_RAMPAGE,
                mana(1, vec![Red]),
            ),
        ];
        let emperor = s
            .add_planeswalker_from_oracle(P0, "The Wandering Emperor", "", 3, THE_WANDERING_EMPEROR)
            .id();
        let salamander = s
            .add_creature_from_oracle(P0, "Pyric Salamander", 1, 1, PYRIC_SALAMANDER)
            .with_mana_cost(mana(1, vec![Red]))
            .id();
        let vectis = s
            .add_creature_from_oracle(P0, "Vectis Agents", 4, 3, VECTIS_AGENTS)
            .with_mana_cost(mana(3, vec![Blue, Black]))
            .id();
        let fort = s
            .add_creature_from_oracle(P0, "Mobile Fort", 0, 6, MOBILE_FORT)
            .with_mana_cost(mana(4, vec![]))
            .id();
        let mask = s
            .add_artifact_from_oracle(P0, "Dragon Mask", DRAGON_MASK)
            .with_mana_cost(mana(3, vec![]))
            .id();
        let mut runner = s.build();
        runner.state_mut().phase = Phase::PostCombatMain;
        settle(&mut runner);
        set_emperor_entered(&mut runner, emperor, false);
        settle(&mut runner);
        let state = runner.state();

        let d_giant_growth = cast_delta(state, giant_growth);
        assert!(d_giant_growth < -1.5, "reach, got {d_giant_growth}");
        let d_assault = cast_delta(state, assault);
        assert!(d_assault < -1.5, "reach, got {d_assault}");

        for (name, delta) in [
            ("Heroic Reinforcements", cast_delta(state, reinforcements)),
            ("Goblin War Party", cast_delta(state, war_party)),
            ("Monstrous Rage", cast_delta(state, rage)),
            ("Moment of Triumph", cast_delta(state, triumph)),
            (
                "The Wandering Emperor's +1",
                activation_delta(state, emperor, loyalty_index(state, emperor, 1)),
            ),
        ] {
            assert_eq!(delta, 0.0, "{name}'s lasting value takes no penalty");
        }
        let (d_clarion, d_suns) = (cast_delta(state, clarion), cast_delta(state, suns));
        assert!(
            (d_clarion - d_suns).abs() < 1e-9,
            "Deafening Clarion {d_clarion} prices as Sweltering Suns {d_suns}"
        );
        let d_afflict = cast_delta(state, afflict);
        assert!(
            (d_afflict - 0.15).abs() < 1e-9,
            "Afflict keeps only the postcombat draw bonus, got {d_afflict}"
        );

        for rider in riders {
            let delta = cast_delta(state, rider);
            assert!(
                (delta - d_giant_growth).abs() < 1e-9,
                "{} {delta} must price as Giant Growth {d_giant_growth}",
                state.objects[&rider].name
            );
        }
        for id in [salamander, vectis, fort, mask] {
            let delta = activation_delta(state, id, last_activated_index(state, id));
            assert!(
                delta < -1.5,
                "{} is priced, got {delta}",
                state.objects[&id].name
            );
        }

        // The payload still earns the window, and the rest does not cost it.
        let mut state = d1_board(Phase::DeclareAttackers, P0);
        state.combat = Some(engine::game::combat::CombatState::default());
        let growth = oracle_instant(&mut state, P0, "Giant Growth", GIANT_GROWTH);
        let rage = oracle_instant(&mut state, P0, "Monstrous Rage", MONSTROUS_RAGE);
        let afflict = oracle_instant(&mut state, P0, "Afflict", AFFLICT);
        let d_growth = timing_delta(&state, &cast_candidate(&state, growth));
        assert!(d_growth > 0.0, "reach: the window pays, got {d_growth}");
        for (name, id) in [("Monstrous Rage", rage), ("Afflict", afflict)] {
            let delta = timing_delta(&state, &cast_candidate(&state, id));
            assert!(
                (delta - d_growth).abs() < 1e-9,
                "{name} {delta} must keep Giant Growth's window {d_growth}"
            );
        }

        let mut state = d1_board(Phase::End, P0);
        let growth = oracle_instant(&mut state, P0, "Giant Growth", GIANT_GROWTH);
        let rage = oracle_instant(&mut state, P0, "Monstrous Rage", MONSTROUS_RAGE);
        let d_growth = timing_delta(&state, &cast_candidate(&state, growth));
        assert!(d_growth < -1.5, "reach, got {d_growth}");
        assert_eq!(
            timing_delta(&state, &cast_candidate(&state, rage)),
            0.0,
            "the Role outlasts the End step"
        );
    }

    /// CR 606.4 + CR 606.3: a positive loyalty cost keeps its counters whatever the phase, and a
    /// permanent's one loyalty activation of the turn is not banked by passing, so combat is not
    /// the activation's whole value. A negative cost pays counters out for the pump alone. The
    /// effect reading is `Whole` on every row, so the cost is the whole difference; a cost read
    /// through the printed abilities would miss Rowan's Talent's grant.
    #[test]
    fn a_positive_loyalty_cost_is_value_outside_combat() {
        let mut s = trick_scenario();
        let elspeth = s
            .add_planeswalker_from_oracle(
                P0,
                "Elspeth, Knight-Errant",
                "Elspeth",
                4,
                ELSPETH_KNIGHT_ERRANT,
            )
            .id();
        let sorin = s
            .add_planeswalker_from_oracle(P0, "Sorin, Vampire Lord", "Sorin", 4, SORIN_VAMPIRE_LORD)
            .id();
        let nissa = s
            .add_planeswalker_from_oracle(P0, "Nissa, Genesis Mage", "Nissa", 5, NISSA_GENESIS_MAGE)
            .id();
        let garruk = s
            .add_planeswalker_from_oracle(P0, "Garruk Wildspeaker", "Garruk", 4, GARRUK_WILDSPEAKER)
            .id();
        let talent = s
            .add_enchantment_from_oracle(P0, "Rowan's Talent", ROWANS_TALENT)
            .with_subtypes(vec!["Aura"])
            .id();
        let mut runner = s.build();
        runner.state_mut().phase = Phase::PostCombatMain;
        engine::game::effects::attach::attach_to(runner.state_mut(), talent, garruk);
        settle(&mut runner);
        let state = runner.state();

        let elspeth_pump = last_loyalty_index(state, elspeth, 1);
        let granted = last_loyalty_index(state, garruk, 1);
        assert!(
            granted >= GARRUK_WILDSPEAKER.lines().count(),
            "reach: Rowan's Talent's [+1] follows Garruk's printed abilities, got {granted}"
        );
        let sorin_pump = loyalty_index(state, sorin, 1);
        let nissa_pump = loyalty_index(state, nissa, -3);
        let garruk_pump = loyalty_index(state, garruk, -4);
        for (name, source, index) in [
            ("Elspeth's +1", elspeth, elspeth_pump),
            ("Sorin's +1", sorin, sorin_pump),
            ("Rowan's Talent's +1", garruk, granted),
            ("Nissa's −3", nissa, nissa_pump),
            ("Garruk's −4", garruk, garruk_pump),
        ] {
            let walk = collect_definition_effects_with(
                &state.objects[&source].abilities[index],
                ModeWalk::RootOnly,
            );
            assert_eq!(
                CombatBinding::of_resolution(&walk),
                CombatBinding::Whole,
                "premise: {name}'s effects read as a whole trick"
            );
        }

        for (name, delta) in [
            (
                "Elspeth's +1",
                activation_delta(state, elspeth, elspeth_pump),
            ),
            ("Sorin's +1", activation_delta(state, sorin, sorin_pump)),
            (
                "Rowan's Talent's +1",
                activation_delta(state, garruk, granted),
            ),
        ] {
            assert_eq!(delta, 0.0, "{name} keeps its counter out of combat");
        }
        for (name, delta) in [
            ("Nissa's −3", activation_delta(state, nissa, nissa_pump)),
            ("Garruk's −4", activation_delta(state, garruk, garruk_pump)),
        ] {
            assert!(delta < -1.5, "{name} is priced, got {delta}");
        }
    }
}

#[cfg(test)]
mod cast_prohibition_tests {
    use super::*;
    use crate::config::AiConfig;
    use crate::context::AiContext;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::scenario::{GameScenario, P0, P1};
    use engine::types::game_state::{CastPaymentMode, GameState, WaitingFor};
    use engine::types::identifiers::ObjectId;
    use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};

    const SILENCE_ORACLE: &str = "Your opponents can't cast spells this turn.";
    const CHANT_ORACLE: &str = "Kicker {W}\nTarget player can't cast spells this turn.\nIf this spell was kicked, creatures can't attack this turn.";
    const ABEYANCE_ORACLE: &str = "Until end of turn, target player can't cast instant or sorcery spells, and that player can't activate abilities that aren't mana abilities.\nDraw a card.";

    fn white(generic: u32) -> ManaCost {
        ManaCost::Cost {
            shards: vec![ManaCostShard::White],
            generic,
        }
    }

    /// The AI's precombat main with `lands` Plains, `spell` in hand, and
    /// optionally a cheap follow-up in hand or a non-sick creature.
    fn prohibition_board(
        name: &str,
        oracle: &str,
        lands: usize,
        follow_up: bool,
        attacker: bool,
    ) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..lands {
            scenario.add_basic_land(P0, ManaColor::White);
        }
        let id = scenario
            .add_spell_to_hand_from_oracle(P0, name, true, oracle)
            .with_mana_cost(white(0))
            .id();
        if follow_up {
            scenario
                .add_spell_to_hand_from_oracle(P0, "Cantrip", false, "Draw a card.")
                .with_mana_cost(ManaCost::Cost {
                    shards: Vec::new(),
                    generic: 1,
                });
        }
        if attacker {
            scenario.add_creature(P0, "Ready Bear", 2, 2);
        }
        scenario.add_creature(P1, "Their Bear", 2, 2);
        (scenario.build().state().clone(), id)
    }

    fn verdict(state: &GameState, spell: ObjectId) -> PolicyVerdict {
        let config = AiConfig::default();
        verdict_in(state, spell, &AiContext::empty(&config.weights))
    }

    fn verdict_in(state: &GameState, spell: ObjectId, context: &AiContext) -> PolicyVerdict {
        verdict_for(state, spell, context, P0)
    }

    fn verdict_for(
        state: &GameState,
        spell: ObjectId,
        context: &AiContext,
        player: engine::types::player::PlayerId,
    ) -> PolicyVerdict {
        verdict_among(state, spell, context, player, 0)
    }

    /// [`verdict_for`] in a decision of `offers` copies of the cast.
    fn verdict_among(
        state: &GameState,
        spell: ObjectId,
        context: &AiContext,
        player: engine::types::player::PlayerId,
        offers: usize,
    ) -> PolicyVerdict {
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: spell,
                card_id: state.objects[&spell].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(player), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority { player },
            candidates: vec![candidate.clone(); offers],
        };
        let config = AiConfig::default();
        EffectTimingPolicy.verdict(&PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: player,
            config: &config,
            context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    fn kind(verdict: &PolicyVerdict) -> &'static str {
        match verdict {
            PolicyVerdict::Reject { reason } | PolicyVerdict::Score { reason, .. } => reason.kind,
        }
    }

    /// The follow-up scans are bounded: a decision with more offers than a
    /// per-offer scan weighs, a verdict out of time, or more hand, castable
    /// and battlefield objects than the scan cap leaves the prohibition
    /// unassessed instead of scanning on.
    #[test]
    fn a_crowded_or_late_prohibition_is_left_unassessed() {
        let config = AiConfig::default();
        let context = AiContext::empty(&config.weights);
        let (state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        assert_eq!(
            kind(&verdict_among(&state, silence, &context, P0, 256)),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            kind(&verdict_among(&state, silence, &context, P0, 257)),
            "cast_prohibition_unassessed"
        );
        let mut late = AiContext::empty(&config.weights);
        late.deadline = engine::util::Deadline::after(0);
        assert_eq!(
            kind(&verdict_in(&state, silence, &late)),
            "cast_prohibition_unassessed"
        );

        // Silence, `lands` lands in hand, and one Plains: 126 lands fill the
        // 128-object scan; one more runs past it.
        let crowded_hand = |lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            for _ in 0..lands {
                scenario.add_land_to_hand(P0, "Plains");
            }
            let state = scenario.build().state().clone();
            kind(&verdict(&state, silence))
        };
        assert_eq!(crowded_hand(126), "cast_prohibition_empty_turn");
        assert_eq!(crowded_hand(127), "cast_prohibition_unassessed");
    }

    /// Reach guard: the parsed cards fall in or out of the class card-locally.
    #[test]
    fn cast_prohibitions_are_recognised_from_their_parsed_text() {
        let (state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        assert!(is_cast_prohibition_only(&state.objects[&silence]));
        let (state, chant) = prohibition_board("Orim's Chant", CHANT_ORACLE, 1, false, false);
        assert!(
            is_cast_prohibition_only(&state.objects[&chant]),
            "the kicked attack ban is an optional rider, not another payload"
        );
        let (state, abeyance) = prohibition_board("Abeyance", ABEYANCE_ORACLE, 1, false, false);
        assert!(
            !is_cast_prohibition_only(&state.objects[&abeyance]),
            "a cantrip prohibition draws a card, so it is never a blank"
        );
    }

    #[test]
    fn cast_prohibition_into_an_empty_own_turn_is_rejected() {
        for (name, oracle) in [("Silence", SILENCE_ORACLE), ("Orim's Chant", CHANT_ORACLE)] {
            let (state, spell) = prohibition_board(name, oracle, 1, false, false);
            let idle = verdict(&state, spell);
            assert!(
                matches!(idle, PolicyVerdict::Reject { .. }),
                "{name}: {idle:?}"
            );
            assert_eq!(kind(&idle), "cast_prohibition_empty_turn");
        }
    }

    #[test]
    fn cast_prohibition_with_a_follow_up_or_attack_is_kept() {
        let (state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 2, true, false);
        assert_eq!(kind(&verdict(&state, spell)), "cast_prohibition_follow_up");
        let (state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 1, true, false);
        assert_eq!(
            kind(&verdict(&state, spell)),
            "cast_prohibition_empty_turn",
            "a follow-up the AI cannot pay for after the prohibition is no follow-up"
        );
        let (state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, true);
        assert_eq!(
            kind(&verdict(&state, spell)),
            "cast_prohibition_covers_attack"
        );
    }

    /// A two-mana commander the AI owns in the command zone, cast `casts`
    /// times from there before.
    fn add_commander(state: &mut GameState, casts: u32) -> ObjectId {
        let id = engine::game::zones::create_object(
            state,
            engine::types::identifiers::CardId(state.next_object_id),
            P0,
            "Commander".to_string(),
            engine::types::zones::Zone::Command,
        );
        let object = state.objects.get_mut(&id).unwrap();
        object.card_types.core_types.push(CoreType::Creature);
        object.mana_cost = ManaCost::Cost {
            shards: Vec::new(),
            generic: 2,
        };
        object.is_commander = true;
        if casts > 0 {
            state.commander_cast_count.insert(id, casts);
        }
        id
    }

    /// A context in which P0 pursues a two-card combo of `piece` and a card
    /// left in its library, won by a line that cast `cast`.
    fn pursuing(state: &mut GameState, piece: &str, cast: &[&str]) -> AiContext {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;
        use std::sync::Arc;

        engine::game::zones::create_object(
            state,
            engine::types::identifiers::CardId(900),
            P0,
            "Other Piece".to_string(),
            Zone::Library,
        );
        crate::test_support::register_deck_lists(state, None);
        let session = AiSession::from_game(state)
            .with_combos(
                P0,
                vec![CatalogCombo {
                    id: "loop".to_string(),
                    cards: vec![piece.to_string(), "Other Piece".to_string()],
                }],
            )
            .with_rehearsals(
                P0,
                [(
                    "loop".to_string(),
                    Rehearsal::Wins {
                        with: Vec::new(),
                        cast: cast.iter().map(|card| card.to_string()).collect(),
                        setup: Vec::new(),
                        makes: Vec::new(),
                        finish: Vec::new(),
                    },
                )],
            );
        let config = AiConfig::default();
        let mut context = AiContext::empty(&config.weights);
        context.pursuit = Arc::new(PursuitView::of(&session, P0));
        context
    }

    /// CR 903.8: a commander the AI can cast from the command zone after the
    /// prohibition is a follow-up only as a card of a live combo it pursues
    /// that the combo's line does not cast; cast alone, or priced out by its
    /// tax, it is not.
    #[test]
    fn affordable_commander_is_a_follow_up_only_for_a_combo() {
        let (mut state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 3, false, false);
        add_commander(&mut state, 0);
        assert_eq!(
            kind(&verdict(&state, spell)),
            "cast_prohibition_empty_turn",
            "a lone commander is no turn worth the prohibition"
        );
        let context = pursuing(&mut state, "Commander", &[]);
        assert_eq!(
            kind(&verdict_in(&state, spell, &context)),
            "cast_prohibition_follow_up",
            "a commander that puts a live combo together"
        );
        let (mut state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 3, false, false);
        add_commander(&mut state, 0);
        let context = pursuing(&mut state, "Commander", &["Commander"]);
        assert_eq!(
            kind(&verdict_in(&state, spell, &context)),
            "cast_prohibition_empty_turn",
            "a commander the combo's line casts is held for the line"
        );
        let (mut state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 3, false, false);
        add_commander(&mut state, 1);
        let context = pursuing(&mut state, "Commander", &[]);
        assert_eq!(
            kind(&verdict_in(&state, spell, &context)),
            "cast_prohibition_empty_turn",
            "{{2}} of tax puts the commander out of reach"
        );
    }

    /// A card in hand that a live combo holds for its line is not cast this
    /// turn on its own, so it is no follow-up for the prohibition.
    #[test]
    fn a_card_held_for_a_combo_line_is_no_follow_up() {
        let (mut state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 2, true, false);
        assert_eq!(
            kind(&verdict(&state, spell)),
            "cast_prohibition_follow_up",
            "reach guard: the cantrip is a follow-up"
        );
        let named = pursuing(&mut state, "Cantrip", &[]);
        assert_eq!(
            kind(&verdict_in(&state, spell, &named)),
            "cast_prohibition_follow_up",
            "a combo card the line does not cast stays a follow-up"
        );
        let (mut state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 2, true, false);
        let held = pursuing(&mut state, "Cantrip", &["Cantrip"]);
        assert_eq!(
            kind(&verdict_in(&state, spell, &held)),
            "cast_prohibition_empty_turn"
        );
    }

    /// Blocking 1: Silence off Plains, Mountain and Ancient Tomb ("{T}: Add
    /// {C}{C}.") leaves three mana for a three-drop; counting the Tomb as one
    /// source would leave two. A two-land board keeps the veto.
    #[test]
    fn multi_mana_land_pays_the_follow_up() {
        let board = |tomb: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            scenario.add_basic_land(P0, ManaColor::Red);
            if tomb {
                scenario.add_land_from_oracle(P0, "Ancient Tomb", "{T}: Add {C}{C}.");
            }
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Three Drop", false, "Draw a card.")
                .with_mana_cost(ManaCost::Cost {
                    shards: Vec::new(),
                    generic: 3,
                });
            scenario.add_creature(P1, "Their Bear", 2, 2);
            (scenario.build().state().clone(), silence)
        };
        let (state, silence) = board(true);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| matches!(
                    action,
                    GameAction::CastSpell { object_id, .. } if *object_id == silence
                ) && score.is_finite()),
            "Silence before the three-drop stays in the scored pool"
        );
        let (state, silence) = board(false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
    }

    #[test]
    fn cast_prohibition_outside_an_idle_own_turn_is_left_alone() {
        let (mut state, spell) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        state.active_player = P1;
        state.priority_player = P0;
        assert_eq!(
            kind(&verdict(&state, spell)),
            "cast_prohibition_live_window"
        );
    }

    #[test]
    fn idle_cast_prohibition_is_dropped_from_the_scored_pool() {
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        let scored = |state: &GameState, spell: ObjectId| {
            crate::search::score_candidates(state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                        && score.is_finite()
                })
        };
        let (state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == silence
                )),
            "reach guard: the engine issues the Silence cast"
        );
        assert!(!scored(&state, silence), "the idle Silence is vetoed");
        let (state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, true);
        assert!(scored(&state, silence), "covering an attack keeps the cast");
    }

    #[test]
    fn cast_prohibition_covers_ongoing_attack_in_combat() {
        use engine::game::combat::AttackTarget;
        use engine::game::scenario_db::GameScenarioDbExt;

        for phase in [Phase::DeclareAttackers, Phase::DeclareBlockers] {
            let (mut state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, true);
            state.phase = phase;
            let attacker_id = *state
                .battlefield
                .iter()
                .find(|id| {
                    state.objects.get(id).is_some_and(|obj| {
                        obj.controller == P0
                            && obj.card_types.core_types.contains(&CoreType::Creature)
                    })
                })
                .expect("attacker creature exists");
            state.objects.get_mut(&attacker_id).unwrap().tapped = true;
            state.combat = Some(engine::game::combat::CombatState {
                attackers: vec![engine::game::combat::AttackerInfo::attacking_player(
                    attacker_id,
                    P1,
                )],
                ..Default::default()
            });
            assert_eq!(
                kind(&verdict(&state, silence)),
                "cast_prohibition_covers_attack",
                "ongoing attack in {phase:?} must preserve Silence"
            );

            state.combat = Some(engine::game::combat::CombatState::default());
            assert_eq!(
                kind(&verdict(&state, silence)),
                "cast_prohibition_empty_turn",
                "combat step in {phase:?} with no attackers still rejects empty-turn Silence"
            );
        }

        // CR 510.4: Between first-strike and regular combat damage, an attacking
        // double-striker leaves regular damage still to be dealt, so Silence
        // protects the combat step; once regular damage finishes or combat
        // reaches EndCombat, Silence is again an empty-turn cast.
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::White);
        let silence = scenario
            .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
            .with_mana_cost(white(0))
            .id();
        let ace = scenario.add_real_card(P0, "Fencing Ace", Zone::Battlefield, db);
        let mut runner = scenario.build();

        runner.advance_to_phase(Phase::DeclareAttackers);
        runner
            .declare_attackers(&[(ace, AttackTarget::Player(P1))])
            .expect("Fencing Ace must be legal to attack P1");
        for _ in 0..20 {
            let state = runner.state();
            if state.phase == Phase::CombatDamage
                && state.stack.is_empty()
                && state.waiting_for == (WaitingFor::Priority { player: P0 })
            {
                break;
            }
            if matches!(state.waiting_for, WaitingFor::DeclareBlockers { .. }) {
                runner
                    .declare_blockers(&[])
                    .expect("declining blocks must be legal");
                continue;
            }
            runner
                .act(GameAction::PassPriority)
                .expect("advancing through DeclareAttackers/DeclareBlockers must succeed");
        }

        let state = runner.state().clone();
        assert_eq!(state.phase, Phase::CombatDamage);
        assert!(state.stack.is_empty());
        assert_eq!(state.players[1].life, 19);
        let combat = state.combat.as_ref().expect("combat state active");
        assert!(combat.first_strike_done);
        assert!(!combat.regular_damage_done);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack",
            "post-first-strike priority window before regular combat damage must preserve Silence"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| matches!(
                    action,
                    GameAction::CastSpell { object_id, .. } if *object_id == silence
                ) && score.is_finite()),
            "Silence must remain in the scored pool between first-strike and regular damage"
        );

        let mut after_regular = state.clone();
        after_regular
            .combat
            .as_mut()
            .expect("combat state active")
            .regular_damage_done = true;
        assert_eq!(
            kind(&verdict(&after_regular, silence)),
            "cast_prohibition_empty_turn",
            "once regular combat damage has been dealt, CombatDamage rejects empty-turn Silence"
        );

        let mut end_combat = after_regular;
        end_combat.phase = Phase::EndCombat;
        assert_eq!(
            kind(&verdict(&end_combat, silence)),
            "cast_prohibition_empty_turn",
            "EndCombat rejects empty-turn Silence"
        );
    }

    /// CR 601.2a: affordable spells castable from the graveyard (Escape /
    /// Flashback) or exile (`PlayFromExile`) count as Silence follow-ups,
    /// while unaffordable or insufficient-fodder lines remain rejected.
    #[test]
    fn cast_prohibition_recognises_graveyard_and_exile_follow_ups() {
        use engine::types::ability::{CardPlayMode, CastingPermission, PlayFromExileProvenance};
        use engine::types::mana::ManaCostShard;
        use engine::types::statics::CastFrequency;
        use engine::types::zones::EtbTapState;

        const BREACH_ORACLE: &str = "Each nonland card in your graveyard has escape. The escape cost is equal to the card's mana cost plus exile three other cards from your graveyard.\nAt the beginning of the end step, sacrifice this enchantment.";

        let red = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 0,
        };

        let breach_board = |mountains: usize, gy_lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_enchantment_from_oracle(P0, "Underworld Breach", BREACH_ORACLE);
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            let bolt = scenario
                .add_spell_to_graveyard(P0, "Lightning Bolt", true)
                .with_mana_cost(red())
                .id();
            for _ in 0..gy_lands {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            (scenario.build().state().clone(), silence, bolt)
        };

        // 1. Escape Bolt in graveyard with Underworld Breach + 3 lands.
        let (state, silence, bolt) = breach_board(2, 3);
        assert!(
            spell_objects_available_to_cast(&state, P0).contains(&bolt),
            "reach guard: Breach makes Lightning Bolt castable from graveyard"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| matches!(
                    action,
                    GameAction::CastSpell { object_id, .. } if *object_id == silence
                ) && score.is_finite()),
            "Silence before Escape Bolt stays in the scored pool"
        );

        // 2. Unaffordable follow-up (only 1 Plains -> 0 reach left after Silence).
        let (state, silence, _) = breach_board(0, 3);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "0 mana left after Silence leaves Escape Bolt unaffordable"
        );

        // 3. Insufficient escape fodder (Bolt + 1 land = 2 cards in graveyard).
        let (state, silence, _) = breach_board(2, 1);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "insufficient escape fodder leaves Bolt uncastable"
        );

        // 4. PlayFromExile permission in exile counts when affordable, not when broke.
        let exile_board = |has_mountain: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            if has_mountain {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            let exiled_bolt = scenario
                .add_spell_to_exile(P0, "Lightning Bolt", true)
                .with_mana_cost(red())
                .id();
            let mut state = scenario.build().state().clone();
            state
                .objects
                .get_mut(&exiled_bolt)
                .unwrap()
                .casting_permissions
                .push(CastingPermission::PlayFromExile {
                    graveyard_replacement: None,
                    provenance: PlayFromExileProvenance::Impulse,
                    mode: CardPlayMode::Play,
                    duration: Duration::Permanent,
                    granted_to: P0,
                    frequency: CastFrequency::Unlimited,
                    source_id: None,
                    invalidation: None,
                    source_name: None,
                    exiled_by_ability_controller: None,
                    mana_spend_permission: None,
                    card_filter: None,
                    single_use_group: None,
                    single_use: false,
                    cast_cost_modifier: None,
                    alt_ability_cost: None,
                    without_paying_mana_cost: false,
                    land_enter_tapped: EtbTapState::Unspecified,
                });
            (state, silence, exiled_bolt)
        };

        let (state, silence, exiled_bolt) = exile_board(true);
        assert!(
            spell_objects_available_to_cast(&state, P0).contains(&exiled_bolt),
            "reach guard: PlayFromExile makes Lightning Bolt castable from exile"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );

        let (state, silence, _) = exile_board(false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "0 mana left after Silence leaves exiled Bolt unaffordable"
        );
    }

    /// CR 601.2f: hand and command-zone follow-ups are priced using their
    /// effective casting cost (`display_spell_cost`), so cost reductions like
    /// Goblin Electromancer or Ragemonger keep Silence when printed mana value
    /// alone exceeded `reach`.
    #[test]
    fn cast_prohibition_prices_follow_ups_with_cost_reductions() {
        use engine::types::mana::ManaCostShard;

        const ELECTROMANCER_ORACLE: &str =
            "Instant and sorcery spells you cast cost {1} less to cast.";
        const RAGEMONGER_ORACLE: &str =
            "Minotaur spells you cast cost {B}{R} less to cast. This effect reduces only the amount of colored mana you pay.";

        let electromancer_board = |sorcery_follow_up: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Red);
            scenario.add_creature_from_oracle(
                P0,
                "Goblin Electromancer",
                2,
                2,
                ELECTROMANCER_ORACLE,
            );
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            let follow_up_cost = ManaCost::Cost {
                shards: vec![ManaCostShard::Blue],
                generic: 2,
            };
            let follow_up = if sorcery_follow_up {
                scenario
                    .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
                    .with_mana_cost(follow_up_cost)
                    .id()
            } else {
                scenario
                    .add_creature_to_hand(P0, "Cloud Elemental", 2, 3)
                    .with_mana_cost(follow_up_cost)
                    .id()
            };
            (scenario.build().state().clone(), silence, follow_up)
        };

        // 1. Electromancer reduces Divination from 3 to 2, matching reach 2 after Silence.
        let (state, silence, divination) = electromancer_board(true);
        assert_eq!(
            display_spell_cost(&state, P0, divination).map(|cost| cost.mana_value()),
            Some(2),
            "reach guard: Goblin Electromancer reduces Divination to mana value 2"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| matches!(
                    action,
                    GameAction::CastSpell { object_id, .. } if *object_id == silence
                ) && score.is_finite()),
            "Silence before reduced Divination stays in the scored pool"
        );

        // 2. Negative control: creature spell is not reduced by Electromancer.
        let (state, silence, creature) = electromancer_board(false);
        assert_eq!(
            display_spell_cost(&state, P0, creature).map(|cost| cost.mana_value()),
            Some(3),
            "reach guard: creature keeps mana value 3"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "unreduced 3-drop stays out of reach 2 after Silence"
        );

        // 3. Command-zone commander with colored cost reduction (Ragemonger).
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PostCombatMain);
        scenario.add_basic_land(P0, ManaColor::White);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario
            .add_creature_from_oracle(P0, "Ragemonger", 2, 3, RAGEMONGER_ORACLE)
            .with_subtypes(vec!["Minotaur", "Shaman"]);
        let silence = scenario
            .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
            .with_mana_cost(white(0))
            .id();
        let mut state = scenario.build().state().clone();
        state.format_config.command_zone = true;
        let cmd_card_id = engine::types::identifiers::CardId(state.next_object_id);
        let cmd_id = engine::game::zones::create_object(
            &mut state,
            cmd_card_id,
            P0,
            "Minotaur Commander".to_string(),
            Zone::Command,
        );
        let cmd_obj = state.objects.get_mut(&cmd_id).unwrap();
        cmd_obj.card_types.core_types.push(CoreType::Creature);
        cmd_obj.card_types.subtypes.push("Minotaur".to_string());
        cmd_obj.base_card_types = cmd_obj.card_types.clone();
        cmd_obj.mana_cost = ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 2,
        };
        cmd_obj.is_commander = true;
        assert_eq!(
            display_spell_cost(&state, P0, cmd_id).map(|cost| cost.mana_value()),
            Some(2),
            "reach guard: Ragemonger reduces Minotaur commander from 3 to 2"
        );
        let context = pursuing(&mut state, "Minotaur Commander", &[]);
        assert_eq!(
            kind(&verdict_in(&state, silence, &context)),
            "cast_prohibition_follow_up"
        );

        // 4. Battlefield activation cost reduction (Training Grounds) keeps Silence
        //    live when a reduced activation fits in `reach`.
        let grounds_board = |with_grounds: bool| {
            const TRAINING_GROUNDS_ORACLE: &str =
                "Activated abilities of creatures you control cost {2} less to activate. This effect can't reduce the mana in that cost to less than one mana.";
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            scenario.add_basic_land(P0, ManaColor::Blue);
            if with_grounds {
                scenario.add_enchantment_from_oracle(
                    P0,
                    "Training Grounds",
                    TRAINING_GROUNDS_ORACLE,
                );
            }
            let creature = scenario
                .add_creature_from_oracle(P0, "Frost Mage", 2, 2, "{3}: Draw a card.")
                .id();
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            (scenario.build().state().clone(), silence, creature)
        };
        let (state, silence, creature) = grounds_board(true);
        assert_eq!(
            activation_cost_before_target_selection(&state, P0, creature, 0)
                .as_ref()
                .and_then(activation_mana_value),
            Some(1),
            "reach guard: Training Grounds reduces {{3}} activation to {{1}}"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
        let (state, silence, _) = grounds_board(false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );

        // 5. Battlefield activation cost increase (Suppression Field) pushes a
        //    printed {1} follow-up out of Silence's remaining 1-mana reach.
        let tax_board = |with_tax: bool| {
            const SUPPRESSION_FIELD_ORACLE: &str =
                "Activated abilities cost {2} more to activate unless they're mana abilities.";
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            scenario.add_basic_land(P0, ManaColor::Blue);
            if with_tax {
                scenario.add_enchantment_from_oracle(
                    P1,
                    "Suppression Field",
                    SUPPRESSION_FIELD_ORACLE,
                );
            }
            let creature = scenario
                .add_creature_from_oracle(P0, "Taxed Probe", 2, 2, "{1}: Draw a card.")
                .id();
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            (scenario.build().state().clone(), silence, creature)
        };
        let (state, silence, creature) = tax_board(true);
        assert_eq!(
            activation_cost_before_target_selection(&state, P0, creature, 0)
                .as_ref()
                .and_then(activation_mana_value),
            Some(3),
            "reach guard: Suppression Field raises {{1}} activation to {{3}}"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
        let (state, silence, _) = tax_board(false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
    }

    /// CR 601.2b + CR 702.37c + CR 708.4 + CR 715.3a + CR 702.74a:
    /// alternative casting methods (Morph face-down {3}, instant Adventure {1}{R},
    /// zero-mana pitch Evoke {0} when payable, and Morph land {3}) count as
    /// affordable Silence follow-ups when legal in the current timing window.
    #[test]
    fn cast_prohibition_recognises_alternative_casting_follow_ups() {
        use engine::game::game_object::BackFaceData;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{Effect, QuantityExpr, TargetFilter};
        use engine::types::card::LayoutKind;

        let db = crate::test_support::shared_integration_card_db();

        // 1. Regression board: 4 untapped Plains, empty stack, PostCombatMain,
        //    Silence + Zombie Cutthroat ({3}{B}{B}, Morph face-down {3}).
        let cutthroat_board = |plains: usize, with_sphere: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            for _ in 0..plains {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            if with_sphere {
                scenario.add_artifact_from_oracle(
                    P1,
                    "Sphere of Resistance",
                    "Spells cost {1} more to cast.",
                );
            }
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            scenario.add_real_card(P0, "Zombie Cutthroat", Zone::Hand, db);
            (scenario.build().state().clone(), silence)
        };
        let (state, silence) = cutthroat_board(4, false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| matches!(
                    action,
                    GameAction::CastSpell { object_id, .. } if *object_id == silence
                ) && score.is_finite()),
            "Zombie Cutthroat face-down cast keeps Silence in the scored pool"
        );

        // 2. Negative controls: 3 Plains (reach == 2 < 3), Sphere of Resistance
        //    (Silence costs {1}{W}, Morph costs {4}), and non-main phase (End step).
        let (state, silence) = cutthroat_board(3, false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
        let (state, silence) = cutthroat_board(4, true);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
        let (mut state, silence) = cutthroat_board(4, false);
        state.phase = Phase::End;
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );

        // 3. Instant Adventure (CR 715.3a): Stomp {1}{R} is instant-speed on P0's
        //    own End step, so Silence sees an affordable follow-up.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::End);
        scenario.add_basic_land(P0, ManaColor::White);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_basic_land(P0, ManaColor::Red);
        let silence = scenario
            .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
            .with_mana_cost(white(0))
            .id();
        let giant = scenario
            .add_creature_to_hand(P0, "Giant Adventurer", 4, 3)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 2,
            })
            .id();
        let mut state = scenario.build().state().clone();
        let mut back = BackFaceData {
            name: "Stomp".to_string(),
            mana_cost: ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            },
            layout_kind: Some(LayoutKind::Adventure),
            ..BackFaceData::default()
        };
        back.card_types.core_types.push(CoreType::Instant);
        back.card_types.subtypes.push("Adventure".to_string());
        back.abilities.push(AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::DealDamage {
                amount: QuantityExpr::Fixed { value: 2 },
                target: TargetFilter::Any,
                damage_source: None,
                excess: None,
            },
        ));
        state.objects.get_mut(&giant).unwrap().back_face = Some(back);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );

        // 4. Pitch Evoke (CR 702.74a): Fury with another red card in hand is
        //    castable at 0 mana; without a red card, Evoke is unpayable.
        let fury_board = |with_red_pitch: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            scenario.add_real_card(P0, "Fury", Zone::Hand, db);
            if with_red_pitch {
                scenario
                    .add_creature_to_hand(P0, "Big Red Pitch", 5, 5)
                    .with_mana_cost(ManaCost::Cost {
                        shards: vec![ManaCostShard::Red, ManaCostShard::Red],
                        generic: 4,
                    });
            }
            (scenario.build().state().clone(), silence)
        };
        let (state, silence) = fury_board(true);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
        let (state, silence) = fury_board(false);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );

        // 5. Morph land (CoreType::Land + Keyword::Morph): castable face down
        //    for {3} during PostCombatMain with 4 Plains.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PostCombatMain);
        for _ in 0..4 {
            scenario.add_basic_land(P0, ManaColor::White);
        }
        let silence = scenario
            .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
            .with_mana_cost(white(0))
            .id();
        scenario
            .add_land_to_hand(P0, "Morphing Cavern")
            .from_oracle_text("Morph {2}");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_follow_up"
        );
    }

    const PYROBLAST_ORACLE: &str =
        "Choose one —\n• Counter target spell if it's blue.\n• Destroy target permanent if it's blue.";
    const COUNTERSPELL_ORACLE: &str = "Counter target spell.";
    const RED_BLAST_ORACLE: &str =
        "Choose one —\n• Counter target blue spell.\n• Destroy target blue permanent.";
    const BOLT_ORACLE: &str = "Lightning Bolt deals 3 damage to any target.";

    /// A creature spell of `controller`'s on the stack, of `mana_value` and
    /// power/toughness 1/1.
    fn push_creature_spell(
        state: &mut GameState,
        controller: engine::types::player::PlayerId,
        mana_value: u32,
    ) {
        use engine::game::zones::create_object;
        use engine::types::ability::ResolvedAbility;
        use engine::types::game_state::StackEntryKind;
        use engine::types::identifiers::CardId;

        let source_id = create_object(
            state,
            CardId(state.next_object_id),
            controller,
            "Stack Creature".to_string(),
            Zone::Stack,
        );
        let obj = state.objects.get_mut(&source_id).unwrap();
        obj.mana_cost = ManaCost::generic(mana_value);
        obj.card_types.core_types.push(CoreType::Creature);
        obj.power = Some(1);
        obj.toughness = Some(1);
        let ability = ResolvedAbility::new(
            Effect::GainLife {
                amount: engine::types::ability::QuantityExpr::Fixed { value: 1 },
                player: TargetFilter::Controller,
            },
            Vec::new(),
            source_id,
            controller,
        );
        state.stack.push_back(StackEntry {
            id: source_id,
            source_id,
            controller,
            kind: StackEntryKind::Spell {
                ability: Some(Box::new(ability)),
                card_id: CardId(source_id.0),
                casting_variant: Default::default(),
                actual_mana_spent: 0,
            },
        });
    }

    const GIANT_GROWTH_ORACLE: &str = "Target creature gets +3/+3 until end of turn.";
    const GRASP_ORACLE: &str = "Target creature gets -4/-4 until end of turn.";
    const DEATH_WIND_ORACLE: &str = "Target creature gets -X/-X until end of turn.";
    const FATAL_PUSH_ORACLE: &str = "Destroy target creature if it has mana value 2 or less.";
    const PURGE_ORACLE: &str = "Exile target black or red permanent.";

    /// An opponent's spell on the stack running `effect` (then `sub`, when
    /// given) aimed at `targets`.
    fn push_opposing_entry(
        state: &mut GameState,
        effect: Effect,
        targets: Vec<TargetRef>,
        sub: Option<Effect>,
    ) {
        use engine::types::game_state::StackEntry;

        let spell = engine::game::zones::create_object(
            state,
            engine::types::identifiers::CardId(900),
            P1,
            "Their Spell".to_string(),
            Zone::Stack,
        );
        let mut ability = ResolvedAbility::new(effect, targets.clone(), spell, P1);
        ability.sub_ability =
            sub.map(|sub| Box::new(ResolvedAbility::new(sub, targets, spell, P1)));
        state.stack.push_back(StackEntry {
            id: spell,
            source_id: spell,
            controller: P1,
            kind: StackEntryKind::Spell {
                ability: Some(Box::new(ability)),
                card_id: engine::types::identifiers::CardId(900),
                casting_variant: Default::default(),
                actual_mana_spent: 0,
            },
        });
    }

    /// The building block behind a pump's liveness outside combat: which
    /// removal on the stack each side of a pump answers, against a creature
    /// it can target.
    #[test]
    fn a_pump_meets_pending_removal_only_on_the_side_that_answers_it() {
        use engine::types::ability::{
            ControllerRef, DoublePTMode, QuantityExpr, StaticDefinition, TypedFilter,
        };

        let mut scenario = GameScenario::new();
        let ally = scenario.add_creature(P0, "Our Bear", 2, 2).id();
        let foe = scenario.add_creature(P1, "Their Bear", 3, 3).id();
        let trick_card = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Trick",
                true,
                "Target creature gets +1/+1 until end of turn.",
            )
            .id();
        let base = scenario.build().state().clone();
        let creature = TargetFilter::Typed(TypedFilter::creature());
        let pump = |power: i32, toughness: i32| Effect::Pump {
            power: PtValue::Fixed(power),
            toughness: PtValue::Fixed(toughness),
            target: creature.clone(),
        };
        let double = |mode: DoublePTMode| Effect::DoublePT {
            mode,
            target: creature.clone(),
            factor: 2,
        };
        let grant = |modification: ContinuousModification| Effect::GenericEffect {
            static_abilities: vec![StaticDefinition::continuous()
                .affected(TargetFilter::ParentTarget)
                .modifications(vec![modification])],
            duration: Some(Duration::UntilEndOfTurn),
            target: Some(creature.clone()),
            end_cost: None,
        };
        let damage = Effect::DealDamage {
            amount: QuantityExpr::Fixed { value: 3 },
            target: TargetFilter::Any,
            damage_source: None,
            excess: None,
        };
        let fight = Effect::Fight {
            target: creature.clone(),
            subject: TargetFilter::SelfRef,
        };
        let shrink = pump(-2, -2);
        let shrink_all = Effect::PumpAll {
            power: PtValue::Fixed(-2),
            toughness: PtValue::Fixed(-2),
            target: creature.clone(),
        };
        let draw = Effect::Draw {
            count: QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        };
        let meets = |trick: &Effect,
                     removal: &Effect,
                     targets: Vec<TargetRef>,
                     sub: Option<Effect>| {
            let mut state = base.clone();
            push_opposing_entry(&mut state, removal.clone(), targets, sub);
            trick_meets_pending_removal(&state, P0, trick_card, trick, extract_target_filter(trick))
        };
        let at_ally = || vec![TargetRef::Object(ally)];
        let both = || vec![TargetRef::Object(foe), TargetRef::Object(ally)];

        // CR 701.14a: a fight is answered by either side.
        assert!(meets(&pump(0, 3), &fight, both(), None));
        assert!(meets(&pump(3, 0), &fight, both(), None));
        // CR 704.5f: a toughness loss, targeted or to every creature, only by toughness.
        for (removal, targets) in [(&shrink, at_ally()), (&shrink_all, Vec::new())] {
            assert!(meets(&pump(0, 3), removal, targets.clone(), None));
            assert!(!meets(&pump(3, 0), removal, targets, None));
        }
        // CR 704.5g: damage only by toughness, whatever pumps it.
        for (trick, answers) in [
            (double(DoublePTMode::PowerAndToughness), true),
            (double(DoublePTMode::Toughness), true),
            (double(DoublePTMode::Power), false),
            (
                grant(ContinuousModification::AddToughness { value: 2 }),
                true,
            ),
            (grant(ContinuousModification::AddPower { value: 2 }), false),
        ] {
            assert_eq!(
                meets(&trick, &damage, at_ally(), None),
                answers,
                "{trick:?}"
            );
        }
        assert!(meets(&double(DoublePTMode::Power), &fight, both(), None));
        assert!(meets(
            &grant(ContinuousModification::AddPower { value: 2 }),
            &fight,
            both(),
            None
        ));
        // Removal nested only on a sub-ability still counts.
        assert!(meets(&pump(0, 3), &draw, at_ally(), Some(damage.clone())));
        // Nothing threatening, or a threatened creature the trick cannot target.
        assert!(!meets(&pump(0, 3), &draw, at_ally(), None));
        let foes_only = Effect::Pump {
            power: PtValue::Fixed(0),
            toughness: PtValue::Fixed(3),
            target: TargetFilter::Typed(
                TypedFilter::creature().controller(ControllerRef::Opponent),
            ),
        };
        assert!(!meets(&foes_only, &damage, at_ally(), None));
        assert!(!meets(
            &foes_only,
            &damage,
            vec![TargetRef::Object(foe)],
            None
        ));
    }

    const RUSH_OF_BLOOD_ORACLE: &str =
        "Target creature gets +X/+0 until end of turn, where X is its power.";
    const SWAT_ORACLE: &str = "Destroy target creature with power 2 or less.";
    const CUT_DOWN_ORACLE: &str =
        "Destroy target creature with total power and toughness 5 or less.";
    const SOLAR_TIDE_MODE_ORACLE: &str = "Destroy all creatures with power 2 or less.";
    const RETRIBUTION_ORACLE: &str =
        "Destroy all creatures with power 4 or greater. They can't be regenerated.";
    const DEFENESTRATE_ORACLE: &str = "Destroy target creature without flying.";
    const JUMP_ORACLE: &str = "Target creature gains flying until end of turn.";

    /// CR 608.2b + CR 608.2h: a trick that takes the AI's creature out of a
    /// pending spell's filter answers it. More power leaves "power 2 or less"
    /// and "total power and toughness 5 or less", targeted or for every
    /// creature, and flying leaves "without flying"; more toughness leaves
    /// only the total. More power never takes a 4/4 out of "power 4 or
    /// greater" or a 2/2 out of a bound on base power (CR 208.4b), and the
    /// AI's own targeted spell is not answered. Past the battlefield bound the trick is taken to answer.
    #[test]
    fn a_trick_answers_a_spell_whose_filter_it_takes_its_creature_out_of() {
        let mut scenario = GameScenario::new();
        let bears = scenario.add_creature(P0, "Grizzly Bears", 2, 2).id();
        let [rush, growth, toughen, jump] = [
            ("Rush of Blood", RUSH_OF_BLOOD_ORACLE),
            ("Giant Growth", GIANT_GROWTH_ORACLE),
            ("Toughen", "Target creature gets +0/+3 until end of turn."),
            ("Jump", JUMP_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let [swat, cut_down, solar_tide, retribution, defenestrate] = [
            ("Swat", SWAT_ORACLE),
            ("Cut Down", CUT_DOWN_ORACLE),
            ("Solar Tide", SOLAR_TIDE_MODE_ORACLE),
            ("Retribution of the Meek", RETRIBUTION_ORACLE),
            ("Defenestrate", DEFENESTRATE_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P1, name, false, oracle)
                .id()
        });
        let base = scenario.build().state().clone();
        let effect_of = |id: ObjectId| (*base.objects[&id].abilities[0].effect).clone();
        let meets_from = |controller, trick: ObjectId, removal: Effect, state: &GameState| {
            let mut state = state.clone();
            let targets = if extract_target_filter(&removal).is_some() {
                vec![TargetRef::Object(bears)]
            } else {
                Vec::new()
            };
            push_ability(&mut state, controller, swat, removal, targets);
            let trick = effect_of(trick);
            trick_meets_pending_removal(&state, P0, rush, &trick, extract_target_filter(&trick))
        };
        let meets = |trick, removal| meets_from(P1, trick, removal, &base);

        for removal in [swat, solar_tide] {
            assert!(meets(rush, effect_of(removal)), "{removal:?}");
            assert!(meets(growth, effect_of(removal)), "{removal:?}");
            assert!(!meets(toughen, effect_of(removal)), "{removal:?}");
        }
        assert!(meets(rush, effect_of(cut_down)));
        assert!(meets(toughen, effect_of(cut_down)));
        let mut strong = base.clone();
        let creature = strong.objects.get_mut(&bears).unwrap();
        creature.power = Some(4);
        creature.toughness = Some(4);
        assert!(!meets_from(P1, rush, effect_of(retribution), &strong));
        assert!(!meets_from(P1, growth, effect_of(retribution), &strong));
        assert!(meets(jump, effect_of(defenestrate)));
        assert!(!meets(rush, effect_of(defenestrate)));
        assert!(!meets(jump, effect_of(swat)));
        assert!(!meets_from(P0, rush, effect_of(swat), &base));

        let mut base_power = effect_of(swat);
        let Effect::Destroy {
            target: TargetFilter::Typed(typed),
            ..
        } = &mut base_power
        else {
            panic!("reach guard: a typed destroy");
        };
        let Some(FilterProp::PtComparison { scope, .. }) = typed.properties.first_mut() else {
            panic!("reach guard: a power comparison");
        };
        *scope = PtValueScope::Base;
        assert!(!meets(rush, base_power.clone()));

        let mut crowded = base.clone();
        for _ in 0..MAX_BATTLEFIELD_SCAN {
            crowded.battlefield.push_back(bears);
        }
        assert!(meets_from(P1, rush, base_power, &crowded));
    }

    const POWER_OR_TOUGHNESS_ORACLE: &str =
        "Destroy target creature with power or toughness 2 or less.";

    /// CR 608.2b: a 2/2 leaves "power or toughness 2 or less" only with both
    /// raised: more power alone leaves it a legal target. A 2/4 matches it by
    /// power alone, so more power takes it out.
    #[test]
    fn a_trick_leaves_a_disjunction_only_by_every_part_its_creature_meets() {
        let mut scenario = GameScenario::new();
        let bears = scenario.add_creature(P0, "Grizzly Bears", 2, 2).id();
        let wall = scenario.add_creature(P0, "Tall Wall", 2, 4).id();
        let [rush, growth] = [
            ("Rush of Blood", RUSH_OF_BLOOD_ORACLE),
            ("Giant Growth", GIANT_GROWTH_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let removal = scenario
            .add_spell_to_hand_from_oracle(P1, "Narrow Cut", false, POWER_OR_TOUGHNESS_ORACLE)
            .id();
        let base = scenario.build().state().clone();
        let effect_of = |id: ObjectId| (*base.objects[&id].abilities[0].effect).clone();
        let meets = |trick: ObjectId, creature: ObjectId| {
            let mut state = base.clone();
            let targets = vec![TargetRef::Object(creature)];
            push_ability(&mut state, P1, removal, effect_of(removal), targets);
            let trick_effect = effect_of(trick);
            let target = extract_target_filter(&trick_effect);
            trick_meets_pending_removal(&state, P0, trick, &trick_effect, target)
        };
        assert!(!meets(rush, bears));
        assert!(meets(growth, bears));
        assert!(meets(rush, wall));
    }

    /// CR 608.2b + CR 608.2c: a target leaving its filter is spared only
    /// what harms it. "Target creature without flying can't block this turn"
    /// isn't harm, so flying answers nothing. A destroy whose own condition
    /// is "if it has power 2 or less" is met by more power; a condition that
    /// gates only a rider beside an unconditional destroy is not.
    #[test]
    fn a_trick_answers_a_filter_only_on_what_harms_its_creature() {
        let mut scenario = GameScenario::new();
        let bears = scenario.add_creature(P0, "Grizzly Bears", 2, 2).id();
        let [rush, jump] = [
            ("Rush of Blood", RUSH_OF_BLOOD_ORACLE),
            ("Jump", JUMP_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let [no_block, swat, murder] = [
            (
                "Seismic Stomp",
                "Target creature without flying can't block this turn.",
            ),
            ("Swat", SWAT_ORACLE),
            ("Murder", "Destroy target creature."),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P1, name, false, oracle)
                .id()
        });
        let base = scenario.build().state().clone();
        let effect_of = |id: ObjectId| (*base.objects[&id].abilities[0].effect).clone();
        let meets_node = |trick: ObjectId, node: ResolvedAbility| {
            let mut state = base.clone();
            push_ability(
                &mut state,
                P1,
                swat,
                Effect::Draw {
                    count: engine::types::ability::QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                },
                Vec::new(),
            );
            let entry = state.stack.back_mut().expect("reach guard: an entry");
            let StackEntryKind::TriggeredAbility { ability, .. } = &mut entry.kind else {
                panic!("reach guard: a triggered ability");
            };
            **ability = node;
            let trick_effect = effect_of(trick);
            let target = extract_target_filter(&trick_effect);
            trick_meets_pending_removal(&state, P0, trick, &trick_effect, target)
        };
        let node =
            |effect: Effect| ResolvedAbility::new(effect, vec![TargetRef::Object(bears)], swat, P1);
        assert!(!meets_node(jump, node(effect_of(no_block))));

        let Effect::Destroy {
            target: power_bound,
            ..
        } = effect_of(swat)
        else {
            panic!("reach guard: a destroy");
        };
        let condition: AbilityCondition = serde_json::from_value(serde_json::json!({
            "type": "TargetMatchesFilter",
            "filter": serde_json::to_value(&power_bound).expect("reach guard: a filter"),
        }))
        .expect("reach guard: a condition");
        let mut gated = node(effect_of(murder));
        gated.condition = Some(condition.clone());
        assert!(meets_node(rush, gated));

        let mut rider = node(Effect::Draw {
            count: engine::types::ability::QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        });
        rider.condition = Some(condition);
        let mut destroy = node(effect_of(murder));
        destroy.sub_ability = Some(Box::new(rider));
        assert!(!meets_node(rush, destroy));
    }

    const MUSCLE_BURST_ORACLE: &str = "Target creature gets +X/+X until end of turn, where X is 3 plus the number of cards named Muscle Burst in all graveyards.";
    const FLING_ORACLE: &str = "As an additional cost to cast this spell, sacrifice a creature.\nFling deals damage equal to the sacrificed creature's power to any target.";

    /// CR 208.1: outside combat, with nothing on the stack, a pump is live
    /// when something else the AI may use now reads the side it raises. In
    /// the AI's postcombat main phase Fling, which deals damage equal to a
    /// sacrificed creature's power, makes Muscle Burst live; a `+0/+4` pump
    /// stays idle beside it, as Muscle Burst does beside Lightning Bolt or
    /// Divination. A sorcery-speed fight makes it live in the AI's main phase
    /// and not on an opponent's turn, and a Vehicle with crew 3 makes it live
    /// (CR 702.122a). With no creature to pump, it stays idle.
    #[test]
    fn a_pump_feeding_a_noncombat_payoff_is_live() {
        let idle_beside = |pump: &str, other: Option<(&str, bool, &str)>, opponent_turn: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_creature(P0, "Grizzly Bears", 2, 2);
            let trick = scenario
                .add_spell_to_hand_from_oracle(P0, "Pump", true, pump)
                .id();
            if let Some((name, instant, oracle)) = other {
                scenario.add_spell_to_hand_from_oracle(P0, name, instant, oracle);
            }
            let mut state = scenario.build().state().clone();
            if opponent_turn {
                state.active_player = P1;
                state.priority_player = P0;
                state.phase = Phase::End;
            }
            reactive_spell_is_idle(&state, P0, &state.objects[&trick])
        };
        let fling = Some(("Fling", true, FLING_ORACLE));
        let fight = Some((
            "Prey Upon",
            false,
            "Target creature you control fights target creature you don't control.",
        ));
        assert!(!idle_beside(MUSCLE_BURST_ORACLE, fling, false));
        assert!(idle_beside(
            "Target creature gets +0/+4 until end of turn.",
            fling,
            false
        ));
        assert!(idle_beside(
            MUSCLE_BURST_ORACLE,
            Some(("Lightning Bolt", true, BOLT_ORACLE)),
            false
        ));
        assert!(idle_beside(
            MUSCLE_BURST_ORACLE,
            Some(("Divination", false, "Draw two cards.")),
            false
        ));
        assert!(idle_beside(MUSCLE_BURST_ORACLE, None, false));
        assert!(!idle_beside(MUSCLE_BURST_ORACLE, fight, false));
        assert!(idle_beside(MUSCLE_BURST_ORACLE, fight, true));

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PostCombatMain);
        scenario.add_creature(P0, "Grizzly Bears", 2, 2);
        let trick = scenario
            .add_spell_to_hand_from_oracle(P0, "Muscle Burst", true, MUSCLE_BURST_ORACLE)
            .id();
        scenario
            .add_artifact_from_oracle(P0, "Test Vehicle", "Crew 3")
            .with_keyword(Keyword::Crew {
                power: 3,
                once_per_turn: None,
            });
        let state = scenario.build().state().clone();
        assert!(!reactive_spell_is_idle(&state, P0, &state.objects[&trick]));

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PostCombatMain);
        let trick = scenario
            .add_spell_to_hand_from_oracle(P0, "Muscle Burst", true, MUSCLE_BURST_ORACLE)
            .id();
        scenario.add_spell_to_hand_from_oracle(P0, "Fling", true, FLING_ORACLE);
        let state = scenario.build().state().clone();
        assert!(reactive_spell_is_idle(&state, P0, &state.objects[&trick]));
    }

    /// CR 608.2b + CR 608.2h: a compound filter read against the creature as
    /// it stands. More power takes a 2/2 out of "a creature with power 2 or
    /// less", though it stays a creature, and takes a 2/4 out of "power 2 or
    /// less or toughness 2 or less", which it meets only by power. A 3/3
    /// outside that filter has nothing to leave, and a creature that isn't
    /// an artifact never enters "an artifact with power 3 or greater", so
    /// more power doesn't take it out of "not an artifact with power 3 or
    /// greater".
    #[test]
    fn a_trick_leaves_a_compound_filter_by_the_parts_its_creature_meets() {
        use engine::types::ability::TypeFilter;
        let mut scenario = GameScenario::new();
        let bears = scenario.add_creature(P0, "Grizzly Bears", 2, 2).id();
        let wall = scenario.add_creature(P0, "Tall Wall", 2, 4).id();
        let ogre = scenario.add_creature(P0, "Hill Ogre", 3, 3).id();
        let [power_pump, growth] = [
            (
                "Brute Strength",
                "Target creature gets +3/+0 until end of turn.",
            ),
            ("Giant Growth", GIANT_GROWTH_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let state = scenario.build().state().clone();
        let pt = |types: Vec<TypeFilter>, stat: PtStat, comparator: Comparator, value: i32| {
            TargetFilter::Typed(TypedFilter {
                type_filters: types,
                properties: vec![FilterProp::PtComparison {
                    stat,
                    scope: PtValueScope::Current,
                    comparator,
                    value: QuantityExpr::Fixed { value },
                }],
                ..TypedFilter::default()
            })
        };
        let evades = |trick: ObjectId, creature: ObjectId, filter: &TargetFilter| {
            let context = FilterContext::from_source(&state, creature);
            let reading = FilterReading {
                state: &state,
                creature,
                context: &context,
            };
            trick_evades_filter(
                &reading,
                &state.objects[&trick].abilities[0].effect,
                filter,
                false,
            )
        };
        let small_creature = TargetFilter::And {
            filters: vec![
                TargetFilter::Typed(TypedFilter::creature()),
                pt(Vec::new(), PtStat::Power, Comparator::LE, 2),
            ],
        };
        let small_either_way = TargetFilter::Or {
            filters: vec![
                pt(Vec::new(), PtStat::Power, Comparator::LE, 2),
                pt(Vec::new(), PtStat::Toughness, Comparator::LE, 2),
            ],
        };
        let not_a_big_artifact = TargetFilter::Not {
            filter: Box::new(pt(
                vec![TypeFilter::Artifact],
                PtStat::Power,
                Comparator::GE,
                3,
            )),
        };
        assert!(evades(power_pump, bears, &small_creature));
        assert!(evades(power_pump, wall, &small_either_way));
        assert!(!evades(power_pump, bears, &small_either_way));
        assert!(!evades(growth, ogre, &small_either_way));
        assert!(!evades(power_pump, bears, &not_a_big_artifact));
    }

    /// CR 702.171a + CR 307.1: saddle is activated only as a sorcery, so a
    /// Mount makes a pump live in the AI's main phase and not on an
    /// opponent's turn. Creatures each dealing damage equal to their power
    /// (CR 120.2b) and a draw for each creature with power 4 or greater read
    /// more power. A flying grant raises no side, so a fight doesn't make it
    /// live, and "destroy target creature with power 2 or less" rewards less
    /// power, not more.
    #[test]
    fn a_pump_feeds_only_a_payoff_that_rewards_more_of_what_it_raises() {
        let idle = |pump: &str, other: Option<(&str, &str)>, mount: bool, opponent_turn: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PostCombatMain);
            scenario.add_creature(P0, "Grizzly Bears", 2, 2);
            if mount {
                scenario
                    .add_creature(P0, "Test Mount", 3, 3)
                    .with_keyword(Keyword::Saddle(3));
            }
            let trick = scenario
                .add_spell_to_hand_from_oracle(P0, "Pump", true, pump)
                .id();
            let other = other.map(|(name, oracle)| {
                scenario
                    .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                    .id()
            });
            let mut state = scenario.build().state().clone();
            if opponent_turn {
                state.active_player = P1;
                state.priority_player = P0;
                state.phase = Phase::End;
            }
            (
                reactive_spell_is_idle(&state, P0, &state.objects[&trick]),
                other.map(|id| (*state.objects[&id].abilities[0].effect).clone()),
            )
        };
        assert!(!idle(MUSCLE_BURST_ORACLE, None, true, false).0);
        assert!(idle(MUSCLE_BURST_ORACLE, None, true, true).0);
        let (each_idle, each) = idle(
            MUSCLE_BURST_ORACLE,
            Some((
                "Joint Strike",
                "Any number of target creatures you control each deal damage equal to their power to target creature you don't control.",
            )),
            false,
            false,
        );
        assert!(matches!(
            each,
            Some(Effect::EachDealsDamageEqualToPower { .. })
        ));
        assert!(!each_idle);
        assert!(
            !idle(
                MUSCLE_BURST_ORACLE,
                Some((
                    "Strength Count",
                    "Draw a card for each creature you control with power 4 or greater.",
                )),
                false,
                false,
            )
            .0
        );
        assert!(
            idle(
                JUMP_ORACLE,
                Some((
                    "Quick Duel",
                    "Target creature you control fights target creature you don't control.",
                )),
                false,
                false,
            )
            .0
        );
        assert!(
            idle(
                MUSCLE_BURST_ORACLE,
                Some(("Small Cut", "Destroy target creature with power 2 or less.")),
                false,
                false,
            )
            .0
        );
    }

    const PLUS_TWO_ORACLE: &str = "Target creature gets +2/+2 until end of turn.";

    /// Whether a `+2/+2` instant is idle in the AI's postcombat main phase
    /// beside its 2/2, an instant in hand with `spell`, and a creature of its
    /// with `permanent`.
    fn pump_idle_beside(spell: Option<&str>, permanent: Option<&str>) -> bool {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PostCombatMain);
        scenario.add_creature(P0, "Grizzly Bears", 2, 2);
        let trick = scenario
            .add_spell_to_hand_from_oracle(P0, "Pump", true, PLUS_TWO_ORACLE)
            .id();
        if let Some(oracle) = spell {
            scenario.add_spell_to_hand_from_oracle(P0, "Other", true, oracle);
        }
        if let Some(oracle) = permanent {
            scenario
                .add_creature(P0, "Test Creature", 1, 1)
                .from_oracle_text(oracle);
        }
        let state = scenario.build().state().clone();
        reactive_spell_is_idle(&state, P0, &state.objects[&trick])
    }

    /// CR 608.2b + CR 601.2c: a lower bound in a target filter rewards more
    /// power only on a target the spell doesn't harm and the AI's creature
    /// may be. Destroying a creature with power 4 or greater, or making an
    /// opponent's creature with power 4 or greater unable to block, doesn't
    /// make the pump live; giving trample to a creature with power 4 or
    /// greater does.
    #[test]
    fn a_target_filter_feeds_a_pump_only_on_what_the_ai_s_creature_gains() {
        assert!(pump_idle_beside(
            Some("Destroy target creature with power 4 or greater."),
            None
        ));
        assert!(pump_idle_beside(
            Some("Target creature an opponent controls with power 4 or greater can't block this turn."),
            None
        ));
        assert!(!pump_idle_beside(
            Some("Target creature with power 4 or greater gains trample until end of turn."),
            None
        ));
    }

    /// CR 120.2b: damage a creature deals feeds more power only when its
    /// amount reads power. Each creature dealing 1 damage doesn't make the
    /// pump live; a creature dealing damage equal to its power does.
    #[test]
    fn damage_a_creature_deals_feeds_a_pump_only_when_it_reads_power() {
        assert!(pump_idle_beside(
            Some("Each creature you control deals 1 damage to target opponent."),
            None
        ));
        assert!(!pump_idle_beside(
            Some("Target creature you control deals damage equal to its power to target creature you don't control."),
            None
        ));
    }

    /// CR 602.1b + CR 605.1a: an activation allowed only while its creature's
    /// power is 4 or greater, and a mana ability adding mana equal to its
    /// power, each make a pump live; a plain activation doesn't.
    #[test]
    fn an_activation_reading_power_feeds_a_pump() {
        assert!(!pump_idle_beside(
            None,
            Some("{T}: Draw a card. Activate only if this creature's power is 4 or greater.")
        ));
        assert!(!pump_idle_beside(
            None,
            Some("{T}: Add an amount of {G} equal to this creature's power.")
        ));
        assert!(pump_idle_beside(None, Some("{T}: Draw a card.")));
    }

    /// CR 601.2c + CR 602.1b: a filter of creatures an opponent controls,
    /// alone or joined with another, can't take the AI's creature, and one
    /// for either side's controller can; an activation allowed only while
    /// its source matches a lower bound on power reads power.
    #[test]
    fn a_filter_s_controller_and_a_source_filter_restriction_are_read() {
        let big = TargetFilter::Typed(TypedFilter {
            properties: vec![FilterProp::PtComparison {
                stat: PtStat::Power,
                scope: PtValueScope::Current,
                comparator: Comparator::GE,
                value: QuantityExpr::Fixed { value: 4 },
            }],
            ..TypedFilter::default()
        });
        let joined = |controller: ControllerRef| TargetFilter::And {
            filters: vec![
                TargetFilter::Typed(TypedFilter::creature().controller(controller)),
                big.clone(),
            ],
        };
        assert!(!filter_admits_own_creature(&joined(
            ControllerRef::Opponent
        )));
        assert!(filter_admits_own_creature(&joined(ControllerRef::You)));
        assert!(filter_admits_own_creature(&TargetFilter::Or {
            filters: vec![joined(ControllerRef::Opponent), big.clone()],
        }));
        let restriction = |filter| ParsedCondition::SourceMatchesFilter { filter };
        assert!(parsed_condition_reads_sides(
            &restriction(big.clone()),
            &[PtSide::Power]
        ));
        assert!(!parsed_condition_reads_sides(
            &restriction(big),
            &[PtSide::Toughness]
        ));
        assert!(!parsed_condition_reads_sides(
            &restriction(TargetFilter::Typed(TypedFilter::creature())),
            &[PtSide::Power]
        ));
    }

    /// CR 608.2b: putting a creature into its owner's library, -1/-1
    /// counters, setting its base power and toughness (CR 613.4b), whether
    /// by a continuous effect or by animating a permanent, and an exchange of
    /// control harm the creature they target; a "can't block" rider doesn't.
    #[test]
    fn more_targeted_effects_harm_their_creature() {
        let mut scenario = GameScenario::new();
        let texts = [
            "Put target creature on top of its owner's library.",
            "Put two -1/-1 counters on target creature.",
            "Until end of turn, target creature loses all abilities and becomes a blue Frog with base power and toughness 1/1.",
            "Exchange control of target creature you control and target creature an opponent controls.",
            "Earthbend 3",
            "Target creature can't block this turn.",
        ];
        let ids: Vec<ObjectId> = texts
            .iter()
            .map(|text| {
                scenario
                    .add_spell_to_hand_from_oracle(P1, "Removal", false, text)
                    .id()
            })
            .collect();
        let state = scenario.build().state().clone();
        let harms: Vec<bool> = ids
            .iter()
            .map(|id| targeted_harm(&state.objects[id].abilities[0].effect))
            .collect();
        assert!(matches!(
            *state.objects[&ids[4]].abilities[0].effect,
            Effect::Animate { .. }
        ));
        assert_eq!(harms, [true, true, true, true, true, false]);
    }

    /// Puts `count` triggered abilities of the opponent's that do `effect` on
    /// the stack, all from one source on the battlefield.
    fn push_opposing_triggers(state: &mut GameState, effect: Effect, count: usize) {
        use engine::types::game_state::StackEntry;

        let source = engine::game::zones::create_object(
            state,
            engine::types::identifiers::CardId(901),
            P1,
            "Their Source".to_string(),
            Zone::Battlefield,
        );
        for _ in 0..count {
            let id = ObjectId(state.next_object_id);
            state.next_object_id += 1;
            state.stack.push_back(StackEntry {
                id,
                source_id: source,
                controller: P1,
                kind: StackEntryKind::TriggeredAbility {
                    source_id: source,
                    ability: Box::new(ResolvedAbility::new(effect.clone(), Vec::new(), source, P1)),
                    condition: None,
                    trigger_event: None,
                    description: None,
                    source_name: "Their Source".to_string(),
                    subject_match_count: None,
                    damage_total: None,
                    die_result: None,
                    provenance: None,
                },
            });
        }
    }

    /// CR 704.5g: an opposing trigger that deals damage to each creature
    /// threatens the AI's creature on the battlefield, so a toughness pump
    /// answers it; the same creature in the graveyard is not threatened. A
    /// stack of more than [`MAX_STACK_SCAN`] objects is not walked, and the
    /// pump is taken to answer something on it.
    #[test]
    fn a_pump_meets_a_damage_trigger_only_against_a_creature_on_the_battlefield() {
        use engine::types::ability::{QuantityExpr, TypedFilter};

        let mut scenario = GameScenario::new();
        let ally = scenario.add_creature(P0, "Our Bear", 2, 2).id();
        let trick_card = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Trick",
                true,
                "Target creature gets +0/+3 until end of turn.",
            )
            .id();
        let base = scenario.build().state().clone();
        let creature = TargetFilter::Typed(TypedFilter::creature());
        let trick = Effect::Pump {
            power: PtValue::Fixed(0),
            toughness: PtValue::Fixed(3),
            target: creature.clone(),
        };
        let sweep = Effect::DamageAll {
            amount: QuantityExpr::Fixed { value: 3 },
            target: creature,
            player_filter: None,
            damage_source: None,
        };
        let draw = Effect::Draw {
            count: QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        };
        let meets = |state: &GameState| {
            trick_meets_pending_removal(
                state,
                P0,
                trick_card,
                &trick,
                extract_target_filter(&trick),
            )
        };

        let mut swept = base.clone();
        push_opposing_triggers(&mut swept, sweep, 1);
        assert!(meets(&swept));

        let mut gone = swept.clone();
        engine::game::zones::remove_from_zone(&mut gone, ally, Zone::Battlefield, P0);
        engine::game::zones::add_to_zone(&mut gone, ally, Zone::Graveyard, P0);
        gone.objects.get_mut(&ally).unwrap().zone = Zone::Graveyard;
        assert!(!meets(&gone));

        let mut crowded = base.clone();
        push_opposing_triggers(&mut crowded, draw.clone(), MAX_STACK_SCAN);
        assert!(!meets(&crowded), "a full stack of draws is still walked");
        push_opposing_triggers(&mut crowded, draw, 1);
        assert!(meets(&crowded));
    }

    /// Puts an ability of `controller`'s from `source` that does `effect` to
    /// `targets` on the stack.
    fn push_ability(
        state: &mut GameState,
        controller: engine::types::player::PlayerId,
        source: ObjectId,
        effect: Effect,
        targets: Vec<TargetRef>,
    ) {
        use engine::types::game_state::StackEntry;

        let id = ObjectId(state.next_object_id);
        state.next_object_id += 1;
        state.stack.push_back(StackEntry {
            id,
            source_id: source,
            controller,
            kind: StackEntryKind::TriggeredAbility {
                source_id: source,
                ability: Box::new(ResolvedAbility::new(effect, targets, source, controller)),
                condition: None,
                trigger_event: None,
                description: None,
                source_name: String::new(),
                subject_match_count: None,
                damage_total: None,
                die_result: None,
                provenance: None,
            },
        });
    }

    /// Removal the AI itself put on the stack threatens its creature too.
    /// CR 701.14a: its creature fights as the ability's source, or as the
    /// creature its source is attached to, not as a target; damage to each
    /// creature threatens its own; damage its creature deals (CR 120.2b)
    /// is answered by power. Its damage aimed only at an opponent's creature
    /// threatens nothing of its own.
    #[test]
    fn a_pump_meets_removal_the_ai_itself_put_on_the_stack() {
        use engine::game::game_object::AttachTarget;
        use engine::types::ability::{DamageSource, QuantityExpr, TypedFilter};

        let mut scenario = GameScenario::new();
        let ally = scenario.add_creature(P0, "Our Bear", 2, 2).id();
        let foe = scenario.add_creature(P1, "Their Bear", 3, 3).id();
        let aura = scenario.add_creature(P0, "Our Aura", 0, 1).id();
        // Not a creature, so a dealer is found among the targets alone.
        let bite = scenario.add_spell_to_hand(P0, "Bite", false).id();
        let trick_card = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Trick",
                true,
                "Target creature gets +1/+1 until end of turn.",
            )
            .id();
        let mut base = scenario.build().state().clone();
        base.objects.get_mut(&aura).unwrap().attached_to = Some(AttachTarget::Object(ally));
        let creature = TargetFilter::Typed(TypedFilter::creature());
        let pump = |power: i32, toughness: i32| Effect::Pump {
            power: PtValue::Fixed(power),
            toughness: PtValue::Fixed(toughness),
            target: creature.clone(),
        };
        let fight = |subject: TargetFilter| Effect::Fight {
            target: creature.clone(),
            subject,
        };
        let damage = |damage_source| Effect::DealDamage {
            amount: QuantityExpr::Fixed { value: 3 },
            target: TargetFilter::Any,
            damage_source,
            excess: None,
        };
        let meets = |trick: &Effect, source: ObjectId, effect: Effect, targets: Vec<TargetRef>| {
            let mut state = base.clone();
            push_ability(&mut state, P0, source, effect, targets);
            trick_meets_pending_removal(&state, P0, trick_card, trick, extract_target_filter(trick))
        };
        let at = |id: ObjectId| vec![TargetRef::Object(id)];

        assert!(meets(
            &pump(3, 0),
            ally,
            fight(TargetFilter::SelfRef),
            at(foe)
        ));
        assert!(meets(
            &pump(3, 0),
            aura,
            fight(TargetFilter::AttachedTo),
            at(foe)
        ));
        let sweep = Effect::DamageAll {
            amount: QuantityExpr::Fixed { value: 3 },
            target: creature.clone(),
            player_filter: None,
            damage_source: None,
        };
        assert!(meets(&pump(0, 3), aura, sweep, Vec::new()));
        assert!(!meets(&pump(0, 3), aura, damage(None), at(foe)));
        assert!(meets(
            &pump(3, 0),
            bite,
            damage(Some(DamageSource::Target)),
            vec![TargetRef::Object(ally), TargetRef::Object(foe)]
        ));
        assert!(!meets(&pump(3, 0), aura, damage(None), at(ally)));
    }

    /// Reactive spells, read from parsed text, are idle only while what they
    /// answer is absent: a counter with no opposing spell, colour hate with no
    /// opposing permanent of its colour, a pump outside an attack. Removal —
    /// a -X/-X or a mana-value condition — is never idle.
    #[test]
    fn reactive_spells_are_idle_only_with_nothing_to_answer() {
        let mut scenario = GameScenario::new();
        let [pyroblast, counterspell, red_blast, growth, purge] = [
            ("Pyroblast", PYROBLAST_ORACLE),
            ("Counterspell", COUNTERSPELL_ORACLE),
            ("Red Elemental Blast", RED_BLAST_ORACLE),
            ("Giant Growth", GIANT_GROWTH_ORACLE),
            ("Celestial Purge", PURGE_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let removal = [
            ("Lightning Bolt", BOLT_ORACLE),
            ("Grasp of Darkness", GRASP_ORACLE),
            ("Death Wind", DEATH_WIND_ORACLE),
            ("Fatal Push", FATAL_PUSH_ORACLE),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let ally = scenario.add_creature(P0, "Our Bear", 2, 2).id();
        let foe = scenario.add_creature(P1, "Their Bear", 2, 2).id();
        let mut state = scenario.build().state().clone();
        let idle = |state: &GameState, id: ObjectId| {
            reactive_spell_is_idle(state, P0, &state.objects[&id])
        };
        for id in [pyroblast, counterspell, red_blast, growth, purge] {
            assert!(
                idle(&state, id),
                "{} has nothing to answer",
                state.objects[&id].name
            );
        }
        for id in removal {
            assert!(!idle(&state, id), "{} is removal", state.objects[&id].name);
        }

        assert!(
            state.objects[&foe].color.is_empty(),
            "reach guard: the opposing creature starts colourless"
        );
        state.objects.get_mut(&foe).unwrap().color = vec![ManaColor::Blue];
        assert!(!idle(&state, pyroblast), "an opposing blue permanent");
        assert!(!idle(&state, red_blast), "an opposing blue permanent");
        assert!(idle(&state, purge), "nothing black or red");
        state.objects.get_mut(&foe).unwrap().color = vec![ManaColor::Red];
        assert!(!idle(&state, purge), "an opposing red permanent");

        push_creature_spell(&mut state, P1, 1);
        assert!(!idle(&state, counterspell), "an opposing spell to counter");

        state.combat = Some(engine::game::combat::CombatState {
            attackers: vec![engine::game::combat::AttackerInfo::attacking_player(
                ally, P1,
            )],
            ..Default::default()
        });
        state.phase = Phase::DeclareBlockers;
        assert!(!idle(&state, growth), "an attack under way");
        state.phase = Phase::CombatDamage;
        assert!(
            !idle(&state, growth),
            "first-strike damage is done, regular damage is not"
        );
        state.combat.as_mut().unwrap().regular_damage_done = true;
        assert!(idle(&state, growth), "regular combat damage is done");
        state.phase = Phase::EndCombat;
        assert!(idle(&state, growth), "combat damage is over (CR 510.4)");
    }

    /// A counterspell with a rider still needs a spell to target (CR 601.2c):
    /// the rider never makes it castable on an empty stack.
    #[test]
    fn a_counterspell_with_a_rider_is_idle_without_a_spell_to_counter() {
        let mut scenario = GameScenario::new();
        let riders = [
            ("Counter Cantrip", "Counter target spell.\nDraw a card."),
            ("Counter Draw", "Counter target spell. Draw a card."),
            ("Counter Life", "Counter target spell. You gain 3 life."),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let mut state = scenario.build().state().clone();
        for id in riders {
            let card = &state.objects[&id];
            let spell = card
                .abilities
                .iter()
                .find(|ability| ability.kind == AbilityKind::Spell)
                .expect("a spell mode");
            assert!(
                collect_chain_effects(spell).len() > 1,
                "reach guard: {} chains a rider",
                card.name
            );
            assert!(
                reactive_spell_is_idle(&state, P0, card),
                "{} has no spell to counter",
                card.name
            );
        }
        push_creature_spell(&mut state, P1, 1);
        for id in riders {
            let card = &state.objects[&id];
            assert!(
                !reactive_spell_is_idle(&state, P0, card),
                "{} has an opposing spell to counter",
                card.name
            );
        }
    }

    /// A mode is reactive only when every effect of its chain is: a pump that
    /// then deals damage, or a pump that also draws, acts on its own outside
    /// combat.
    #[test]
    fn a_pump_chained_to_another_effect_is_never_idle() {
        let mut scenario = GameScenario::new();
        let chained = [
            (
                "Pump Bite",
                "Target creature you control gets +1/+1 until end of turn. It deals damage equal to its power to target creature you don't control.",
            ),
            (
                "Pump Cantrip",
                "Target creature gets +2/+2 until end of turn.\nDraw a card.",
            ),
        ]
        .map(|(name, oracle)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .id()
        });
        let state = scenario.build().state().clone();
        for id in chained {
            let card = &state.objects[&id];
            let spell = card
                .abilities
                .iter()
                .find(|ability| ability.kind == AbilityKind::Spell)
                .expect("a spell mode");
            assert!(
                effect_is_positive_combat_trick(&spell.effect),
                "reach guard: {} starts with a pump",
                card.name
            );
            assert!(
                collect_chain_effects(spell).len() > 1,
                "reach guard: {} chains another effect",
                card.name
            );
            assert!(
                !reactive_spell_is_idle(&state, P0, card),
                "{} acts outside combat",
                card.name
            );
        }
    }

    /// A counter or colour-hate instant is no follow-up for an own-turn
    /// Silence: nothing of an opponent's is there for it to answer.
    #[test]
    fn reactive_only_spell_is_not_a_cast_prohibition_follow_up() {
        for (name, oracle) in [
            ("Pyroblast", PYROBLAST_ORACLE),
            ("Counterspell", COUNTERSPELL_ORACLE),
        ] {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .with_mana_cost(ManaCost::generic(1));
            let state = scenario.build().state().clone();
            assert_eq!(
                kind(&verdict(&state, silence)),
                "cast_prohibition_empty_turn",
                "{name} is no follow-up"
            );
        }
        // Negative controls: a proactive instant of the same cost still is, and
        // so is -X/-X removal.
        for (name, oracle) in [
            ("Lightning Bolt", BOLT_ORACLE),
            ("Grasp of Darkness", GRASP_ORACLE),
        ] {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                .with_mana_cost(ManaCost::generic(1));
            let state = scenario.build().state().clone();
            assert_eq!(
                kind(&verdict(&state, silence)),
                "cast_prohibition_follow_up",
                "{name} is a follow-up"
            );
        }
    }

    /// The AI's own cheap creature on the stack is not worth a card's cover;
    /// an opponent's spell on the stack is the live window.
    #[test]
    fn own_low_impact_spell_on_the_stack_does_not_open_the_window() {
        let (mut state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        push_creature_spell(&mut state, P0, 1);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "own one-drop on the stack"
        );
        let (mut state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        push_creature_spell(&mut state, P1, 1);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_live_window",
            "an opponent's spell on the stack"
        );
    }

    const ORACLE_WIN_TEXT: &str = "When this creature enters, look at the top X cards of your library, where X is your devotion to blue. Put up to one of them on top of your library and the rest on the bottom of your library in a random order. If X is greater than or equal to the number of cards in your library, you win the game.";

    /// Moves a card from its owner's hand onto the stack as their spell.
    fn cast_from_hand(state: &mut GameState, id: ObjectId) {
        use engine::types::game_state::StackEntryKind;

        let owner = state.objects[&id].owner;
        state.players[owner.0 as usize]
            .hand
            .retain(|card| *card != id);
        let obj = state.objects.get_mut(&id).unwrap();
        obj.zone = Zone::Stack;
        let card_id = obj.card_id;
        state.stack.push_back(StackEntry {
            id,
            source_id: id,
            controller: owner,
            kind: StackEntryKind::Spell {
                ability: None,
                card_id,
                casting_variant: Default::default(),
                actual_mana_spent: 0,
            },
        });
    }

    /// The AI's own spell on the stack opens the window when it wins the game,
    /// when it is a card of a live combo the seat pursues, or when it is an
    /// ability: Silence in response protects the line. A combo whose other
    /// piece is exiled is dead, and another seat's Silence never reads the
    /// deciding seat's combos.
    #[test]
    fn own_combo_or_game_winning_entry_on_the_stack_opens_the_window() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;
        use engine::types::player::PlayerId;
        use std::sync::Arc;

        // `seat`'s Silence and its two-card combo's first piece in hand, in its
        // own precombat main; the other piece in `other_piece_zone`.
        let board = |seat: PlayerId, other_piece_zone: Zone| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(seat, ManaColor::White);
            let silence = scenario
                .add_spell_to_hand_from_oracle(seat, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            let oracle = scenario
                .add_creature_to_hand_from_oracle(seat, "Win Oracle", 1, 3, ORACLE_WIN_TEXT)
                .with_mana_cost(ManaCost::generic(2))
                .id();
            let piece = scenario
                .add_spell_to_hand_from_oracle(seat, "Combo Enchantment", false, "Draw a card.")
                .with_mana_cost(ManaCost::generic(2))
                .id();
            let mut state = scenario.build().state().clone();
            engine::game::zones::create_object(
                &mut state,
                engine::types::identifiers::CardId(900),
                seat,
                "Other Piece".to_string(),
                other_piece_zone,
            );
            state.active_player = seat;
            state.priority_player = seat;
            crate::test_support::register_deck_lists(&mut state, None);
            (state, silence, oracle, piece)
        };
        let pursuing = |state: &GameState| {
            let session = AiSession::from_game(state)
                .with_combos(
                    P0,
                    vec![CatalogCombo {
                        id: "loop".to_string(),
                        cards: vec!["Combo Enchantment".to_string(), "Other Piece".to_string()],
                    }],
                )
                .with_rehearsals(
                    P0,
                    [(
                        "loop".to_string(),
                        Rehearsal::Wins {
                            with: Vec::new(),
                            cast: Vec::new(),
                            setup: Vec::new(),
                            makes: Vec::new(),
                            finish: Vec::new(),
                        },
                    )],
                );
            let config = AiConfig::default();
            let mut context = AiContext::empty(&config.weights);
            context.pursuit = Arc::new(PursuitView::of(&session, P0));
            context
        };

        let (mut state, silence, oracle, _) = board(P0, Zone::Library);
        assert!(decides_the_game(&state.objects[&oracle]), "reach guard");
        cast_from_hand(&mut state, oracle);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_live_window",
            "a game-winning spell of our own"
        );

        let (mut state, silence, _, piece) = board(P0, Zone::Library);
        cast_from_hand(&mut state, piece);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "reach guard: without a pursuit, an ordinary spell of our own"
        );
        assert_eq!(
            kind(&verdict_in(&state, silence, &pursuing(&state))),
            "cast_prohibition_live_window",
            "a card of a live combo the seat pursues"
        );

        let (mut state, silence, _, piece) = board(P0, Zone::Exile);
        cast_from_hand(&mut state, piece);
        assert_eq!(
            kind(&verdict_in(&state, silence, &pursuing(&state))),
            "cast_prohibition_empty_turn",
            "the combo's other piece is exiled: a dead combo"
        );

        let (mut state, silence, _, piece) = board(P1, Zone::Library);
        cast_from_hand(&mut state, piece);
        assert_eq!(
            kind(&verdict_for(&state, silence, &pursuing(&state), P1)),
            "cast_prohibition_empty_turn",
            "another seat's Silence does not read the deciding seat's combos"
        );

        let (mut state, silence, oracle, _) = board(P0, Zone::Library);
        state.stack.push_back(StackEntry {
            id: ObjectId(state.next_object_id),
            source_id: oracle,
            controller: P0,
            kind: engine::types::game_state::StackEntryKind::ActivatedAbility {
                source_id: oracle,
                ability: Box::new(engine::types::ability::ResolvedAbility::new(
                    Effect::GainLife {
                        amount: engine::types::ability::QuantityExpr::Fixed { value: 1 },
                        player: TargetFilter::Controller,
                    },
                    Vec::new(),
                    oracle,
                    P0,
                )),
            },
        });
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_live_window",
            "an ability of our own"
        );
    }

    /// A lone 1/1 is no attack worth covering; two of them are, and so is a
    /// lone 1/1 with infect.
    #[test]
    fn lone_one_power_attacker_does_not_justify_a_cast_prohibition() {
        let board = |attackers: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            for _ in 0..attackers {
                scenario.add_creature(P0, "Sentinel", 1, 1);
            }
            scenario.add_creature(P1, "Their Bear", 2, 2);
            (scenario.build().state().clone(), silence)
        };
        let (state, silence) = board(1);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
        let (state, silence) = board(2);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack"
        );
        let (mut state, silence) = board(1);
        let sentinel = *state
            .battlefield
            .iter()
            .find(|id| state.objects[id].name == "Sentinel")
            .expect("the lone attacker");
        state
            .objects
            .get_mut(&sentinel)
            .unwrap()
            .keywords
            .push(Keyword::Infect);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack",
            "infect turns one damage into poison"
        );

        let (mut state, silence) = board(1);
        state
            .objects
            .get_mut(&sentinel)
            .unwrap()
            .keywords
            .push(Keyword::Toxic(1));
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack",
            "toxic adds poison"
        );

        let (state, silence) = {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            let silence = scenario
                .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                .with_mana_cost(white(0))
                .id();
            scenario.add_creature_from_oracle(
                P0,
                "Sentinel",
                1,
                1,
                "Whenever this creature deals combat damage to a player, draw a card.",
            );
            scenario.add_creature(P1, "Their Bear", 2, 2);
            (scenario.build().state().clone(), silence)
        };
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack",
            "a combat-damage trigger of its own"
        );

        let (mut state, silence) = board(1);
        state.objects.get_mut(&sentinel).unwrap().is_commander = true;
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn",
            "reach guard: a commander far from 21 damage"
        );
        state
            .commander_damage
            .push(engine::types::game_state::CommanderDamageEntry {
                player: P1,
                commander: sentinel,
                damage: 20,
            });
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack",
            "the 21st point of commander damage (CR 903.10a)"
        );
    }

    /// Silence and one Plains for P0 at `phase` beside an opposing 2/2, with
    /// what `setup` adds; `setup` returns the AI's lone attacker. In a combat
    /// step that attacker is tapped and attacking P1.
    fn lone_attacker_board(
        phase: Phase,
        lands_in_hand: usize,
        setup: impl FnOnce(&mut GameScenario) -> ObjectId,
    ) -> (GameState, ObjectId, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(phase);
        scenario.add_basic_land(P0, ManaColor::White);
        let silence = scenario
            .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
            .with_mana_cost(white(0))
            .id();
        for _ in 0..lands_in_hand {
            scenario.add_land_to_hand(P0, "Plains");
        }
        scenario.add_creature(P1, "Their Bear", 2, 2);
        let attacker = setup(&mut scenario);
        let mut state = scenario.build().state().clone();
        if matches!(
            phase,
            Phase::DeclareAttackers | Phase::DeclareBlockers | Phase::CombatDamage
        ) {
            state.objects.get_mut(&attacker).unwrap().tapped = true;
            state.combat = Some(engine::game::combat::CombatState {
                attackers: vec![engine::game::combat::AttackerInfo::attacking_player(
                    attacker, P1,
                )],
                ..Default::default()
            });
        }
        (state, silence, attacker)
    }

    fn lone_attack_kind(phase: Phase, setup: impl FnOnce(&mut GameScenario) -> ObjectId) -> String {
        let (state, silence, _) = lone_attacker_board(phase, 0, setup);
        kind(&verdict(&state, silence)).to_string()
    }

    fn first_trigger_mode(state: &GameState, id: ObjectId) -> TriggerMode {
        state.objects[&id]
            .trigger_definitions
            .iter_unchecked()
            .next()
            .expect("parsed trigger")
            .definition
            .mode
            .clone()
    }

    const UNBLOCKED_SCOUT: &str = "Whenever Sneaky Scout attacks and isn't blocked, draw a card.";
    const ATTACKING_SCOUT: &str = "Whenever Sneaky Scout attacks, you gain 1 life.";
    const DAMAGING_SCOUT: &str =
        "Whenever Sneaky Scout deals combat damage to a player, draw a card.";

    /// CR 508.3a + CR 509.1h: a lone attacker too small to matter by damage
    /// still earns Silence's cover when its attack or its going unblocked
    /// pays off, even at zero power, until those triggers have fired.
    #[test]
    fn a_lone_attack_or_unblocked_payoff_earns_cover_before_it_fires() {
        let unblocked = |s: &mut GameScenario| {
            s.add_creature_from_oracle(P0, "Sneaky Scout", 1, 4, UNBLOCKED_SCOUT)
                .id()
        };
        let (state, _, scout) = lone_attacker_board(Phase::PreCombatMain, 0, unblocked);
        assert_eq!(
            first_trigger_mode(&state, scout),
            TriggerMode::AttackerUnblocked
        );
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, unblocked),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone_attack_kind(Phase::DeclareAttackers, unblocked),
            "cast_prohibition_covers_attack",
            "declared but not yet blocked: the unblocked trigger is still ahead"
        );
        assert_eq!(
            lone_attack_kind(Phase::DeclareBlockers, unblocked),
            "cast_prohibition_empty_turn",
            "once blockers are declared the unblocked trigger has fired"
        );

        let attacking = |s: &mut GameScenario| {
            s.add_creature_from_oracle(P0, "Sneaky Scout", 0, 4, ATTACKING_SCOUT)
                .id()
        };
        let (state, _, scout) = lone_attacker_board(Phase::PreCombatMain, 0, attacking);
        assert_eq!(first_trigger_mode(&state, scout), TriggerMode::Attacks);
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, attacking),
            "cast_prohibition_covers_attack",
            "an attack trigger pays off at zero power"
        );
        assert_eq!(
            lone_attack_kind(Phase::DeclareAttackers, attacking),
            "cast_prohibition_empty_turn",
            "the attack trigger fired at declaration"
        );
        let one_power_attacking = |s: &mut GameScenario| {
            s.add_creature_from_oracle(P0, "Sneaky Scout", 1, 1, ATTACKING_SCOUT)
                .id()
        };
        assert_eq!(
            lone_attack_kind(Phase::DeclareBlockers, one_power_attacking),
            "cast_prohibition_empty_turn"
        );
    }

    /// CR 510.1a + CR 120.8: a combat-damage payoff needs damage to be dealt,
    /// so a zero-power attacker's damage trigger or infect (CR 702.90b) earns
    /// no cover, while a one-power attacker's does until regular combat
    /// damage. A board trigger counts only when its source filter admits the
    /// attacker.
    #[test]
    fn a_lone_damage_payoff_earns_cover_only_with_damage_to_deal() {
        let damaging = |power: i32| {
            move |s: &mut GameScenario| {
                s.add_creature_from_oracle(P0, "Sneaky Scout", power, 4, DAMAGING_SCOUT)
                    .id()
            }
        };
        let (state, _, scout) = lone_attacker_board(Phase::PreCombatMain, 0, damaging(1));
        assert_eq!(first_trigger_mode(&state, scout), TriggerMode::DamageDone);
        for phase in [
            Phase::PreCombatMain,
            Phase::DeclareAttackers,
            Phase::DeclareBlockers,
        ] {
            assert_eq!(
                lone_attack_kind(phase, damaging(1)),
                "cast_prohibition_covers_attack",
                "{phase:?}"
            );
            assert_eq!(
                lone_attack_kind(phase, damaging(0)),
                "cast_prohibition_empty_turn",
                "{phase:?}"
            );
        }
        let infect = |power: i32| {
            move |s: &mut GameScenario| {
                s.add_creature(P0, "Ready Bear", power, 1)
                    .with_keyword(Keyword::Infect)
                    .id()
            }
        };
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, infect(1)),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, infect(0)),
            "cast_prohibition_empty_turn"
        );
        let watched_by = |text: &'static str| {
            lone_attack_kind(Phase::PreCombatMain, move |s: &mut GameScenario| {
                s.add_enchantment_from_oracle(P0, "Watcher", text);
                s.add_creature(P0, "Ready Bear", 1, 1).id()
            })
        };
        assert_eq!(
            watched_by(
                "Whenever a creature you control deals combat damage to a player, draw a card."
            ),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            watched_by(
                "Whenever a Dragon you control deals combat damage to a player, draw a card."
            ),
            "cast_prohibition_empty_turn"
        );
    }

    /// CR 702.86a + CR 702.83a + CR 702.83b + CR 702.130a: attack-payoff
    /// keywords count before attackers are declared — the attacker's own
    /// Annihilator, or Exalted on another permanent the AI controls, since the
    /// lone attacker attacks alone — and a block keyword until blockers are.
    #[test]
    fn a_lone_attack_keyword_payoff_earns_cover() {
        let annihilator = |s: &mut GameScenario| {
            s.add_creature(P0, "Ready Bear", 1, 1)
                .with_keyword(Keyword::Annihilator(1))
                .id()
        };
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, annihilator),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone_attack_kind(Phase::DeclareAttackers, annihilator),
            "cast_prohibition_empty_turn"
        );

        let exalted_beside = |s: &mut GameScenario| {
            s.add_creature(P0, "Sleepy Exemplar", 1, 1)
                .with_keyword(Keyword::Exalted)
                .with_summoning_sickness();
            s.add_creature(P0, "Ready Bear", 1, 1).id()
        };
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, exalted_beside),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone_attack_kind(Phase::DeclareAttackers, exalted_beside),
            "cast_prohibition_empty_turn",
            "Exalted triggered when the lone attacker was declared"
        );
        let exalted_opponent = |s: &mut GameScenario| {
            s.add_creature(P1, "Their Exemplar", 1, 1)
                .with_keyword(Keyword::Exalted);
            s.add_creature(P0, "Ready Bear", 1, 1).id()
        };
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, exalted_opponent),
            "cast_prohibition_empty_turn",
            "an opponent's Exalted pays the AI nothing"
        );

        let afflict = |s: &mut GameScenario| {
            s.add_creature(P0, "Ready Bear", 1, 1)
                .with_keyword(Keyword::Afflict(2))
                .id()
        };
        assert_eq!(
            lone_attack_kind(Phase::DeclareAttackers, afflict),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone_attack_kind(Phase::DeclareBlockers, afflict),
            "cast_prohibition_empty_turn"
        );
    }

    /// CR 603.2: an Equipment's or Aura's trigger on the AI's battlefield that
    /// watches the creature it is attached to pays off that creature's lone
    /// attack.
    #[test]
    fn an_attached_payoff_earns_a_lone_attacker_cover() {
        let attached = |text: &'static str, aura: bool| {
            let (mut state, silence, bear) =
                lone_attacker_board(Phase::PreCombatMain, 0, |s: &mut GameScenario| {
                    s.add_creature(P0, "Ready Bear", 1, 1).id()
                });
            let mut scenario = GameScenario::new();
            let attachment = if aura {
                scenario.add_enchantment_from_oracle(P0, "Aura", text).id()
            } else {
                scenario.add_artifact_from_oracle(P0, "Gear", text).id()
            };
            let built = scenario.build().state().clone();
            let mut object = built.objects[&attachment].clone();
            let id = ObjectId(state.next_object_id);
            state.next_object_id += 1;
            object.id = id;
            state.objects.insert(id, object);
            state.battlefield.push_back(id);
            engine::game::effects::attach::attach_to(&mut state, id, bear);
            kind(&verdict(&state, silence)).to_string()
        };
        assert_eq!(
            attached(
                "Whenever equipped creature deals combat damage to a player, draw a card.\nEquip {2}",
                false
            ),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            attached(
                "Enchant creature\nWhenever enchanted creature attacks, draw a card.",
                true
            ),
            "cast_prohibition_covers_attack"
        );
    }

    /// A lone vanilla one-power attacker earns no cover, and neither does a
    /// board trigger whose filter refuses the attacker or that the AI does
    /// not control.
    #[test]
    fn a_lone_attack_without_a_payoff_of_the_ais_earns_no_cover() {
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, |s: &mut GameScenario| {
                s.add_creature(P0, "Ready Bear", 1, 1).id()
            }),
            "cast_prohibition_empty_turn"
        );
        let with_watcher = |owner: PlayerId, text: &'static str| {
            lone_attack_kind(Phase::PreCombatMain, move |s: &mut GameScenario| {
                s.add_enchantment_from_oracle(owner, "Watcher", text);
                s.add_creature(P0, "Ready Bear", 1, 1).id()
            })
        };
        const ANY_ATTACKER: &str = "Whenever a creature attacks, you gain 1 life.";
        assert_eq!(
            with_watcher(P0, ANY_ATTACKER),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            with_watcher(P0, "Whenever a creature you control attacks, draw a card."),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            with_watcher(P1, ANY_ATTACKER),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            with_watcher(P0, "Whenever a Dragon you control attacks, draw a card."),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            with_watcher(
                P0,
                "Whenever a creature an opponent controls attacks, draw a card."
            ),
            "cast_prohibition_empty_turn"
        );
    }

    /// The lone attacker's board walk spends the shared scan budget: run out
    /// before reaching a payoff and the prohibition is left unassessed.
    #[test]
    fn a_lone_attack_walk_past_the_scan_budget_is_left_unassessed() {
        let watched = |s: &mut GameScenario| {
            let bear = s.add_creature(P0, "Ready Bear", 1, 1).id();
            s.add_enchantment_from_oracle(
                P0,
                "Watcher",
                "Whenever a creature you control attacks, draw a card.",
            );
            bear
        };
        let (state, silence, _) = lone_attacker_board(Phase::PreCombatMain, 0, watched);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack"
        );
        // Silence and 126 lands fill 127 of the 128 scans before the walk.
        let (state, silence, _) = lone_attacker_board(Phase::PreCombatMain, 126, watched);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_unassessed"
        );
    }

    /// CR 602.2 + CR 113.8: an opponent's permanent whose draw the AI may
    /// activate is a follow-up when the lands pay it beside the prohibition:
    /// a Plains and a Mountain do, one Plains doesn't, and a sorcery-speed
    /// one doesn't in the end step (CR 602.5d). A draw only its controller may
    /// activate, even beside one the AI may, or one that sacrifices the
    /// opponent's permanent (CR 701.21a), is no follow-up of the AI's; nor is
    /// the opponent's cast payoff, whose trigger is its own (CR 603.2).
    #[test]
    fn an_opponent_s_activation_the_ai_may_use_is_a_follow_up() {
        const GOAT: &str = "{1}: Draw a card. Gain control of this creature and put a -1/-1 counter on it. Only your opponents may activate this ability and only as a sorcery.";
        let kind_in =
            |phase: Phase, mountain: bool, creature: bool, owner: PlayerId, text: &'static str| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(phase);
                scenario.add_basic_land(P0, ManaColor::White);
                if mountain {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                let silence = scenario
                    .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
                    .with_mana_cost(white(0))
                    .id();
                if creature {
                    scenario
                        .add_creature_from_oracle(owner, "Oft-Nabbed Goat", 1, 1, text)
                        .with_summoning_sickness();
                } else {
                    scenario.add_artifact_from_oracle(owner, "Shared Relic", text);
                }
                let state = scenario.build().state().clone();
                kind(&verdict(&state, silence)).to_string()
            };
        let kind_with = |mountain: bool, creature: bool, text: &'static str| {
            kind_in(Phase::PreCombatMain, mountain, creature, P1, text)
        };
        assert_eq!(kind_with(true, true, GOAT), "cast_prohibition_follow_up");
        assert_eq!(kind_with(false, true, GOAT), "cast_prohibition_empty_turn");
        assert_eq!(
            kind_with(true, false, "{1}: Draw a card."),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            kind_with(
                true,
                false,
                "{1}, Sacrifice this artifact: Draw a card. Any player may activate this ability."
            ),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            kind_with(
                true,
                false,
                "{1}: Draw a card. Any player may activate this ability."
            ),
            "cast_prohibition_follow_up"
        );
        assert_eq!(
            kind_in(Phase::End, true, true, P1, GOAT),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            kind_in(
                Phase::End,
                true,
                false,
                P1,
                "{1}: Draw a card. Any player may activate this ability."
            ),
            "cast_prohibition_follow_up"
        );
        assert_eq!(
            kind_with(
                true,
                false,
                "{1}: Draw a card.\n{5}: You gain 1 life. Any player may activate this ability."
            ),
            "cast_prohibition_empty_turn"
        );
        const PAYOFF: &str = "Whenever you cast a spell, draw a card.\n{5}: You gain 1 life. Any player may activate this ability.";
        assert_eq!(
            kind_in(Phase::PreCombatMain, true, false, P0, PAYOFF),
            "cast_prohibition_cast_payoff",
            "reach guard: the payoff is read on the AI's own permanent"
        );
        assert_eq!(
            kind_with(true, false, PAYOFF),
            "cast_prohibition_empty_turn"
        );
    }

    /// Silence and one Plains for P0 in its precombat main phase among
    /// `players`, with a lone 1/1 attacker printed with `oracle`; `adjust`
    /// then changes the state.
    fn printed_lone_attack_kind(
        players: u8,
        oracle: &str,
        adjust: impl FnOnce(&mut GameState),
    ) -> String {
        let mut scenario = GameScenario::new_n_player(players, 42);
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::White);
        let silence = scenario
            .add_spell_to_hand_from_oracle(P0, "Silence", true, SILENCE_ORACLE)
            .with_mana_cost(white(0))
            .id();
        scenario.add_creature(P1, "Their Bear", 2, 2);
        let attacker = scenario
            .add_creature_from_oracle(P0, "Lone Striker", 1, 1, oracle)
            .id();
        let mut state = scenario.build().state().clone();
        assert!(
            state.objects[&attacker]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == TriggerMode::Attacks),
            "reach guard: {oracle} installs an attack trigger"
        );
        adjust(&mut state);
        kind(&verdict(&state, silence)).to_string()
    }

    /// CR 702.116a + CR 702.105a + CR 702.91a + CR 702.134a + CR 702.149a: a
    /// printed keyword's own attack trigger is weighed by the keyword, not as
    /// any attack trigger. Myriad pays off only beside a second opponent;
    /// Dethrone only against an opponent with the most life, tied included;
    /// Battle cry, Mentor and Training never for a lone attacker.
    #[test]
    fn a_lone_attacker_s_keyword_triggers_are_weighed_by_their_keyword() {
        assert_eq!(
            printed_lone_attack_kind(2, "Myriad", |_| {}),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            printed_lone_attack_kind(3, "Myriad", |_| {}),
            "cast_prohibition_covers_attack"
        );
        let dethrone = |ai_life: i32, their_life: i32| {
            printed_lone_attack_kind(2, "Dethrone", |state| {
                state.players[0].life = ai_life;
                state.players[1].life = their_life;
            })
        };
        assert_eq!(dethrone(25, 20), "cast_prohibition_empty_turn");
        assert_eq!(dethrone(20, 20), "cast_prohibition_covers_attack");
        assert_eq!(dethrone(20, 25), "cast_prohibition_covers_attack");
        for keyword in ["Battle cry", "Mentor", "Training"] {
            assert_eq!(
                printed_lone_attack_kind(2, keyword, |_| {}),
                "cast_prohibition_empty_turn",
                "{keyword}"
            );
        }
    }

    /// CR 603.4 + CR 506.5: a trigger's condition is read for the lone
    /// attack. "Attacks alone" holds; "and at least two other creatures
    /// attack" doesn't; a condition the attack can't settle beforehand
    /// isn't counted.
    #[test]
    fn a_lone_attack_trigger_counts_only_when_its_condition_holds_alone() {
        let with_text = |text: &'static str| {
            lone_attack_kind(Phase::PreCombatMain, move |s: &mut GameScenario| {
                s.add_creature_from_oracle(P0, "Sneaky Scout", 1, 1, text)
                    .id()
            })
        };
        let (state, _, scout) =
            lone_attacker_board(Phase::PreCombatMain, 0, |s: &mut GameScenario| {
                s.add_creature_from_oracle(
                    P0,
                    "Sneaky Scout",
                    1,
                    1,
                    "Whenever Sneaky Scout and at least two other creatures attack, draw a card.",
                )
                .id()
            });
        let trigger = state.objects[&scout]
            .trigger_definitions
            .iter_unchecked()
            .next()
            .expect("parsed trigger")
            .definition
            .clone();
        assert!(
            matches!(
                trigger.condition,
                Some(TriggerCondition::MinCoAttackers { minimum: 2, .. })
            ),
            "reach guard: {:?}",
            trigger.condition
        );
        assert_eq!(
            with_text(
                "Whenever Sneaky Scout and at least two other creatures attack, draw a card."
            ),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            with_text("Whenever Sneaky Scout attacks alone, draw a card."),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            with_text("Whenever Sneaky Scout attacks, if you have 30 or more life, draw a card."),
            "cast_prohibition_empty_turn"
        );
    }

    /// The opposing creature on `state`'s battlefield.
    fn their_creature(state: &GameState) -> ObjectId {
        *state
            .battlefield
            .iter()
            .find(|id| {
                let object = &state.objects[id];
                object.controller == P1
                    && object.card_types.core_types.contains(&CoreType::Creature)
            })
            .expect("an opposing creature")
    }

    /// The lone attacker of `state`'s combat, blocked by the opposing
    /// creature (CR 509.1h).
    fn blocked_by_their_creature(state: &mut GameState, attacker: ObjectId) {
        let blocker = their_creature(state);
        let combat = state.combat.as_mut().expect("combat");
        combat.attackers[0].blocked = true;
        combat.blocker_assignments.insert(attacker, vec![blocker]);
    }

    /// `setup`'s lone attacker in the declare blockers step, unblocked and
    /// then blocked by the opposing 2/2.
    fn unblocked_then_blocked(
        setup: impl Fn(&mut GameScenario) -> ObjectId,
        adjust: impl Fn(&mut GameState, ObjectId),
    ) -> (String, String) {
        let (mut state, silence, attacker) = lone_attacker_board(Phase::DeclareBlockers, 0, setup);
        adjust(&mut state, attacker);
        let unblocked = kind(&verdict(&state, silence)).to_string();
        blocked_by_their_creature(&mut state, attacker);
        (unblocked, kind(&verdict(&state, silence)).to_string())
    }

    /// CR 510.1c + CR 509.1h: a blocked attacker deals a player no combat
    /// damage, so toxic, Renown, a player combat-damage trigger and lethal
    /// commander damage pay off only while it is unblocked; a trigger on its
    /// combat damage to a creature pays off only once it is blocked.
    #[test]
    fn a_blocked_lone_attacker_earns_no_player_damage_cover() {
        let keyworded = |keyword: Keyword| {
            move |s: &mut GameScenario| {
                s.add_creature(P0, "Ready Bear", 1, 1)
                    .with_keyword(keyword.clone())
                    .id()
            }
        };
        let covered_then_not = (
            "cast_prohibition_covers_attack".to_string(),
            "cast_prohibition_empty_turn".to_string(),
        );
        assert_eq!(
            unblocked_then_blocked(keyworded(Keyword::Toxic(1)), |_, _| {}),
            covered_then_not
        );
        assert_eq!(
            unblocked_then_blocked(keyworded(Keyword::Renown(1)), |_, _| {}),
            covered_then_not
        );
        assert_eq!(
            unblocked_then_blocked(
                |s: &mut GameScenario| {
                    s.add_creature_from_oracle(P0, "Sneaky Scout", 1, 4, DAMAGING_SCOUT)
                        .id()
                },
                |_, _| {}
            ),
            covered_then_not
        );
        assert_eq!(
            unblocked_then_blocked(
                |s: &mut GameScenario| s.add_creature(P0, "Ready Bear", 1, 1).id(),
                |state, attacker| {
                    state.objects.get_mut(&attacker).unwrap().is_commander = true;
                    state
                        .commander_damage
                        .push(engine::types::game_state::CommanderDamageEntry {
                            player: P1,
                            commander: attacker,
                            damage: 20,
                        });
                }
            ),
            covered_then_not
        );
        assert_eq!(
            unblocked_then_blocked(
                |s: &mut GameScenario| {
                    s.add_creature_from_oracle(
                        P0,
                        "Sneaky Scout",
                        1,
                        4,
                        "Whenever Sneaky Scout deals combat damage to a creature, draw a card.",
                    )
                    .id()
                },
                |_, _| {}
            ),
            (
                "cast_prohibition_empty_turn".to_string(),
                "cast_prohibition_covers_attack".to_string()
            )
        );
        // CR 702.19b: trample carries damage past a blocker already dealt
        // lethal damage to the player.
        assert_eq!(
            unblocked_then_blocked(
                |s: &mut GameScenario| {
                    s.add_creature(P0, "Ready Bear", 1, 1)
                        .with_keyword(Keyword::Toxic(1))
                        .with_keyword(Keyword::Trample)
                        .id()
                },
                |state, _| {
                    let blocker = their_creature(state);
                    state.objects.get_mut(&blocker).unwrap().damage_marked = 2;
                }
            ),
            (
                "cast_prohibition_covers_attack".to_string(),
                "cast_prohibition_covers_attack".to_string()
            )
        );
        assert_eq!(
            unblocked_then_blocked(
                |s: &mut GameScenario| {
                    s.add_creature(P0, "Ready Bear", 1, 1)
                        .with_keyword(Keyword::Toxic(1))
                        .with_keyword(Keyword::Trample)
                        .id()
                },
                |_, _| {}
            ),
            covered_then_not
        );
    }

    /// CR 508.1b + CR 510.1a: a lone attacker at a planeswalker deals no
    /// player combat damage, so its toxic earns no cover there.
    #[test]
    fn a_lone_attacker_at_a_planeswalker_earns_no_player_damage_cover() {
        let (mut state, silence, _) =
            lone_attacker_board(Phase::DeclareBlockers, 0, |s: &mut GameScenario| {
                s.add_planeswalker_from_oracle(
                    P1,
                    "Their Walker",
                    "Ajani",
                    3,
                    "+1: You gain 1 life.",
                );
                s.add_creature(P0, "Ready Bear", 1, 1)
                    .with_keyword(Keyword::Toxic(1))
                    .id()
            });
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack"
        );
        let walker = *state
            .battlefield
            .iter()
            .find(|id| {
                state.objects[id]
                    .card_types
                    .core_types
                    .contains(&CoreType::Planeswalker)
            })
            .expect("planeswalker");
        state.combat.as_mut().unwrap().attackers[0].attack_target =
            AttackTarget::Planeswalker(walker);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
    }

    /// CR 702.7b + CR 510.4: once first-strike combat damage is dealt, a
    /// first striker without double strike has no combat damage left, so
    /// neither its power nor its toxic earns cover.
    #[test]
    fn a_first_striker_after_its_damage_earns_no_cover() {
        for (power, toxic, double_strike) in [(2, false, false), (1, true, false), (1, true, true)]
        {
            let (mut state, silence, _) =
                lone_attacker_board(Phase::CombatDamage, 0, |s: &mut GameScenario| {
                    let mut bear = s.add_creature(P0, "Ready Bear", power, 1);
                    bear.with_keyword(Keyword::FirstStrike);
                    if toxic {
                        bear.with_keyword(Keyword::Toxic(1));
                    }
                    if double_strike {
                        bear.with_keyword(Keyword::DoubleStrike);
                    }
                    bear.id()
                });
            assert_eq!(
                kind(&verdict(&state, silence)),
                "cast_prohibition_covers_attack"
            );
            state.combat.as_mut().unwrap().first_strike_done = true;
            // CR 702.4d: double strike beside first strike still deals
            // damage in the regular step.
            let expected = if double_strike {
                "cast_prohibition_covers_attack"
            } else {
                "cast_prohibition_empty_turn"
            };
            assert_eq!(kind(&verdict(&state, silence)), expected);
        }
    }

    /// CR 120.1 + CR 603.2c: a damage trigger with an amount threshold needs
    /// that much damage, so "3 or more" earns a one-power attacker no cover,
    /// while the same trigger with no threshold does.
    #[test]
    fn a_damage_threshold_beyond_the_attack_earns_no_cover() {
        const THRESHOLD: &str =
            "Whenever Sneaky Scout deals 3 or more damage to an opponent, draw a card.";
        let (state, silence, scout) =
            lone_attacker_board(Phase::PreCombatMain, 0, |s: &mut GameScenario| {
                s.add_creature_from_oracle(P0, "Sneaky Scout", 1, 4, THRESHOLD)
                    .id()
            });
        assert!(
            state.objects[&scout]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.damage_amount.is_some()),
            "reach guard: the threshold parses"
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, |s: &mut GameScenario| {
                s.add_creature_from_oracle(
                    P0,
                    "Sneaky Scout",
                    1,
                    4,
                    "Whenever Sneaky Scout deals damage to an opponent, draw a card.",
                )
                .id()
            }),
            "cast_prohibition_covers_attack"
        );
    }

    /// CR 508.1b + CR 508.3a: an attack trigger whose attack-target filter
    /// names another kind of target doesn't fire for a lone attack on a
    /// player: "whenever you attack" narrowed to planeswalkers, or "attacks a
    /// battle". Once declared, "attacks a player and isn't blocked" pays off
    /// for an attack on a player and not on a planeswalker.
    #[test]
    fn an_attack_trigger_on_another_attack_target_earns_no_cover() {
        let you_attack = |filter: Option<AttackTargetFilter>| {
            lone_attack_kind(Phase::PreCombatMain, move |s: &mut GameScenario| {
                let mut trigger = TriggerDefinition::new(TriggerMode::YouAttack);
                trigger.attack_target_filter = filter;
                s.add_enchantment_from_oracle(P0, "Watcher", "")
                    .with_trigger_definition(trigger);
                s.add_creature(P0, "Ready Bear", 1, 1).id()
            })
        };
        assert_eq!(you_attack(None), "cast_prohibition_covers_attack");
        assert_eq!(
            you_attack(Some(AttackTargetFilter::Player)),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            you_attack(Some(AttackTargetFilter::Planeswalker { subtype: None })),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            lone_attack_kind(Phase::PreCombatMain, |s: &mut GameScenario| {
                s.add_creature_from_oracle(
                    P0,
                    "Sneaky Scout",
                    1,
                    1,
                    "Whenever Sneaky Scout attacks a battle, draw a card.",
                )
                .id()
            }),
            "cast_prohibition_empty_turn"
        );

        const AT_A_PLAYER: &str =
            "Whenever Sneaky Scout attacks a player and isn't blocked, draw a card.";
        let (mut state, silence, scout) =
            lone_attacker_board(Phase::DeclareAttackers, 0, |s: &mut GameScenario| {
                s.add_planeswalker_from_oracle(
                    P1,
                    "Their Walker",
                    "Ajani",
                    3,
                    "+1: You gain 1 life.",
                );
                s.add_creature_from_oracle(P0, "Sneaky Scout", 1, 1, AT_A_PLAYER)
                    .id()
            });
        let parsed = state.objects[&scout]
            .trigger_definitions
            .iter_unchecked()
            .next()
            .expect("reach guard: the trigger parses")
            .definition
            .clone();
        assert!(
            parsed.attack_target_filter == Some(AttackTargetFilter::Player),
            "reach guard: {:?}",
            parsed.attack_target_filter
        );
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_covers_attack"
        );
        let walker = *state
            .battlefield
            .iter()
            .find(|id| {
                state.objects[id]
                    .card_types
                    .core_types
                    .contains(&CoreType::Planeswalker)
            })
            .expect("planeswalker");
        state.combat.as_mut().unwrap().attackers[0].attack_target =
            AttackTarget::Planeswalker(walker);
        assert_eq!(
            kind(&verdict(&state, silence)),
            "cast_prohibition_empty_turn"
        );

        // The same unblocked trigger filtered to what the attacker attacks
        // covers it: a planeswalker, then a battle.
        let walker_of = |state: &GameState| {
            *state
                .battlefield
                .iter()
                .find(|id| {
                    state.objects[id]
                        .card_types
                        .core_types
                        .contains(&CoreType::Planeswalker)
                })
                .expect("planeswalker")
        };
        for filter in [
            AttackTargetFilter::Planeswalker { subtype: None },
            AttackTargetFilter::Battle,
        ] {
            let is_battle = filter == AttackTargetFilter::Battle;
            let mut trigger = parsed.clone();
            trigger.attack_target_filter = Some(filter);
            let (mut filtered, silence, _) =
                lone_attacker_board(Phase::DeclareAttackers, 0, |s: &mut GameScenario| {
                    s.add_planeswalker_from_oracle(
                        P1,
                        "Their Walker",
                        "Ajani",
                        3,
                        "+1: You gain 1 life.",
                    );
                    s.add_creature(P0, "Sneaky Scout", 1, 1)
                        .with_trigger_definition(trigger)
                        .id()
                });
            let attacked = walker_of(&filtered);
            filtered.combat.as_mut().unwrap().attackers[0].attack_target = if is_battle {
                AttackTarget::Battle(attacked)
            } else {
                AttackTarget::Planeswalker(attacked)
            };
            assert_eq!(
                kind(&verdict(&filtered, silence)),
                "cast_prohibition_covers_attack"
            );
        }
    }

    /// Makes `payoff`'s first trigger a delayed trigger of its controller's
    /// waiting for that event this turn (CR 603.7a), as a resolved spell's
    /// "this turn" trigger would be, and puts `payoff` in the graveyard.
    fn make_delayed(state: &mut GameState, payoff: ObjectId) {
        use engine::types::ability::DelayedTriggerCondition;
        use engine::types::game_state::DelayedTrigger;

        state.battlefield.retain(|id| *id != payoff);
        let obj = state.objects.get_mut(&payoff).unwrap();
        obj.zone = Zone::Graveyard;
        let controller = obj.controller;
        let trigger = obj
            .trigger_definitions
            .iter_unchecked()
            .next()
            .expect("parsed trigger")
            .definition
            .clone();
        let resolved = engine::game::ability_utils::build_resolved_from_def(
            trigger
                .execute
                .as_deref()
                .expect("reach guard: the trigger does something"),
            payoff,
            controller,
        );
        state.delayed_triggers.push(DelayedTrigger::new(
            DelayedTriggerCondition::WheneverEvent {
                trigger: Box::new(trigger),
                expiry: Default::default(),
            },
            Box::new(resolved),
            controller,
            payoff,
            false,
        ));
    }

    /// Moves `payoff` to the command zone, an emblem when `is_emblem`.
    fn make_command_zone(state: &mut GameState, payoff: ObjectId, is_emblem: bool) {
        state.battlefield.retain(|id| *id != payoff);
        state.command_zone.push_back(payoff);
        let obj = state.objects.get_mut(&payoff).unwrap();
        obj.zone = Zone::Command;
        obj.is_emblem = is_emblem;
    }

    /// Silence's verdict on one Plains beside an enchantment of
    /// `controller`'s with `text`, moved off the battlefield by `place`.
    fn moved_payoff_kind(
        controller: engine::types::player::PlayerId,
        text: &str,
        place: impl FnOnce(&mut GameState, ObjectId),
    ) -> &'static str {
        let (mut state, silence) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        let payoff = create_payoff(&mut state, controller, text);
        place(&mut state, payoff);
        kind(&verdict(&state, silence))
    }

    /// Adds an enchantment of `controller`'s with `text` to `state`.
    fn create_payoff(
        state: &mut GameState,
        controller: engine::types::player::PlayerId,
        text: &str,
    ) -> ObjectId {
        let mut scenario = GameScenario::new();
        let built_id = scenario
            .add_enchantment_from_oracle(controller, "Lasting Boon", text)
            .id();
        let template = scenario.build().state().objects[&built_id].clone();
        let id = ObjectId(
            state
                .objects
                .keys()
                .map(|id| id.0)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        let mut obj = template;
        obj.id = id;
        state.objects.insert(id, obj);
        state.battlefield.push_back(id);
        id
    }

    const INSTANT_DRAW: &str = "Whenever you cast an instant spell, draw a card.";
    const ANY_INSTANT_DRAW: &str = "Whenever a player casts an instant spell, you draw a card.";
    const INSTANT_COPY: &str = "Whenever you cast an instant spell, copy that spell.";

    /// CR 603.7a + CR 707.10: a delayed trigger of the AI's that draws a card
    /// on each instant it casts this turn pays off casting Silence, so Silence
    /// is kept. One that only copies the spell copies a prohibition that
    /// stops nothing more, and one of an opponent's is theirs, even when the
    /// AI's own cast sets it off: Silence is rejected into the empty turn.
    #[test]
    fn a_delayed_cast_payoff_keeps_the_prohibition() {
        assert_eq!(
            moved_payoff_kind(P0, INSTANT_DRAW, make_delayed),
            "cast_prohibition_cast_payoff"
        );
        let (mut state, _) = prohibition_board("Silence", SILENCE_ORACLE, 1, false, false);
        let copier = create_payoff(&mut state, P0, INSTANT_COPY);
        make_delayed(&mut state, copier);
        let resolution = DelayedResolution::read(&state.delayed_triggers[0].ability);
        assert!(
            resolution.copies && !resolution.does_more,
            "reach guard: the trigger only copies the spell"
        );
        assert_eq!(
            moved_payoff_kind(P0, INSTANT_COPY, make_delayed),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            moved_payoff_kind(P1, INSTANT_DRAW, make_delayed),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            moved_payoff_kind(P1, ANY_INSTANT_DRAW, make_delayed),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            moved_payoff_kind(P0, ANY_INSTANT_DRAW, make_delayed),
            "cast_prohibition_cast_payoff"
        );
    }

    /// CR 114.4: an emblem of the AI's that draws a card on each instant it
    /// casts pays off casting Silence. Another player's emblem, or an object
    /// of the AI's there that is no emblem and states no command-zone
    /// function (CR 113.6b), doesn't.
    #[test]
    fn a_command_zone_cast_payoff_keeps_the_prohibition() {
        let emblem = |state: &mut GameState, payoff| make_command_zone(state, payoff, true);
        let not_emblem = |state: &mut GameState, payoff| make_command_zone(state, payoff, false);
        assert_eq!(
            moved_payoff_kind(P0, INSTANT_DRAW, emblem),
            "cast_prohibition_cast_payoff"
        );
        assert_eq!(
            moved_payoff_kind(P1, INSTANT_DRAW, emblem),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            moved_payoff_kind(P0, INSTANT_DRAW, not_emblem),
            "cast_prohibition_empty_turn"
        );
    }

    const COMBAT_DAMAGE_DRAW: &str =
        "Whenever a creature you control deals combat damage to a player, draw a card.";
    const ANY_COMBAT_DAMAGE_DRAW: &str =
        "Whenever a creature deals combat damage to a player, you draw a card.";

    /// CR 603.7a + CR 510.1a: a lone one-power attacker is too small to cover
    /// by its damage alone, but a delayed trigger of the AI's that draws on
    /// its combat damage this turn, or an emblem of the AI's that does,
    /// earns it Silence's cover. An opponent's delayed trigger or emblem
    /// draws its controller a card, even on the AI's creature's damage, and
    /// doesn't.
    #[test]
    fn a_delayed_or_emblem_combat_payoff_covers_a_lone_attack() {
        let lone = |place: &dyn Fn(&mut GameState, ObjectId), controller, text: &str| {
            let (mut state, silence, _) = lone_attacker_board(Phase::PreCombatMain, 0, |s| {
                s.add_creature(P0, "Lone Scout", 1, 4).id()
            });
            let payoff = create_payoff(&mut state, controller, text);
            place(&mut state, payoff);
            kind(&verdict(&state, silence))
        };
        let emblem = |state: &mut GameState, payoff| make_command_zone(state, payoff, true);
        assert_eq!(
            lone(
                &|state, payoff| state.battlefield.retain(|id| *id != payoff),
                P0,
                COMBAT_DAMAGE_DRAW,
            ),
            "cast_prohibition_empty_turn",
            "reach guard: the lone attacker alone earns no cover"
        );
        assert_eq!(
            lone(&make_delayed, P0, COMBAT_DAMAGE_DRAW),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone(&emblem, P0, COMBAT_DAMAGE_DRAW),
            "cast_prohibition_covers_attack"
        );
        assert_eq!(
            lone(&make_delayed, P0, ANY_COMBAT_DAMAGE_DRAW),
            "cast_prohibition_covers_attack",
            "reach guard: the AI's own trigger on any creature's damage"
        );
        assert_eq!(
            lone(&make_delayed, P1, ANY_COMBAT_DAMAGE_DRAW),
            "cast_prohibition_empty_turn"
        );
        assert_eq!(
            lone(&emblem, P1, ANY_COMBAT_DAMAGE_DRAW),
            "cast_prohibition_empty_turn"
        );
    }
}
