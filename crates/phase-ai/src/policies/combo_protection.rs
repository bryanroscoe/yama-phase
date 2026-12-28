//! Keep protection for the turn a combo goes off.
//!
//! A seat that holds every card of a combo it rehearsed and won with
//! ([`crate::combo::plan`]) is waiting only for the turn it plays the line. The
//! line itself assumes every opponent passes (CR 117.3d), so what keeps it alive
//! when one does not is the seat's own protection: a counterspell (CR 701.6a),
//! or a spell that gives its permanents hexproof, shroud, indestructible or
//! protection (CR 702.11b, CR 702.18a, CR 702.12b, CR 702.16a). Spent the turn
//! before on an opposing creature, it is gone when the line needs it.
//!
//! So while such a combo is complete, and its cards still to be cast cost no
//! more than one mana beyond what the seat's mana sources make, this policy
//! rejects casting a protection card, unless:
//!
//! - an opponent's spell or ability on the stack would counter, destroy, exile,
//!   bounce, sacrifice, damage or take control of one of the combo's cards: a
//!   permanent of the seat's, or a spell or ability of the seat's on the stack
//!   (this is what the card is kept for). That covers one aimed at the card by
//!   target (a theft spell, or an Aura that gives its controller the permanent
//!   it enchants: CR 303.4a, CR 613.1b), and one that names no target: destroy,
//!   exile, bounce, damage or take all of a kind (CR 701.8a, CR 406.1,
//!   CR 120.3), or the seat sacrificing one of a kind, alone or as one of each
//!   player or each opponent (CR 701.21a). It covers the opponents' -X/-X
//!   effects, Auras among them, and -1/-1 counters too, aimed or on all of a
//!   kind, once together
//!   they would kill a creature of the combo: its toughness brought to 0 or
//!   less (CR 704.5f), or to the damage already marked on it (CR 704.5g); or
//! - the seat loses without it ([`combat_or_stack_threatens_loss`]): the
//!   opponents' spells and abilities on the stack and the creatures attacking
//!   the seat, together, would cost it its life (CR 120.3a, CR 119.3,
//!   CR 510.1a, CR 104.3b), with an amount only resolution decides (an X not
//!   yet chosen) taken as lethal; poison it out (CR 120.3b, CR 120.3g,
//!   CR 104.3d) or deal
//!   it lethal commander damage (CR 903.10a); or one makes the seat lose the
//!   game (CR 104.3e) or an opponent win it (CR 104.2b, CR 104.1).
//!
//! A rejection, not a score: at an ordinary root decision the search weighs a
//! policy score at a tenth of the position it leads to, at a stack response at
//! 0.35, and the exceptions are what make a rejection safe.
//!
//! Only the deciding seat's own pursuit is read ([`crate::context::AiContext::pursuit`]):
//! its own hand and the stack, never another seat's hidden cards or rehearsal.
//! A seat with no complete combo, and every seat without a catalog, decides as
//! it did without this policy.

use std::borrow::Cow;

use engine::game::combat_damage::forecast_defender_damage;
use engine::game::commander::commander_lethal_headroom;
use engine::game::effects::pump::{pt_change, pump_all_affected_objects};
use engine::game::effects::stack_reach::stack_entry_node_reach;
use engine::game::effects::{matches_player_scope, resolve_player_for_context_ref};
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::game::lethal_damage::is_destroyed_by_lethal_damage;
use engine::game::players::poison_loss_measure;
use engine::game::quantity::{resolve_quantity, resolve_quantity_with_targets};
use engine::types::ability::{
    AbilityKind, ContinuousModification, ControllerRef, Effect, FilterProp, PreventionScope,
    PtValue, QuantityExpr, ResolvedAbility, TargetFilter, TargetRef, TypeFilter,
};
use engine::types::attack_target::AttackTarget;
use engine::types::card_type::CoreType;
use engine::types::game_state::{GameState, StackEntry, StackEntryKind};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::player::{Player, PlayerId};
use engine::types::zones::Zone;

use crate::ability_chain::collect_chain_effects;
use crate::features::DeckFeatures;

use super::context::{collect_resolved_abilities, PolicyContext};
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use super::self_protection_classify::is_self_protection_effect;
use super::stack_awareness::{judged_reaches, nodes_acting_on, removes_or_damages};

pub struct ComboProtectionReservePolicy;

impl TacticalPolicy for ComboProtectionReservePolicy {
    fn id(&self) -> PolicyId {
        PolicyId::ComboProtectionReserve
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[DecisionKind::CastSpell]
    }

    fn activation(
        &self,
        _features: &DeckFeatures,
        _state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        // Whether a combo is complete is the session's to say, in `verdict`; a
        // seat with none gets a neutral verdict there.
        // activation-constant: a rejection carries no weight to scale.
        Some(1.0)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        // Every way of casting a card, not only from hand.
        let Some(object) = crate::cast_facts::cast_object_for_action(
            ctx.state,
            &ctx.candidate.action,
            ctx.ai_player,
        ) else {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_not_a_cast"));
        };
        // Card-local first: most casts are not protection.
        if !is_protection(object) {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_not_protection"));
        }
        // The view answers for the deciding seat only; another seat's cast (an
        // opponent node inside the search) finds no complete combo.
        if ctx.ai_player != ctx.context.player {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_other_seat"));
        }
        let complete = ctx.context.pursuit.complete_cards(ctx.state);
        if complete.is_empty() {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_no_complete_combo"));
        }
        if combo_card_threatened(ctx.state, ctx.ai_player, &complete) {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_answers_threat"));
        }
        if combat_or_stack_threatens_loss(ctx.state, ctx.ai_player) {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_survival"));
        }
        PolicyVerdict::reject(
            PolicyReason::new("combo_protection_reserved")
                .with_fact("complete_cards", complete.len() as i64),
        )
    }
}

/// Whether `object` is protection a seat can hold for the turn its combo goes
/// off: a counterspell ([`is_counter_protection`]) or a spell that protects its
/// permanents ([`is_permanent_protection`]).
pub(crate) fn is_protection(object: &GameObject) -> bool {
    is_counter_protection(object) || is_permanent_protection(object)
}

/// Whether `object` is a counterspell (CR 701.6a) the seat may cast at instant
/// speed that can counter the spells a combo line casts: one whose target may
/// be a noncreature spell ([`counters_noncreature_spells`]). One that counters
/// only creature spells (Essence Scatter) or only abilities (Stifle) is not
/// kept. Protection for a spell of the line, and for a permanent against an
/// answer that is itself a spell. Structural, by the card's own abilities.
pub(crate) fn is_counter_protection(object: &GameObject) -> bool {
    at_instant_speed(object)
        && spell_effects(object).any(|effect| match effect {
            Effect::Counter { target, .. } => counters_noncreature_spells(target),
            _ => false,
        })
}

/// Whether a counterspell over `filter` may target a noncreature spell
/// (CR 115.1): any spell, or a type of spell that is not only creatures.
fn counters_noncreature_spells(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::Any | TargetFilter::StackSpell | TargetFilter::Not { .. } => true,
        TargetFilter::Typed(typed) => {
            typed.type_filters.is_empty()
                || typed
                    .type_filters
                    .iter()
                    .any(|type_filter| !matches!(type_filter, TypeFilter::Creature))
        }
        TargetFilter::And { filters } => filters.iter().all(counters_noncreature_spells),
        TargetFilter::Or { filters } => filters.iter().any(counters_noncreature_spells),
        // An ability (CR 113.1), or a particular object, player or referent:
        // not a class of spells.
        _ => false,
    }
}

/// Whether `object` is a spell the seat may cast at instant speed that gives
/// its permanents a protective quality (hexproof, shroud, indestructible,
/// protection, phasing out or damage prevention: CR 702.11b, CR 702.18a,
/// CR 702.12b, CR 702.16a, CR 702.26a, CR 615.1a). It protects the line's
/// permanents, never a spell of the line from a counterspell. Preventing combat
/// damage only (Fog) protects nothing from removal, so it is not kept.
/// Structural, by the card's own abilities.
pub(crate) fn is_permanent_protection(object: &GameObject) -> bool {
    at_instant_speed(object)
        && spell_effects(object).any(|effect| {
            is_self_protection_effect(effect)
                && !matches!(
                    effect,
                    Effect::PreventDamage {
                        scope: PreventionScope::CombatDamage,
                        ..
                    }
                )
        })
}

/// The effects of `object`'s spell abilities, sub-abilities included.
fn spell_effects(object: &GameObject) -> impl Iterator<Item = &Effect> {
    object
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .flat_map(collect_chain_effects)
}

/// CR 117.1a + CR 702.8a: an instant, or a card with flash.
fn at_instant_speed(object: &GameObject) -> bool {
    object.card_types.core_types.contains(&CoreType::Instant) || object.has_keyword(&Keyword::Flash)
}

/// Whether an opponent's spell or ability on the stack would counter, destroy,
/// exile, bounce, sacrifice, damage or shrink to death one of `cards`: a
/// permanent `player` controls, or a spell or ability of `player`'s on the stack
/// (by its source's name). CR 701.6a, CR 701.8a, CR 120.3, CR 704.5f.
fn combo_card_threatened(state: &GameState, player: PlayerId, cards: &[&str]) -> bool {
    let named = |object: &GameObject| {
        cards
            .iter()
            .any(|card| card.eq_ignore_ascii_case(&object.name))
    };
    let permanents: Vec<ObjectId> = state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|object| object.controller == player && named(object))
        .map(|object| object.id)
        .collect();
    let spells = state
        .stack
        .iter()
        .filter(|entry| entry.controller == player)
        .filter(|entry| state.objects.get(&entry.source_id).is_some_and(named))
        .map(|entry| entry.id);
    let aimed = permanents.iter().copied().chain(spells).any(|id| {
        nodes_acting_on(state, id, removes_or_damages)
            .iter()
            .any(|reach| reach.node.controller != player)
    });
    if aimed
        || state
            .stack
            .iter()
            .filter(|entry| entry.controller != player)
            .any(|entry| takes_control_of_any(state, entry, &permanents))
        || shrinks_any_to_death(state, player, &permanents)
    {
        return true;
    }
    // A sweeper or an edict names no target: what it reaches is read from its
    // filter.
    !permanents.is_empty()
        && state
            .stack
            .iter()
            .filter(|entry| entry.controller != player)
            .filter_map(|entry| entry.ability())
            .flat_map(collect_resolved_abilities)
            .any(|node| sweeps_any(state, node, player, &permanents))
}

/// Whether the opponents' spells and abilities on the stack, together, would
/// take enough toughness from a creature among `permanents`, which `player`
/// controls, to kill it: down to 0 or less (CR 704.5f), or to no more than the
/// damage marked on it (CR 704.5g). An X not yet chosen is taken as enough.
fn shrinks_any_to_death(state: &GameState, player: PlayerId, permanents: &[ObjectId]) -> bool {
    if permanents.is_empty() {
        return false;
    }
    let shrinks: Vec<Shrink<'_>> = state
        .stack
        .iter()
        .filter(|entry| entry.controller != player)
        .flat_map(|entry| {
            let announced_x = entry.ability().and_then(|root| root.chosen_x);
            judged_reaches(state, entry, may_shrink)
                .into_iter()
                .filter(|reach| !reach.ruled_out)
                .map(move |reach| Shrink {
                    node: with_announced_x(reach.node, announced_x),
                    acted_on: reach.acted_on,
                })
        })
        .collect();
    let auras: Vec<(ObjectId, i32)> = state
        .stack
        .iter()
        .filter(|entry| entry.controller != player)
        .flat_map(|entry| aura_shrinks(state, entry))
        .collect();
    if shrinks.is_empty() && auras.is_empty() {
        return false;
    }
    permanents
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|object| object.card_types.core_types.contains(&CoreType::Creature))
        .any(|creature| {
            let enchanted = auras
                .iter()
                .filter(|(id, _)| *id == creature.id)
                .map(|(_, taken)| Some(*taken));
            let taken = shrinks
                .iter()
                .map(|shrink| shrink.toughness_taken(state, creature.id))
                .chain(enchanted)
                .try_fold(0i32, |sum, taken| Some(sum.saturating_add(taken?)));
            let left = match (creature.toughness, taken) {
                (Some(toughness), Some(taken)) if taken > 0 => toughness.saturating_sub(taken),
                (_, None) => return true,
                _ => return false,
            };
            let mut shrunk = creature.clone();
            shrunk.toughness = Some(left);
            left <= 0
                || is_destroyed_by_lethal_damage(state, &shrunk, creature.damage_marked, false, &[])
        })
}

/// The creatures `entry`, when it is an Aura spell, will enchant, which it
/// targets as it is cast (CR 303.4a), each with the toughness the Aura's own
/// "enchanted creature gets -N/-N" will take from it (CR 613.4c).
fn aura_shrinks(state: &GameState, entry: &StackEntry) -> Vec<(ObjectId, i32)> {
    let aura = state
        .objects
        .get(&entry.source_id)
        .filter(|source| is_aura(source) && matches!(entry.kind, StackEntryKind::Spell { .. }));
    let (Some(aura), Some(root)) = (aura, entry.ability()) else {
        return Vec::new();
    };
    let change: i32 = aura
        .static_definitions
        .iter_unchecked()
        .filter(|definition| {
            definition.condition.is_none()
                && matches!(
                    &definition.affected,
                    Some(TargetFilter::Typed(affected))
                        if affected.properties.contains(&FilterProp::EnchantedBy)
                )
        })
        .flat_map(|definition| &definition.modifications)
        .map(|modification| match modification {
            ContinuousModification::AddToughness { value } => *value,
            ContinuousModification::AddDynamicToughness { value } => {
                resolve_quantity(state, value, entry.controller, entry.source_id)
            }
            _ => 0,
        })
        .fold(0, i32::saturating_add);
    if change >= 0 {
        return Vec::new();
    }
    root.targets
        .iter()
        .filter_map(|target| match target {
            TargetRef::Object(id) => Some((*id, change.saturating_neg())),
            TargetRef::Player(_) => None,
        })
        .collect()
}

fn is_aura(object: &GameObject) -> bool {
    object
        .card_types
        .subtypes
        .iter()
        .any(|subtype| subtype == "Aura")
}

/// An instruction of an opponent's on the stack that may lower toughness.
struct Shrink<'a> {
    /// The instruction, with X as its spell announced it.
    node: Cow<'a, ResolvedAbility>,
    /// What an instruction aimed at one object acts on.
    acted_on: Vec<TargetRef>,
}

impl Shrink<'_> {
    /// CR 613.4c + CR 122.1a: the toughness this instruction would take from
    /// `creature`; 0 when it does not reach it or raises its toughness. `None`
    /// while the amount rests on an X not yet chosen.
    fn toughness_taken(&self, state: &GameState, creature: ObjectId) -> Option<i32> {
        let node = &*self.node;
        let reached = match &node.effect {
            Effect::PumpAll { target, .. } => {
                pump_all_affected_objects(state, node, target).contains(&creature)
            }
            Effect::PutCounterAll { target, .. } => {
                matches_target_filter(state, creature, target, &FilterContext::from_ability(node))
            }
            _ => self.acted_on.contains(&TargetRef::Object(creature)),
        };
        if !reached {
            return Some(0);
        }
        let known = |expr: &QuantityExpr| node.chosen_x.is_some() || !expr.contains_x();
        let change = match &node.effect {
            Effect::Pump { toughness, .. } | Effect::PumpAll { toughness, .. } => match toughness {
                PtValue::Quantity(expr) if !known(expr) => return None,
                _ => pt_change(toughness, state, node, Some(creature))?,
            },
            Effect::PutCounter {
                counter_type,
                count,
                ..
            }
            | Effect::PutCounterAll {
                counter_type,
                count,
                ..
            } => {
                let each = counter_type
                    .power_toughness_delta()
                    .map_or(0, |(_, toughness)| toughness);
                // CR 601.2d: counters distributed among targets were divided as the
                // spell was cast.
                let put = match &node.distribution {
                    Some(shares) => shares
                        .iter()
                        .filter(|(target, _)| *target == TargetRef::Object(creature))
                        .map(|(_, share)| i32::try_from(*share).unwrap_or(i32::MAX))
                        .fold(0, i32::saturating_add),
                    None if !known(count) => return None,
                    None => resolve_quantity_with_targets(state, count, node).max(0),
                };
                put.saturating_mul(each)
            }
            _ => 0,
        };
        Some(change.saturating_neg().max(0))
    }
}

/// Whether `effect` may lower a creature's toughness: a pump, whose amount says
/// which way, or counters that take from it (CR 122.1a).
fn may_shrink(effect: &Effect) -> bool {
    match effect {
        Effect::Pump { .. } | Effect::PumpAll { .. } => true,
        Effect::PutCounter { counter_type, .. } | Effect::PutCounterAll { counter_type, .. } => {
            counter_type
                .power_toughness_delta()
                .is_some_and(|(_, toughness)| toughness < 0)
        }
        _ => false,
    }
}

/// CR 601.2b: `node` with X as its spell announced it. X is chosen once, on the
/// spell's root (`announced_x`), for every later instruction of the spell too.
fn with_announced_x(node: &ResolvedAbility, announced_x: Option<u32>) -> Cow<'_, ResolvedAbility> {
    if node.chosen_x.is_some() || announced_x.is_none() {
        return Cow::Borrowed(node);
    }
    let mut bound = node.clone();
    bound.chosen_x = announced_x;
    Cow::Owned(bound)
}

/// Whether `entry`, an opponent's spell or ability, would take control of one
/// of `permanents` it targets (CR 613.1b): a theft instruction ("gain control
/// of target …", or an exchange of control, CR 701.12b), or an Aura spell whose
/// static ability gives its controller the permanent it will enchant, which it
/// targets as it is cast (CR 303.4a).
fn takes_control_of_any(state: &GameState, entry: &StackEntry, permanents: &[ObjectId]) -> bool {
    let Some(root) = entry.ability() else {
        return false;
    };
    let steals_enchanted = state.objects.get(&entry.source_id).is_some_and(|source| {
        is_aura(source)
            && source
                .static_definitions
                .iter_unchecked()
                .any(|definition| {
                    definition.modifications.iter().any(|modification| {
                        matches!(
                            modification,
                            ContinuousModification::ChangeController
                                | ContinuousModification::ChangeControllerToDesignation { .. }
                        )
                    })
                })
    });
    collect_resolved_abilities(root).into_iter().any(|node| {
        let steals = steals_enchanted
            || matches!(
                node.effect,
                Effect::GainControl { .. } | Effect::ExchangeControl { .. }
            );
        steals
            && node
                .targets
                .iter()
                .any(|target| matches!(target, TargetRef::Object(id) if permanents.contains(id)))
    })
}

/// Whether `node`, an opponent's instruction that names no target, would
/// destroy, exile, bounce, sacrifice or damage one of `permanents`, which
/// `player` controls: "destroy all" (CR 701.8a), "exile all" or "return all"
/// from the battlefield (CR 406.1), damage to each of a kind (CR 120.3), or
/// `player` sacrificing one of a kind (CR 701.21a), or taking control of all of
/// a kind (CR 613.1b). By the instruction's filter, read for its controller and
/// source.
fn sweeps_any(
    state: &GameState,
    node: &ResolvedAbility,
    player: PlayerId,
    permanents: &[ObjectId],
) -> bool {
    // The chain resolver repeats a node with a player scope ("each player
    // sacrifices a creature") once for each player in it, with that player as
    // the node's controller: read for `player`, its filter's "you" is `player`.
    let acting = node.player_scope.as_ref().is_some_and(|scope| {
        matches_player_scope(state, player, scope, node.controller, node.source_id)
    });
    let filter = match &node.effect {
        Effect::DestroyAll { target, .. }
        | Effect::DamageAll { target, .. }
        | Effect::BounceAll { target, .. }
        | Effect::GainControlAll { target } => target,
        Effect::ChangeZoneAll {
            origin,
            destination,
            target,
            ..
        } if matches!(origin, None | Some(Zone::Battlefield))
            && *destination != Zone::Battlefield =>
        {
            target
        }
        Effect::Sacrifice { target, .. } if acting || sacrifices(node, target, player) => target,
        _ => return false,
    };
    let ctx = if acting {
        FilterContext::from_ability_with_controller(node, player)
    } else {
        FilterContext::from_ability(node)
    };
    permanents
        .iter()
        .any(|&id| matches_target_filter(state, id, filter, &ctx))
}

/// CR 701.21a: whether `player` is among those `node`'s sacrifice instruction,
/// over `filter`, makes sacrifice: the controller ("sacrifice a creature"),
/// each opponent, or the targeted player. A player only resolution names
/// (one chosen, or one an event names) is taken to be `player`.
fn sacrifices(node: &ResolvedAbility, filter: &TargetFilter, player: PlayerId) -> bool {
    match filter.controller_scope() {
        None | Some(ControllerRef::You) => node.controller == player,
        Some(ControllerRef::Opponent) => node.controller != player,
        Some(ControllerRef::TargetPlayer | ControllerRef::TargetOpponent) => {
            node.targets.contains(&TargetRef::Player(player))
        }
        Some(
            ControllerRef::ScopedPlayer
            | ControllerRef::ParentTargetController
            | ControllerRef::EventTargetController
            | ControllerRef::ParentTargetOwner
            | ControllerRef::DefendingPlayer { .. }
            | ControllerRef::ChosenPlayer { .. }
            | ControllerRef::DeclaredPlayer { .. }
            | ControllerRef::SourceChosenPlayer
            | ControllerRef::TriggeringPlayer
            | ControllerRef::EnchantedPlayer
            | ControllerRef::ActivePlayer
            | ControllerRef::SpecificPlayer { .. },
        ) => true,
    }
}

/// Whether `player` loses the game to what is already under way against it: the
/// opponents' spells and abilities on the stack (`stack_loss`) and the
/// creatures attacking it (`combat_loss`), taken together, so a 2-power
/// attacker and Lightning Bolt are lethal at 5 life. Life lost to both adding
/// up to at least its life total loses (CR 104.3b), as do poison counters
/// reaching the poison-loss threshold (CR 104.3d), combat damage from a
/// commander reaching its threshold (CR 903.10a), and an instruction that it
/// loses or an opponent wins (CR 104.3e, CR 104.2b).
///
/// The single reading of these threats: this policy releases protection on
/// it, and the tactical gate (`tactical_gate::under_lethal_threat`) lets a seat
/// spend its combo cards on it.
pub(crate) fn combat_or_stack_threatens_loss(state: &GameState, player: PlayerId) -> bool {
    let Some(seat) = state.players.iter().find(|seat| seat.id == player) else {
        return false;
    };
    let Some(stack_life) = stack_loss(state, player) else {
        return true;
    };
    let Some(combat) = combat_loss(state, seat) else {
        return true;
    };
    let life_lost = stack_life + combat.life;
    let poisoned_out = combat.poison > 0
        && poison_loss_measure(state, seat).is_some_and(|measure| {
            measure.count.saturating_add(combat.poison) >= measure.threshold
        });
    poisoned_out || (life_lost > 0 && life_lost >= i64::from(seat.life.max(0)))
}

/// The life the opponents' spells and abilities on the stack would cost
/// `player` as they resolve: damage and life loss to it (CR 120.3a, CR 119.3).
/// `None` when they end the game for it outright: an amount only resolution
/// decides (an X not yet chosen, CR 107.3a), taken as lethal; an instruction
/// that it loses the game (CR 104.3e); or one that an opponent wins it
/// (CR 104.2b), which ends the game (CR 104.1).
fn stack_loss(state: &GameState, player: PlayerId) -> Option<i64> {
    let mut lost = 0i64;
    for entry in state
        .stack
        .iter()
        .filter(|entry| entry.controller != player)
    {
        // CR 601.2b: X is announced on casting, on the spell's root.
        let announced_x = entry.ability().and_then(|root| root.chosen_x);
        for reach in stack_entry_node_reach(state, entry) {
            let node = reach.node;
            // The chain resolver repeats a node with a player scope ("each
            // opponent loses X life") once for each player in it, with that
            // player as the node's controller; the stack reach leaves such a
            // node unanswered.
            let acting = node.player_scope.as_ref().is_some_and(|scope| {
                matches_player_scope(state, player, scope, node.controller, node.source_id)
            });
            let amount = match &node.effect {
                Effect::DealDamage { amount, .. } | Effect::LoseLife { amount, .. }
                    if reach.acted_on.contains(&TargetRef::Player(player)) =>
                {
                    amount
                }
                Effect::LoseLife {
                    amount,
                    target: None | Some(TargetFilter::Controller),
                }
                | Effect::DealDamage {
                    amount,
                    target: TargetFilter::Controller,
                    ..
                } if acting => amount,
                Effect::DamageAll {
                    amount,
                    player_filter: Some(scope),
                    ..
                }
                | Effect::DamageEachPlayer {
                    amount,
                    player_filter: scope,
                    ..
                } if matches_player_scope(
                    state,
                    player,
                    scope,
                    node.controller,
                    node.source_id,
                ) =>
                {
                    amount
                }
                Effect::LoseTheGame { target }
                    if losers(state, node, target.as_ref()).contains(&player) =>
                {
                    return None
                }
                Effect::WinTheGame { target }
                    if winner(state, node, target.as_ref())
                        .is_some_and(|winner| winner != player) =>
                {
                    return None
                }
                _ => continue,
            };
            lost += life_lost(state, amount, node, announced_x)?;
        }
    }
    Some(lost)
}

/// What the creatures attacking a seat would cost it in combat damage.
#[derive(Debug, Default, Clone, Copy)]
struct CombatLoss {
    life: i64,
    poison: u32,
}

/// What the creatures attacking `seat` would cost it in combat damage
/// (CR 510.1a): before blockers are declared every creature attacking it,
/// tapped or not (CR 508.1k); after, the unblocked ones (CR 509.1h) and the
/// blocked ones with trample (CR 702.19b). What each deals is the engine's
/// forecast ([`forecast_defender_damage`]): twice with double strike
/// (CR 702.4b), as poison instead of life with infect (CR 120.3b), and with
/// toxic as poison besides (CR 120.3g). `None` when a commander's damage reaches
/// the commander damage the seat loses to (CR 903.10a). A blocked trampler is
/// counted as if unblocked, not only at the excess over its blockers' toughness:
/// the estimate errs toward releasing protection to survive, never toward
/// holding it.
fn combat_loss(state: &GameState, seat: &Player) -> Option<CombatLoss> {
    let mut loss = CombatLoss::default();
    let Some(combat) = state.combat.as_ref() else {
        return Some(loss);
    };
    for attacker in combat
        .attackers
        .iter()
        .filter(|attacker| attacker.attack_target == AttackTarget::Player(seat.id))
    {
        let Some(creature) = state.objects.get(&attacker.object_id) else {
            continue;
        };
        if attacker.blocked && !creature.has_keyword(&Keyword::Trample) {
            continue;
        }
        let dealt = forecast_defender_damage(state, creature.id, &[]);
        if dealt.damage > 0
            && commander_lethal_headroom(state, seat.id, creature.id)
                .is_some_and(|headroom| dealt.damage >= headroom)
        {
            return None;
        }
        loss.life += i64::from(dealt.life_loss);
        loss.poison = loss.poison.saturating_add(dealt.poison);
    }
    Some(loss)
}

/// The players `node`, a "loses the game" instruction, makes lose, as its
/// resolver reads them (`effects::win_lose::resolve_lose`): the player its
/// subject names ("you", "that player", "target player"); with none, each
/// targeted player (CR 115.1), or else its controller.
fn losers(
    state: &GameState,
    node: &ResolvedAbility,
    target: Option<&TargetFilter>,
) -> Vec<PlayerId> {
    match target {
        Some(filter) => resolve_player_for_context_ref(state, node, filter)
            .into_iter()
            .collect(),
        None => {
            let targeted: Vec<PlayerId> = node
                .targets
                .iter()
                .filter_map(|target| match target {
                    TargetRef::Player(id) => Some(*id),
                    TargetRef::Object(_) => None,
                })
                .collect();
            if targeted.is_empty() {
                vec![node.controller]
            } else {
                targeted
            }
        }
    }
}

/// The player `node`, a "wins the game" instruction, makes win, as its
/// resolver reads it (`effects::win_lose::resolve_win`): the player its
/// subject names, or its controller.
fn winner(
    state: &GameState,
    node: &ResolvedAbility,
    target: Option<&TargetFilter>,
) -> Option<PlayerId> {
    match target {
        Some(filter) => resolve_player_for_context_ref(state, node, filter),
        None => Some(node.controller),
    }
}

/// The life `amount` costs as `node` resolves, by the engine's quantity
/// resolver with X as announced (`announced_x`, the root's, when `node` is a
/// later instruction of the spell). `None` while X is unannounced: the amount is
/// not known before resolution and could be any.
fn life_lost(
    state: &GameState,
    amount: &QuantityExpr,
    node: &ResolvedAbility,
    announced_x: Option<u32>,
) -> Option<i64> {
    if let QuantityExpr::Fixed { value } = amount {
        return Some(i64::from((*value).max(0)));
    }
    let node = with_announced_x(node, announced_x);
    if amount.contains_x() && node.chosen_x.is_none() {
        return None;
    }
    let value = resolve_quantity_with_targets(state, amount, &node);
    Some(i64::from(value.max(0)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::scenario::{GameScenario, P0, P1};
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::types::actions::GameAction;
    use engine::types::game_state::{CastPaymentMode, WaitingFor};
    use engine::types::phase::Phase;
    use engine::types::zones::Zone;

    use super::*;
    use crate::combo::{CatalogCombo, Rehearsal};
    use crate::config::AiConfig;
    use crate::policies::context::SearchDepth;
    use crate::search::build_ai_context_with_session;
    use crate::session::AiSession;
    use crate::test_support::shared_integration_card_db;

    /// What P1 casts before P0 decides whether to counter it.
    #[derive(Debug, Clone, Copy)]
    enum P1Casts {
        /// Hill Giant: a creature spell, no threat to the combo.
        Creature,
        /// Shatter ("Destroy target artifact.") at Basalt Monolith.
        ShatterTheMonolith,
        /// Lightning Bolt ("Lightning Bolt deals 3 damage to any target.") at P0.
        BoltAtP0,
        /// Shatterstorm ("Destroy all artifacts. They can't be regenerated.").
        Shatterstorm,
        /// Wrath of God ("Destroy all creatures. They can't be regenerated.").
        WrathOfGod,
        /// Farewell ("Choose one or more — • Exile all artifacts. • Exile all
        /// creatures. • Exile all enchantments. • Exile all graveyards.") with
        /// its "exile all artifacts" mode.
        FarewellArtifacts,
        /// Blasphemous Act ("Blasphemous Act deals 13 damage to each
        /// creature.").
        BlasphemousAct,
        /// Diabolic Edict ("Target player sacrifices a creature of their
        /// choice.") at P0.
        EdictAtP0,
        /// Exsanguinate ("Each opponent loses X life. You gain life equal to
        /// the life lost this way.") for this X.
        Exsanguinate(u32),
        /// Blaze ("Blaze deals X damage to any target.") at P0 for this X.
        BlazeAtP0(u32),
        /// An instant reading "Target player loses the game." at P0.
        LoseTheGameAtP0,
        /// An instant reading "You win the game."
        WinTheGame,
        /// An instant reading "You lose the game.": P1 loses, not P0.
        LoseTheGameSelf,
        /// An instant with this text, aimed at Grizzly Bears.
        AtTheBears(&'static str),
        /// An instant with this text and no target.
        OnEveryCreature(&'static str),
        /// An Aura on Grizzly Bears whose text is this after "Enchant creature".
        EnchantTheBears(&'static str),
        /// Splendid Agony ("Distribute two -1/-1 counters among one or two target
        /// creatures."), this many of them on Grizzly Bears and the rest on P1's
        /// Hill Giant.
        SplendidAgony(u32),
        /// Toxic Deluge ("As an additional cost to cast this spell, pay X life.
        /// / All creatures get -X/-X until end of turn.") for this X.
        ToxicDeluge(u32),
        /// Nothing: the stack is empty when P0 decides.
        Nothing,
        /// Steal Artifact ("Enchant artifact / You control enchanted
        /// artifact.") on Basalt Monolith.
        StealArtifactOnTheMonolith,
        /// Control Magic ("Enchant creature / You control enchanted
        /// creature.") on Grizzly Bears.
        ControlMagicOnTheBears,
        /// Act of Treason ("Gain control of target creature until end of
        /// turn. …") on Grizzly Bears.
        ActOfTreasonOnTheBears,
        /// Switcheroo ("Exchange control of two target creatures.") of
        /// Grizzly Bears and a Hill Giant of P1's.
        SwitcherooTheBears,
        /// Subjugate the Hobbits ("Gain control of each noncommander creature
        /// with mana value 3 or less.").
        SubjugateTheHobbits,
        /// Innocent Blood ("Each player sacrifices a creature of their
        /// choice.").
        InnocentBlood,
        /// Liliana's Triumph ("Each opponent sacrifices a creature of their
        /// choice. …").
        LilianasTriumph,
    }

    impl P1Casts {
        /// The basic land that pays for the spell.
        fn land(self) -> &'static str {
            match self {
                P1Casts::WrathOfGod | P1Casts::FarewellArtifacts => "Plains",
                P1Casts::EdictAtP0
                | P1Casts::Exsanguinate(_)
                | P1Casts::ToxicDeluge(_)
                | P1Casts::InnocentBlood
                | P1Casts::LilianasTriumph => "Swamp",
                P1Casts::StealArtifactOnTheMonolith
                | P1Casts::ControlMagicOnTheBears
                | P1Casts::SwitcherooTheBears
                | P1Casts::SubjugateTheHobbits => "Island",
                _ => "Mountain",
            }
        }
    }

    /// The board P0 decides on: Basalt Monolith (or in hand, when not
    /// `monolith_in_play`), Power Artifact (in hand when `artifact_drawn`, else
    /// in the library), Walking Ballista and `protection` in hand, `islands`
    /// Islands, at `p0_life`. With `catalog`, P0's session holds the combo
    /// Basalt Monolith + Power Artifact, and Grizzly Bears on the battlefield
    /// when `bears_in_combo`, and its winning rehearsal. `attackers` Hill
    /// Giants of P1's attack P0 (blocked when `blocked`). The policy is asked
    /// for P0's cast of `protection` with the decision context of
    /// `context_seat`.
    #[derive(Clone, Copy)]
    struct Fixture {
        protection: &'static str,
        attackers: usize,
        blocked: bool,
        p1_casts: P1Casts,
        catalog: bool,
        artifact_drawn: bool,
        p0_life: i32,
        monolith_in_play: bool,
        islands: usize,
        bears_in_combo: bool,
        context_seat: PlayerId,
    }

    impl Fixture {
        fn new(p1_casts: P1Casts) -> Self {
            Self {
                protection: "Counterspell",
                attackers: 0,
                blocked: false,
                p1_casts,
                catalog: true,
                artifact_drawn: true,
                p0_life: 20,
                monolith_in_play: true,
                islands: 2,
                bears_in_combo: false,
                context_seat: P0,
            }
        }
    }

    /// The reason P0's Counterspell gets, in answer to what P1 cast, with P0's
    /// usual board at `p0_life` ([`Fixture`]).
    fn counterspell_reason(
        p1_casts: P1Casts,
        catalog: bool,
        artifact_drawn: bool,
        p0_life: i32,
    ) -> (bool, &'static str) {
        reason(Fixture {
            catalog,
            artifact_drawn,
            p0_life,
            ..Fixture::new(p1_casts)
        })
    }

    /// Whether P0's Counterspell is rejected on `fixture`'s board, and why.
    fn reason(fixture: Fixture) -> (bool, &'static str) {
        reason_after(fixture, |_| {})
    }

    /// [`reason`], with `adjust` applied to the state once P1's spell is on
    /// the stack.
    fn reason_after(fixture: Fixture, adjust: impl FnOnce(&mut GameState)) -> (bool, &'static str) {
        let db = shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_life(P0, fixture.p0_life);
        let monolith_zone = if fixture.monolith_in_play {
            Zone::Battlefield
        } else {
            Zone::Hand
        };
        let monolith = scenario.add_real_card(P0, "Basalt Monolith", monolith_zone, db);
        let artifact_zone = if fixture.artifact_drawn {
            Zone::Hand
        } else {
            Zone::Library
        };
        scenario.add_real_card(P0, "Power Artifact", artifact_zone, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        let counterspell = scenario.add_real_card(P0, fixture.protection, Zone::Hand, db);
        for _ in 0..fixture.islands {
            scenario.add_real_card(P0, "Island", Zone::Battlefield, db);
        }
        let bears = fixture
            .bears_in_combo
            .then(|| scenario.add_real_card(P0, "Grizzly Bears", Zone::Battlefield, db));
        let attackers: Vec<ObjectId> = (0..fixture.attackers)
            .map(|_| scenario.add_real_card(P1, "Hill Giant", Zone::Battlefield, db))
            .collect();
        let p1_creature = matches!(
            fixture.p1_casts,
            P1Casts::SwitcherooTheBears | P1Casts::SplendidAgony(_)
        )
        .then(|| scenario.add_real_card(P1, "Hill Giant", Zone::Battlefield, db));
        let spell = match fixture.p1_casts {
            P1Casts::Nothing => None,
            P1Casts::LoseTheGameAtP0 => Some(
                scenario
                    .add_spell_to_hand_from_oracle(
                        P1,
                        "Defeat",
                        true,
                        "Target player loses the game.",
                    )
                    .id(),
            ),
            P1Casts::WinTheGame => Some(
                scenario
                    .add_spell_to_hand_from_oracle(P1, "Victory", true, "You win the game.")
                    .id(),
            ),
            P1Casts::LoseTheGameSelf => Some(
                scenario
                    .add_spell_to_hand_from_oracle(P1, "Concession", true, "You lose the game.")
                    .id(),
            ),
            P1Casts::AtTheBears(text) | P1Casts::OnEveryCreature(text) => Some(
                scenario
                    .add_spell_to_hand_from_oracle(P1, "Wither", true, text)
                    .id(),
            ),
            P1Casts::EnchantTheBears(text) => Some(
                scenario
                    .add_enchantment_to_hand_from_oracle(P1, "Blight", "")
                    .with_subtypes(vec!["Aura"])
                    .from_oracle_text_with_keywords(
                        &["Enchant"],
                        &format!("Enchant creature\n{text}"),
                    )
                    .id(),
            ),
            P1Casts::SplendidAgony(_) => Some(
                scenario
                    .add_spell_to_hand_from_oracle(
                        P1,
                        "Splendid Agony",
                        true,
                        "Distribute two -1/-1 counters among one or two target creatures.",
                    )
                    .id(),
            ),
            other => {
                let name = match other {
                    P1Casts::Creature => "Hill Giant",
                    P1Casts::ShatterTheMonolith => "Shatter",
                    P1Casts::BoltAtP0 => "Lightning Bolt",
                    P1Casts::Shatterstorm => "Shatterstorm",
                    P1Casts::WrathOfGod => "Wrath of God",
                    P1Casts::FarewellArtifacts => "Farewell",
                    P1Casts::BlasphemousAct => "Blasphemous Act",
                    P1Casts::EdictAtP0 => "Diabolic Edict",
                    P1Casts::Exsanguinate(_) => "Exsanguinate",
                    P1Casts::BlazeAtP0(_) => "Blaze",
                    P1Casts::StealArtifactOnTheMonolith => "Steal Artifact",
                    P1Casts::ControlMagicOnTheBears => "Control Magic",
                    P1Casts::ActOfTreasonOnTheBears => "Act of Treason",
                    P1Casts::SwitcherooTheBears => "Switcheroo",
                    P1Casts::SubjugateTheHobbits => "Subjugate the Hobbits",
                    P1Casts::InnocentBlood => "Innocent Blood",
                    P1Casts::LilianasTriumph => "Liliana's Triumph",
                    P1Casts::ToxicDeluge(_) => "Toxic Deluge",
                    P1Casts::AtTheBears(_)
                    | P1Casts::EnchantTheBears(_)
                    | P1Casts::SplendidAgony(_)
                    | P1Casts::OnEveryCreature(_)
                    | P1Casts::LoseTheGameAtP0
                    | P1Casts::WinTheGame
                    | P1Casts::LoseTheGameSelf
                    | P1Casts::Nothing => unreachable!(),
                };
                Some(scenario.add_real_card(P1, name, Zone::Hand, db))
            }
        };
        for _ in 0..10 {
            scenario.add_real_card(P1, fixture.p1_casts.land(), Zone::Battlefield, db);
        }
        let mut runner = scenario.build();
        {
            let state = runner.state_mut();
            crate::test_support::register_deck_lists(state, Some(db));
            state.active_player = P1;
            state.priority_player = P1;
            state.waiting_for = WaitingFor::Priority { player: P1 };
        }
        match spell {
            Some(spell) => {
                let bears = || bears.expect("fixture premise: Grizzly Bears are a piece");
                let cast = runner.cast(spell);
                let cast = match fixture.p1_casts {
                    P1Casts::ShatterTheMonolith | P1Casts::StealArtifactOnTheMonolith => {
                        cast.target_object(monolith)
                    }
                    P1Casts::ControlMagicOnTheBears
                    | P1Casts::ActOfTreasonOnTheBears
                    | P1Casts::EnchantTheBears(_)
                    | P1Casts::AtTheBears(_) => cast.target_object(bears()),
                    P1Casts::SplendidAgony(share) => {
                        let giant = p1_creature.expect("fixture premise: P1 controls a Hill Giant");
                        if share < 2 {
                            cast.target_objects(&[bears(), giant]).distribute_among(&[
                                (TargetRef::Object(bears()), share),
                                (TargetRef::Object(giant), 2 - share),
                            ])
                        } else {
                            cast.target_object(bears())
                        }
                    }
                    P1Casts::SwitcherooTheBears => cast.target_objects(&[
                        bears(),
                        p1_creature.expect("fixture premise: P1 controls a Hill Giant"),
                    ]),
                    P1Casts::BoltAtP0 | P1Casts::EdictAtP0 | P1Casts::LoseTheGameAtP0 => {
                        cast.target_player(P0)
                    }
                    P1Casts::FarewellArtifacts => cast.modes(&[0]),
                    P1Casts::Exsanguinate(x) | P1Casts::ToxicDeluge(x) => cast.x(x),
                    P1Casts::BlazeAtP0(x) => cast.x(x).target_player(P0),
                    P1Casts::Creature
                    | P1Casts::Shatterstorm
                    | P1Casts::WrathOfGod
                    | P1Casts::BlasphemousAct
                    | P1Casts::WinTheGame
                    | P1Casts::LoseTheGameSelf
                    | P1Casts::InnocentBlood
                    | P1Casts::LilianasTriumph
                    | P1Casts::SubjugateTheHobbits
                    | P1Casts::OnEveryCreature(_)
                    | P1Casts::Nothing => cast,
                };
                cast.commit();
                // CR 117.3c: P1 holds priority after casting; it passes to P0.
                runner.act(GameAction::PassPriority).expect("P1 passes");
            }
            None => {
                let state = runner.state_mut();
                state.priority_player = P0;
                state.waiting_for = WaitingFor::Priority { player: P0 };
            }
        }
        if !attackers.is_empty() {
            // CR 508.1: P1's Hill Giants attack P0; P0 has priority in the
            // declare blockers step (CR 509.2), blocked or not.
            let state = runner.state_mut();
            state.phase = Phase::DeclareBlockers;
            state.combat = Some(engine::game::combat::CombatState {
                attackers: attackers
                    .iter()
                    .map(|&id| engine::game::combat::AttackerInfo {
                        blocked: fixture.blocked,
                        ..engine::game::combat::AttackerInfo::attacking_player(id, P0)
                    })
                    .collect(),
                ..Default::default()
            });
        }
        adjust(runner.state_mut());
        let state = runner.state();
        assert_eq!(
            state.waiting_for,
            WaitingFor::Priority { player: P0 },
            "fixture premise: P0 answers P1's spell"
        );
        let mut cards = vec!["Basalt Monolith".to_string(), "Power Artifact".to_string()];
        if fixture.bears_in_combo {
            cards.push("Grizzly Bears".to_string());
        }
        let combo = CatalogCombo {
            id: "c".to_string(),
            cards,
        };
        let mut session = AiSession::from_game(state);
        if fixture.catalog {
            session = session.with_combos(P0, vec![combo]).with_rehearsals(
                P0,
                [(
                    "c".to_string(),
                    Rehearsal::Wins {
                        with: vec!["Walking Ballista".to_string()],
                        cast: vec!["Power Artifact".to_string()],
                        setup: Vec::new(),
                        makes: Vec::new(),
                        finish: Vec::new(),
                    },
                )],
            );
        }
        let config = AiConfig::default();
        let context =
            build_ai_context_with_session(state, fixture.context_seat, &config, Arc::new(session));
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: counterspell,
                card_id: state.objects[&counterspell].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: state.waiting_for.clone(),
            candidates: vec![candidate.clone()],
        };
        let ctx = PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: P0,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: SearchDepth::Root,
        };
        match ComboProtectionReservePolicy.verdict(&ctx) {
            PolicyVerdict::Reject { reason } => (true, reason.kind),
            PolicyVerdict::Score { reason, .. } => (false, reason.kind),
        }
    }

    /// Counterspell ("Counter target spell."), Negate ("Counter target
    /// noncreature spell.") and Swan Song ("Counter target enchantment,
    /// instant, or sorcery spell. …") protect a combo line's spells; Essence
    /// Scatter ("Counter target creature spell.") and Stifle ("Counter target
    /// activated or triggered ability.") cannot counter them. Heroic
    /// Intervention ("Permanents you control gain hexproof and indestructible
    /// until end of turn.") and Teferi's Protection ("… you gain protection
    /// from everything. All permanents you control phase out. …") protect
    /// permanents; Fog ("Prevent all combat damage that would be dealt this
    /// turn.") protects nothing from removal. Lightning Bolt and Hill Giant are
    /// neither.
    #[test]
    fn protection_is_an_instant_speed_counterspell_or_protective_spell() {
        let db = shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let ids: Vec<_> = [
            "Counterspell",
            "Heroic Intervention",
            "Lightning Bolt",
            "Hill Giant",
            "Negate",
            "Swan Song",
            "Essence Scatter",
            "Stifle",
            "Fog",
            "Teferi's Protection",
        ]
        .into_iter()
        .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
        .collect();
        let runner = scenario.build();
        let classes: Vec<(bool, bool, bool)> = ids
            .iter()
            .map(|id| {
                let object = &runner.state().objects[id];
                (
                    is_protection(object),
                    is_counter_protection(object),
                    is_permanent_protection(object),
                )
            })
            .collect();
        assert_eq!(
            classes,
            vec![
                (true, true, false),
                (true, false, true),
                (false, false, false),
                (false, false, false),
                (true, true, false),
                (true, true, false),
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (true, false, true),
            ]
        );
    }

    /// With the combo complete, P0 keeps Counterspell rather than spend it on
    /// a creature spell that touches neither the combo nor P0's life.
    #[test]
    fn a_complete_combo_keeps_its_counterspell_from_an_unrelated_spell() {
        assert_eq!(
            counterspell_reason(P1Casts::Creature, true, true, 20),
            (true, "combo_protection_reserved")
        );
    }

    /// The card is kept for this: an opponent's spell that would destroy a
    /// combo permanent (CR 701.8a).
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_a_threat_to_a_piece() {
        assert_eq!(
            counterspell_reason(P1Casts::ShatterTheMonolith, true, true, 20),
            (false, "combo_protection_answers_threat")
        );
    }

    /// CR 120.3a + CR 104.3b: damage on the stack that would leave P0 at 0
    /// life is answered; the same Bolt with life to spare is not.
    #[test]
    fn a_complete_combo_spends_its_counterspell_to_survive() {
        assert_eq!(
            counterspell_reason(P1Casts::BoltAtP0, true, true, 3),
            (false, "combo_protection_survival")
        );
        assert_eq!(
            counterspell_reason(P1Casts::BoltAtP0, true, true, 20),
            (true, "combo_protection_reserved")
        );
    }

    /// No catalog, or a combo still missing a card: the policy has nothing to
    /// keep the card for, and decides as without it.
    #[test]
    fn without_a_complete_combo_counterspell_is_not_held() {
        assert_eq!(
            counterspell_reason(P1Casts::Creature, false, true, 20),
            (false, "combo_protection_no_complete_combo")
        );
        assert_eq!(
            counterspell_reason(P1Casts::Creature, true, false, 20),
            (false, "combo_protection_no_complete_combo")
        );
    }

    /// CR 701.8a: a spell that destroys every permanent of a kind names no
    /// target, and still takes the combo's piece. Shatterstorm reaches Basalt
    /// Monolith; Wrath of God reaches Grizzly Bears when the Bears are a piece,
    /// and leaves an artifact combo alone.
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_a_sweeper_of_a_piece() {
        assert_eq!(
            reason(Fixture::new(P1Casts::Shatterstorm)),
            (false, "combo_protection_answers_threat")
        );
        assert_eq!(
            reason(Fixture {
                bears_in_combo: true,
                ..Fixture::new(P1Casts::WrathOfGod)
            }),
            (false, "combo_protection_answers_threat")
        );
        assert_eq!(
            reason(Fixture::new(P1Casts::WrathOfGod)),
            (true, "combo_protection_reserved")
        );
    }

    /// CR 704.5f + CR 122.1a: -X/-X and -1/-1 counters kill Grizzly Bears, a
    /// 2/2 piece, once they take 2 toughness, aimed (Disfigure's text), divided as
    /// the spell is cast (Splendid Agony, CR 601.2d), from an Aura (Dead Weight's
    /// text, CR 303.4a) or on every creature (Toxic Deluge). One that leaves the
    /// Bears alive, raises their toughness, or waits on a condition that fails
    /// (CR 608.2c; P1's lands are Mountains) is no threat to the combo.
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_a_shrink_that_kills_a_piece() {
        const IF_P1_HAS_A_MOUNTAIN: &str =
            "If you control a Mountain, all creatures get -2/-2 until end of turn.";
        const IF_P1_HAS_A_FOREST: &str =
            "If you control a Forest, all creatures get -2/-2 until end of turn.";
        const MORE_IF_P1_HAS_A_MOUNTAIN: &str =
            "All creatures get -1/-1 until end of turn. If you \
             control a Mountain, all creatures get -2/-2 until end of turn instead.";
        const MORE_IF_P1_HAS_A_FOREST: &str = "All creatures get -1/-1 until end of turn. If you \
             control a Forest, all creatures get -2/-2 until end of turn instead.";
        let with_bears = |p1_casts| {
            reason(Fixture {
                bears_in_combo: true,
                ..Fixture::new(p1_casts)
            })
        };
        for kills in [
            P1Casts::AtTheBears("Target creature gets -2/-2 until end of turn."),
            P1Casts::AtTheBears("Put two -1/-1 counters on target creature."),
            P1Casts::OnEveryCreature("All creatures get -2/-2 until end of turn."),
            P1Casts::OnEveryCreature("Put two -1/-1 counters on each creature."),
            P1Casts::OnEveryCreature(IF_P1_HAS_A_MOUNTAIN),
            P1Casts::OnEveryCreature(MORE_IF_P1_HAS_A_MOUNTAIN),
            P1Casts::ToxicDeluge(2),
            P1Casts::SplendidAgony(2),
            P1Casts::EnchantTheBears("Enchanted creature gets -2/-2."),
            P1Casts::EnchantTheBears(
                "Enchanted creature gets -1/-1 for each Mountain you control.",
            ),
        ] {
            assert_eq!(
                with_bears(kills),
                (false, "combo_protection_answers_threat"),
                "{kills:?}"
            );
        }
        for spares in [
            P1Casts::AtTheBears("Target creature gets -1/-1 until end of turn."),
            P1Casts::AtTheBears("Target creature gets -2/-0 until end of turn."),
            P1Casts::AtTheBears("Target creature gets +2/+2 until end of turn."),
            P1Casts::AtTheBears("Put a -1/-1 counter on target creature."),
            P1Casts::OnEveryCreature("All creatures get -1/-1 until end of turn."),
            P1Casts::OnEveryCreature(IF_P1_HAS_A_FOREST),
            P1Casts::OnEveryCreature(MORE_IF_P1_HAS_A_FOREST),
            P1Casts::ToxicDeluge(1),
            P1Casts::SplendidAgony(1),
            P1Casts::EnchantTheBears("Enchanted creature gets -1/-1."),
            P1Casts::EnchantTheBears("Enchanted creature gets -2/-0."),
            P1Casts::EnchantTheBears("Enchanted creature gets -1/-1 for each Forest you control."),
        ] {
            assert_eq!(
                with_bears(spares),
                (true, "combo_protection_reserved"),
                "{spares:?}"
            );
        }
        // The Bears are no piece, and the Monolith is no creature.
        assert_eq!(
            reason(Fixture::new(P1Casts::ToxicDeluge(2))),
            (true, "combo_protection_reserved")
        );
    }

    /// CR 704.5g: with 1 damage marked on them, Grizzly Bears die to -1/-1.
    #[test]
    fn a_shrink_down_to_the_damage_marked_on_a_piece_is_a_threat() {
        let shrink = P1Casts::AtTheBears("Target creature gets -1/-1 until end of turn.");
        let marked = |damage: u32| {
            reason_after(
                Fixture {
                    bears_in_combo: true,
                    ..Fixture::new(shrink)
                },
                move |state| {
                    let bears = state
                        .objects
                        .values()
                        .find(|object| object.name == "Grizzly Bears")
                        .expect("fixture premise: Grizzly Bears are in play")
                        .id;
                    state.objects[&bears].damage_marked = damage;
                },
            )
        };
        assert_eq!(marked(1), (false, "combo_protection_answers_threat"));
        assert_eq!(marked(0), (true, "combo_protection_reserved"));
    }

    /// CR 120.3g + CR 104.3d: an attacker with toxic 3 gives P0, at 7 poison,
    /// its last three counters, whatever its power.
    #[test]
    fn toxic_that_would_poison_the_seat_out_releases_protection() {
        let attacked_at = |poison: u32| {
            reason_after(
                Fixture {
                    attackers: 1,
                    ..Fixture::new(P1Casts::Nothing)
                },
                move |state| {
                    let attacker = state.combat.as_ref().expect("combat").attackers[0].object_id;
                    let giant = state.objects.get_mut(&attacker).expect("the attacker");
                    giant.keywords.push(Keyword::Toxic(3));
                    state.format_config.poison_counter_threshold = Some(10);
                    state.players[0].poison_counters = poison;
                },
            )
        };
        assert_eq!(attacked_at(7), (false, "combo_protection_survival"));
        assert_eq!(attacked_at(6), (true, "combo_protection_reserved"));
    }

    /// CR 406.1: exiling every artifact takes Basalt Monolith (Farewell, its
    /// first mode). CR 120.3: damage to each creature reaches a creature piece
    /// (Blasphemous Act). CR 701.21a: an edict at P0 makes it sacrifice its
    /// only creature, a piece.
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_mass_exile_damage_or_an_edict() {
        assert_eq!(
            reason(Fixture::new(P1Casts::FarewellArtifacts)),
            (false, "combo_protection_answers_threat")
        );
        for p1_casts in [P1Casts::BlasphemousAct, P1Casts::EdictAtP0] {
            assert_eq!(
                reason(Fixture {
                    bears_in_combo: true,
                    ..Fixture::new(p1_casts)
                }),
                (false, "combo_protection_answers_threat")
            );
        }
    }

    /// CR 119.3 + CR 104.3b: Exsanguinate for X life loss at P0, and Blaze for
    /// X damage (CR 120.3a), are answered once X reaches P0's life, read from
    /// the X announced on casting (CR 601.2b).
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_lethal_x() {
        for (p1_casts, life, survival) in [
            (P1Casts::Exsanguinate(5), 5, true),
            (P1Casts::Exsanguinate(5), 6, false),
            (P1Casts::BlazeAtP0(5), 5, true),
            (P1Casts::BlazeAtP0(5), 6, false),
        ] {
            let expected = if survival {
                (false, "combo_protection_survival")
            } else {
                (true, "combo_protection_reserved")
            };
            assert_eq!(
                reason(Fixture {
                    p0_life: life,
                    ..Fixture::new(p1_casts)
                }),
                expected
            );
        }
    }

    /// CR 107.3a: an X not yet known is any amount, so it is taken as lethal.
    #[test]
    fn an_unknown_x_at_the_seat_is_taken_as_lethal() {
        let forget_x = |state: &mut GameState| {
            for entry in state.stack.iter_mut() {
                if let Some(ability) = entry.ability_mut() {
                    ability.chosen_x = None;
                }
            }
        };
        assert_eq!(
            reason_after(Fixture::new(P1Casts::Exsanguinate(1)), forget_x),
            (false, "combo_protection_survival")
        );
        assert_eq!(
            reason(Fixture::new(P1Casts::Exsanguinate(1))),
            (true, "combo_protection_reserved")
        );
    }

    /// CR 104.3e: a spell that makes P0 lose the game, and CR 104.2b +
    /// CR 104.1: one that makes P1 win it, are answered whatever P0's life.
    /// One that makes P1 itself lose is no threat to P0.
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_losing_the_game() {
        for p1_casts in [P1Casts::LoseTheGameAtP0, P1Casts::WinTheGame] {
            assert_eq!(
                reason(Fixture::new(p1_casts)),
                (false, "combo_protection_survival")
            );
        }
        assert_eq!(
            reason(Fixture::new(P1Casts::LoseTheGameSelf)),
            (true, "combo_protection_reserved")
        );
    }

    /// The same instructions with no subject, read as their resolvers read
    /// them: "wins the game" names its controller, P1; "loses the game" names
    /// the targeted player, P0.
    #[test]
    fn game_loss_with_no_subject_is_read_as_its_resolver_reads_it() {
        let drop_subject = |state: &mut GameState| {
            for entry in state.stack.iter_mut() {
                if let Some(ability) = entry.ability_mut() {
                    match &mut ability.effect {
                        Effect::WinTheGame { target } | Effect::LoseTheGame { target } => {
                            *target = None;
                        }
                        _ => {}
                    }
                }
            }
        };
        for p1_casts in [P1Casts::WinTheGame, P1Casts::LoseTheGameAtP0] {
            assert_eq!(
                reason_after(Fixture::new(p1_casts), drop_subject),
                (false, "combo_protection_survival")
            );
        }
    }

    /// A combo whose cards still to be cast cost more than one mana beyond
    /// what P0's sources make is not about to go off, and keeps nothing: with
    /// no Islands and Basalt Monolith still in hand, Monolith and Power
    /// Artifact cost five against no mana.
    #[test]
    fn a_complete_combo_out_of_reach_of_its_mana_keeps_nothing() {
        assert_eq!(
            reason(Fixture {
                monolith_in_play: false,
                islands: 0,
                ..Fixture::new(P1Casts::Creature)
            }),
            (false, "combo_protection_no_complete_combo")
        );
        assert_eq!(
            reason(Fixture {
                monolith_in_play: false,
                ..Fixture::new(P1Casts::Creature)
            }),
            (false, "combo_protection_no_complete_combo"),
            "five mana against two Islands is still out of reach"
        );
        assert_eq!(
            reason(Fixture {
                monolith_in_play: false,
                islands: 4,
                ..Fixture::new(P1Casts::Creature)
            }),
            (true, "combo_protection_reserved"),
            "a land drop away"
        );
    }

    /// The pursuit view answers for the deciding seat only: asked about P0's
    /// cast with P1's view, the policy stays out of it.
    #[test]
    fn another_seats_cast_is_not_held() {
        assert_eq!(
            reason(Fixture {
                context_seat: P1,
                ..Fixture::new(P1Casts::Creature)
            }),
            (false, "combo_protection_other_seat")
        );
    }

    /// CR 510.1a: two Hill Giants attacking P0 at 6 life, the stack empty, are
    /// lethal, so Teferi's Protection is cast. Blocked, or against 20 life,
    /// they are not, and it is kept. Fog is not combo protection at all, so it
    /// is never kept from a combat.
    #[test]
    fn lethal_combat_releases_protection_on_an_empty_stack() {
        let teferi = |p0_life, blocked| {
            reason(Fixture {
                protection: "Teferi's Protection",
                attackers: 2,
                blocked,
                p0_life,
                ..Fixture::new(P1Casts::Nothing)
            })
        };
        assert_eq!(teferi(6, false), (false, "combo_protection_survival"));
        assert_eq!(teferi(6, true), (true, "combo_protection_reserved"));
        assert_eq!(teferi(20, false), (true, "combo_protection_reserved"));
        assert_eq!(
            reason(Fixture {
                protection: "Fog",
                attackers: 2,
                p0_life: 6,
                ..Fixture::new(P1Casts::Nothing)
            }),
            (false, "combo_protection_not_protection")
        );
    }

    /// CR 702.19b + CR 702.4b: blocked, a Hill Giant with trample still deals
    /// its damage to P0; one with double strike deals it twice. One giant (3
    /// power) against P0 at 6 life is lethal only with double strike; two
    /// blocked giants only with trample.
    #[test]
    fn trample_and_double_strike_count_toward_lethal_combat() {
        let with = |keyword: Keyword| {
            move |state: &mut GameState| {
                for (_, object) in state.objects.iter_mut() {
                    if object.name == "Hill Giant" {
                        object.keywords.push(keyword.clone());
                    }
                }
            }
        };
        let teferi = |attackers, blocked| Fixture {
            protection: "Teferi's Protection",
            attackers,
            blocked,
            p0_life: 6,
            ..Fixture::new(P1Casts::Nothing)
        };
        assert_eq!(
            reason(teferi(1, false)),
            (true, "combo_protection_reserved")
        );
        assert_eq!(
            reason_after(teferi(1, false), with(Keyword::DoubleStrike)),
            (false, "combo_protection_survival")
        );
        assert_eq!(
            reason_after(teferi(2, true), with(Keyword::Trample)),
            (false, "combo_protection_survival")
        );
    }

    /// CR 702.90b + CR 104.3d: a Hill Giant with infect attacking P0 at 20
    /// life gives it poison counters, not life loss: lethal with seven
    /// counters already, not with six. CR 903.10a: as P0's opponent's
    /// commander it is lethal once it has dealt P0 18 of the 21 commander
    /// damage P0 loses to, not 17.
    #[test]
    fn infect_and_commander_damage_count_toward_lethal_combat() {
        let teferi = Fixture {
            protection: "Teferi's Protection",
            attackers: 1,
            p0_life: 20,
            ..Fixture::new(P1Casts::Nothing)
        };
        let giant = |state: &GameState| {
            state
                .objects
                .values()
                .find(|object| object.name == "Hill Giant")
                .map(|object| object.id)
                .expect("fixture premise: a Hill Giant attacks")
        };
        let infect_with = |poison: u32| {
            move |state: &mut GameState| {
                let id = giant(state);
                state
                    .objects
                    .get_mut(&id)
                    .unwrap()
                    .keywords
                    .push(Keyword::Infect);
                state.format_config.poison_counter_threshold = Some(10);
                state.players[0].poison_counters = poison;
            }
        };
        assert_eq!(
            reason_after(teferi, infect_with(7)),
            (false, "combo_protection_survival")
        );
        assert_eq!(
            reason_after(teferi, infect_with(6)),
            (true, "combo_protection_reserved")
        );
        let commander_with = |dealt: u32| {
            move |state: &mut GameState| {
                let id = giant(state);
                state.objects.get_mut(&id).unwrap().is_commander = true;
                state.format_config.commander_damage_threshold = Some(21);
                state
                    .commander_damage
                    .push(engine::types::game_state::CommanderDamageEntry {
                        player: P0,
                        commander: id,
                        damage: dealt,
                    });
            }
        };
        assert_eq!(
            reason_after(teferi, commander_with(18)),
            (false, "combo_protection_survival")
        );
        assert_eq!(
            reason_after(teferi, commander_with(17)),
            (true, "combo_protection_reserved")
        );
    }

    /// CR 104.3b: Lightning Bolt at P0 and a Hill Giant attacking it each deal
    /// 3. Neither alone is lethal at 6 life; together they are, so
    /// Counterspell is released. At 7 life they are not.
    #[test]
    fn combat_and_stack_damage_are_lethal_together() {
        let counter = |attackers, p0_life| {
            reason(Fixture {
                attackers,
                p0_life,
                ..Fixture::new(P1Casts::BoltAtP0)
            })
        };
        assert_eq!(counter(1, 6), (false, "combo_protection_survival"));
        assert_eq!(counter(1, 7), (true, "combo_protection_reserved"));
        assert_eq!(counter(0, 6), (true, "combo_protection_reserved"));
        assert_eq!(
            reason(Fixture {
                protection: "Teferi's Protection",
                attackers: 1,
                p0_life: 6,
                ..Fixture::new(P1Casts::Nothing)
            }),
            (true, "combo_protection_reserved")
        );
    }

    /// Essence Scatter cannot counter what the line casts, so it is not kept.
    #[test]
    fn a_creature_counter_is_not_kept_for_the_combo() {
        assert_eq!(
            reason(Fixture {
                protection: "Essence Scatter",
                ..Fixture::new(P1Casts::Creature)
            }),
            (false, "combo_protection_not_protection")
        );
    }

    /// CR 303.4a + CR 613.1b: an Aura that takes the permanent it enchants
    /// (Steal Artifact on Basalt Monolith, Control Magic on Grizzly Bears), a
    /// theft spell (Act of Treason), an exchange (Switcheroo) and a "gain
    /// control of each" (Subjugate the Hobbits) take a piece: the counterspell
    /// is spent.
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_a_theft_of_a_piece() {
        assert_eq!(
            reason(Fixture::new(P1Casts::StealArtifactOnTheMonolith)),
            (false, "combo_protection_answers_threat")
        );
        for p1_casts in [
            P1Casts::ControlMagicOnTheBears,
            P1Casts::ActOfTreasonOnTheBears,
            P1Casts::SwitcherooTheBears,
            P1Casts::SubjugateTheHobbits,
        ] {
            assert_eq!(
                reason(Fixture {
                    bears_in_combo: true,
                    ..Fixture::new(p1_casts)
                }),
                (false, "combo_protection_answers_threat")
            );
        }
    }

    /// CR 701.21a: "each player sacrifices a creature" (Innocent Blood) and
    /// "each opponent sacrifices a creature" (Liliana's Triumph) make P0
    /// sacrifice its only creature, a piece. With no creature piece, Innocent
    /// Blood leaves the combo alone.
    #[test]
    fn a_complete_combo_spends_its_counterspell_on_an_edict_for_each_player() {
        for p1_casts in [P1Casts::InnocentBlood, P1Casts::LilianasTriumph] {
            assert_eq!(
                reason(Fixture {
                    bears_in_combo: true,
                    ..Fixture::new(p1_casts)
                }),
                (false, "combo_protection_answers_threat")
            );
        }
        assert_eq!(
            reason(Fixture::new(P1Casts::InnocentBlood)),
            (true, "combo_protection_reserved")
        );
    }
}
