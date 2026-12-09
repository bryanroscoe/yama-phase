//! When to go off: play a certified line now, or hold it back a turn.
//!
//! A certified line ([`super::certify`]) wins if every opponent passes
//! (CR 117.3d). Before a *new* line is committed (never once one is being
//! played), [`go_off`] asks how likely an opponent is to answer it now, from
//! what the seat can know, and holds the line back for at most
//! [`MAX_HELD_TURNS`] of the seat's turns a game while that is likely, the seat
//! has no cover for it, and waiting does not risk the game.
//!
//! ## What the line exposes
//!
//! [`Exposure`]: the spells the line casts that can be countered (CR 701.6a),
//! and the seat's permanents it uses (targets, or activates abilities of),
//! which a response can remove: a spell or ability then finds its target
//! illegal as it resolves (CR 608.2b), and the line cannot go on.
//!
//! ## How likely an answer is
//!
//! [`answer_risk`] reads, for each opponent, only what the seat may know
//! (CR 400.2, CR 402.3): the opponent's hand size and untapped mana, and the
//! opponent's cards whose identity the seat sees (public zones, and a hand card
//! the opponent revealed; [`engine::ai_support::visible_identity_test`]). Of
//! those, the answers to this line it could cast with that mana: a
//! counterspell, while the line casts a spell; an instant-speed spell that can
//! target one of the line's permanents and destroy, exile, bounce or damage
//! it. Each unseen card in the opponent's hand is taken to be an answer at the
//! rate the seen cards show, pulled toward a deck-agnostic prior
//! ([`PRIOR_ANSWERS`] in [`PRIOR_CARDS`]). The opponent's hidden cards, its
//! deck list, its library order and the random stream are never read: two games
//! that differ only in what an opponent holds decide alike.
//!
//! An opponent with no card in hand or no untapped mana is no risk. A free
//! counterspell (an alternative cost) is outside the model.
//!
//! ## Cover
//!
//! [`covered`]: the seat holds protection
//! ([`crate::policies::combo_protection::is_protection`]) it can still pay for
//! at each spell the line exposes, read on the line's own states: the line is
//! replayed on a copy, and after each exposed cast (CR 117.3c: the caster
//! receives priority with the spell on the stack) the protection's cost is
//! checked against what the line left the seat. A line the seat can protect is
//! played now.
//!
//! ## Waiting
//!
//! The line is held back only if, at once, the risk is at least [`WAIT_RISK`],
//! there is no cover, no opponent shows lethal damage on the battlefield for
//! the seat's next turn, and the seat has held back fewer than
//! [`MAX_HELD_TURNS`] turns this game. A turn held back counts once, however
//! often the seat searches in it, and a later search in the same turn plays the
//! line if the risk has fallen. While it waits, ordinary play goes on, the
//! payoff stays held (`policies/combo_hold.rs`) and protection stays in hand
//! (`policies/combo_protection.rs`). A bad estimate costs one turn, never the
//! line.

use engine::ai_support::visible_identity_test;
use engine::analysis::loop_check::ShortcutResponse;
use engine::game::casting::can_pay_cost_after_auto_tap;
use engine::game::engine::apply_as_current_for_simulation;
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::game::players;
use engine::types::ability::{AbilityKind, TargetRef};
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::{GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use crate::ability_chain::collect_chain_effects;
use crate::features::control::is_counterspell_parts;
use crate::policies::chalice_avoidance::spell_can_be_countered;
use crate::policies::combo_protection::is_protection;
use crate::policies::context::collect_resolved_abilities;
use crate::policies::effect_classify::extract_target_filter;
use crate::policies::stack_awareness::{removal_step, RemovalStep};
use crate::session::AiSession;
use crate::zone_eval::available_mana;

use super::certify::LineStep;

/// The chance of an answer at or above which a line without cover is held
/// back. Chosen on the whole-game bench (`deck_knowledge_in_whole_games`, seeds
/// 1000-1079), against an opponent holding counterspells and artifact removal:
/// at 0.35 no game changed its winner, at 0.25 two turned into wins and none
/// into losses.
pub(crate) const WAIT_RISK: f64 = 0.25;

/// The deck-agnostic prior: as if the seat had already seen [`PRIOR_CARDS`] of
/// an opponent's cards, [`PRIOR_ANSWERS`] of them answers to the line. With no
/// card seen, an unseen card is an answer one time in twenty; each card the
/// opponent shows moves the rate toward what its cards show.
pub(crate) const PRIOR_ANSWERS: f64 = 0.5;

/// See [`PRIOR_ANSWERS`].
pub(crate) const PRIOR_CARDS: f64 = 10.0;

/// The seat's own turns a game in which it may hold a found line back.
pub(crate) const MAX_HELD_TURNS: usize = 1;

/// Whether to play a found line now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoOff {
    /// Play the line.
    Now,
    /// Hold the line back this turn.
    Wait,
}

/// What a certified line exposes to an opponent's response before it wins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Exposure {
    /// The spells the line casts that can be countered (CR 701.6a).
    pub(crate) spells: Vec<ObjectId>,
    /// The seat's permanents the line uses: those its spells and abilities
    /// target, and those it activates abilities of. Removed in response, a
    /// spell or ability that targets one finds its target illegal (CR 608.2b),
    /// and the line's later steps cannot use it.
    pub(crate) permanents: Vec<ObjectId>,
}

impl Exposure {
    /// What `steps`, a line `player` plays from `state`, exposes. Read on a
    /// replay of the line on a copy of `state`: a spell's targets are announced
    /// as it is cast (CR 601.2c), and the only legal target is taken without a
    /// prompt, so the steps alone do not name them.
    pub(crate) fn of(state: &GameState, player: PlayerId, steps: &[LineStep]) -> Self {
        let mut exposure = Exposure::default();
        // Read on the line's own states: a permanent the line itself puts onto
        // the battlefield is exposed once it is there.
        let own_permanent = |sim: &GameState, id: ObjectId| {
            sim.objects.get(&id).is_some_and(|object| {
                object.zone == Zone::Battlefield && object.controller == player
            })
        };
        replay(state, player, steps, |sim, step, moment| match moment {
            Moment::Before => match step.action() {
                GameAction::CastSpell { object_id, .. }
                    if spell_can_be_countered(sim, *object_id) =>
                {
                    push_new(&mut exposure.spells, *object_id);
                }
                GameAction::ActivateAbility { source_id, .. } if own_permanent(sim, *source_id) => {
                    push_new(&mut exposure.permanents, *source_id);
                }
                _ => {}
            },
            Moment::After => {
                let targets = sim
                    .stack
                    .iter()
                    .filter(|entry| entry.controller == player)
                    .filter_map(|entry| entry.ability())
                    .flat_map(collect_resolved_abilities)
                    .flat_map(|node| node.targets.iter())
                    .filter_map(|target| match target {
                        TargetRef::Object(id) => Some(*id),
                        TargetRef::Player(_) => None,
                    });
                for id in targets {
                    if own_permanent(sim, id) {
                        push_new(&mut exposure.permanents, id);
                    }
                }
            }
        });
        exposure
    }

    fn is_empty(&self) -> bool {
        self.spells.is_empty() && self.permanents.is_empty()
    }
}

fn push_new(ids: &mut Vec<ObjectId>, id: ObjectId) {
    if !ids.contains(&id) {
        ids.push(id);
    }
}

/// When [`replay`] shows a step: on the state it is taken at, or on the state
/// it leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    Before,
    After,
}

/// Play `steps`, a line `player` plays from `state`, on a copy of `state`,
/// showing `visit` each step before and after it. A line records only the
/// seat's own actions: as the search assumes, each opponent passes priority
/// (CR 117.3d) and accepts the seat's shortcut (CR 732.2c). Returns whether
/// every step was played; a step the reducer refuses, or a prompt the line
/// cannot answer, ends the replay.
fn replay(
    state: &GameState,
    player: PlayerId,
    steps: &[LineStep],
    mut visit: impl FnMut(&GameState, &LineStep, Moment),
) -> bool {
    let mut sim = state.clone();
    for step in steps {
        if !answer_for_opponents(&mut sim, player) {
            return false;
        }
        visit(&sim, step, Moment::Before);
        if apply_as_current_for_simulation(&mut sim, step.action().clone()).is_err() {
            return false;
        }
        visit(&sim, step, Moment::After);
    }
    true
}

/// Answer, as the line assumes, every prompt at `sim` that waits on another
/// player than `player`, until one waits on `player`. Returns false at a prompt
/// the line cannot answer.
fn answer_for_opponents(sim: &mut GameState, player: PlayerId) -> bool {
    loop {
        let action = match &sim.waiting_for {
            WaitingFor::Priority { player: waiting } if *waiting != player => {
                GameAction::PassPriority
            }
            WaitingFor::RespondToShortcut {
                player: waiting, ..
            } if *waiting != player => GameAction::RespondToShortcut {
                response: ShortcutResponse::Accept,
            },
            other => return other.acting_players().contains(&player),
        };
        if apply_as_current_for_simulation(sim, action).is_err() {
            return false;
        }
    }
}

/// Whether `player` plays `steps`, a certified line found at `state`, now or
/// holds it back this turn ([`GoOff`]). Records a turn held back in the seat's
/// deck plan.
pub(crate) fn go_off(
    state: &GameState,
    player: PlayerId,
    steps: &[LineStep],
    session: &AiSession,
) -> GoOff {
    let exposure = Exposure::of(state, player, steps);
    if exposure.is_empty() || answer_risk(state, player, &exposure) < WAIT_RISK {
        return GoOff::Now;
    }
    if under_pressure(state, player) || covered(state, player, steps, &exposure) {
        return GoOff::Now;
    }
    let Ok(mut plans) = session.combo_plans.write() else {
        return GoOff::Now;
    };
    let plan = plans.entry(player).or_default();
    if plan.held_back.contains(&state.turn_number) {
        return GoOff::Wait;
    }
    if plan.held_back.len() >= MAX_HELD_TURNS {
        return GoOff::Now;
    }
    plan.held_back.push(state.turn_number);
    tracing::debug!(?player, turn = state.turn_number, "combo line held back");
    GoOff::Wait
}

/// The chance, from what `player` can know at `state`, that some opponent
/// answers a line with `exposure` now: one minus the chance that none does
/// (see the module docs).
pub(crate) fn answer_risk(state: &GameState, player: PlayerId, exposure: &Exposure) -> f64 {
    let visible = visible_identity_test(state, player);
    let none_answers: f64 = players::opponents(state, player)
        .into_iter()
        .filter(|&opponent| !state.players[opponent.0 as usize].is_eliminated)
        .map(|opponent| 1.0 - opponent_risk(state, opponent, exposure, &visible))
        .product();
    1.0 - none_answers
}

/// The chance that `opponent` holds an answer to `exposure` it can cast now.
fn opponent_risk(
    state: &GameState,
    opponent: PlayerId,
    exposure: &Exposure,
    visible: &dyn Fn(ObjectId) -> bool,
) -> f64 {
    // CR 402.3: the seat may count the cards in another player's hand.
    let hand = state.players[opponent.0 as usize].hand.len();
    let mana = available_mana(state, opponent);
    if hand == 0 || mana == 0 {
        return 0.0;
    }
    let mut seen = 0usize;
    let mut answers = 0usize;
    for object in state.objects.values() {
        // CR 400.2 + CR 402.3: a card in a public zone, or one in the hand the
        // opponent revealed; never a hidden one. The library is left out
        // whatever the seat may have seen of it.
        if object.owner != opponent
            || object.zone == Zone::Library
            || !object.is_represented_by_a_card()
            || !visible(object.id)
        {
            continue;
        }
        seen += 1;
        if object.mana_cost.mana_value() <= mana && answers_exposure(state, object, exposure) {
            answers += 1;
        }
    }
    let rate = (answers as f64 + PRIOR_ANSWERS) / (seen as f64 + PRIOR_CARDS);
    1.0 - (1.0 - rate.clamp(0.0, 1.0)).powi(hand as i32)
}

/// Whether `card`, cast by its owner, answers a line with `exposure`: a
/// counterspell (CR 701.6a) while the line casts a spell, or a spell its owner
/// may cast at instant speed (CR 117.1a, CR 702.8a) that can target one of the
/// exposed permanents and destroy, exile, bounce or damage it.
fn answers_exposure(state: &GameState, card: &GameObject, exposure: &Exposure) -> bool {
    if !exposure.spells.is_empty() && is_counterspell_parts(&card.abilities) {
        return true;
    }
    let instant_speed = card.card_types.core_types.contains(&CoreType::Instant)
        || card.has_keyword(&Keyword::Flash);
    if exposure.permanents.is_empty() || !instant_speed {
        return false;
    }
    let ctx = FilterContext::from_source_with_controller(card.id, card.owner);
    card.abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .flat_map(collect_chain_effects)
        .filter(|effect| removal_step(effect).is_some_and(|step| step != RemovalStep::Counter))
        .filter_map(extract_target_filter)
        .any(|filter| {
            exposure
                .permanents
                .iter()
                .any(|&target| matches_target_filter(state, target, filter, &ctx))
        })
}

/// CR 508.1a: whether the creatures `player`'s opponents control could deal it
/// its life in combat on their next turn, unblocked. Waiting a turn there may
/// lose the game, so the line is played.
pub(crate) fn under_pressure(state: &GameState, player: PlayerId) -> bool {
    let opponents = players::opponents(state, player);
    let power: i32 = state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|object| {
            opponents.contains(&object.controller)
                && object.card_types.core_types.contains(&CoreType::Creature)
        })
        .map(|object| object.power.unwrap_or(0).max(0))
        .sum();
    power >= state.players[player.0 as usize].life
}

/// Whether `player` can protect every spell `steps` exposes: at each, after the
/// cast, it holds protection whose cost it can still pay (CR 117.3c, CR 601.2h).
/// With no spell exposed, protection payable now covers the exposed permanents.
/// The line is replayed on a copy of `state`; a step the reducer refuses leaves
/// the line uncovered.
pub(crate) fn covered(
    state: &GameState,
    player: PlayerId,
    steps: &[LineStep],
    exposure: &Exposure,
) -> bool {
    let protection: Vec<ObjectId> = state.players[player.0 as usize]
        .hand
        .iter()
        .copied()
        .filter(|id| state.objects.get(id).is_some_and(is_protection))
        .collect();
    if protection.is_empty() {
        return false;
    }
    let payable = |state: &GameState, except: Option<ObjectId>| {
        protection.iter().any(|&card| {
            Some(card) != except
                && state.objects.get(&card).is_some_and(|object| {
                    object.zone == Zone::Hand
                        && can_pay_cost_after_auto_tap(state, player, card, &object.mana_cost)
                })
        })
    };
    if exposure.spells.is_empty() {
        return payable(state, None);
    }
    let mut paid_up = true;
    let played = replay(state, player, steps, |sim, step, moment| {
        if moment == Moment::After {
            if let Some(spell) = step.cast().filter(|spell| exposure.spells.contains(spell)) {
                paid_up &= payable(sim, Some(spell));
            }
        }
    });
    played && paid_up
}
