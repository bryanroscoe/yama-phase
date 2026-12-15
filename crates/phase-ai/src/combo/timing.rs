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
//! The prior is split among the opponents still in the game: it stands for how
//! often a table holds an answer, so a pod of four, with three times the hands
//! to draw one from, is not taken to hold three times the answers before any
//! of them shows one. Two-player games read the whole prior.
//!
//! An opponent with no card in hand or no untapped mana is no risk. A free
//! counterspell (an alternative cost, CR 118.9) is outside the model: the
//! engine has no production check of whether an alternative cost is payable,
//! so neither the opponents' free answers nor the seat's own free protection
//! are counted.
//!
//! ## Cover
//!
//! [`covered`]: the seat holds protection that answers what the line fears,
//! which it can still pay for. A spell of the line is covered only by a
//! counterspell ([`crate::policies::combo_protection::is_counter_protection`]):
//! a spell that protects permanents does nothing for a spell on the stack. The
//! line is replayed on a copy, and after each exposed cast (CR 117.3c: the
//! caster receives priority with the spell on the stack) the counterspell's
//! cost is checked against what the line left the seat. A line that exposes
//! only permanents is covered by a spell that protects them
//! ([`crate::policies::combo_protection::is_permanent_protection`]) payable
//! now, or by a counterspell while every answer the seat has seen can be
//! countered. A line the seat can protect is played now.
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
//!
//! The check shares the search's deadline: once it has passed, the line is
//! played, as it was before this check existed.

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
use engine::util::Deadline;

use crate::ability_chain::collect_chain_effects;
use crate::features::control::is_counterspell_parts;
use crate::policies::chalice_avoidance::spell_can_be_countered;
use crate::policies::combo_protection::{is_counter_protection, is_permanent_protection};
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

/// The prompts [`answer_for_opponents`] answers for the opponents before one
/// step of the line, at most: a pass from each opponent at each priority, with
/// room for shortcut offers. A replay that needs more ends there.
const MAX_ANSWERS_PER_STEP: usize = 32;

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
    pub(crate) fn of(
        state: &GameState,
        player: PlayerId,
        steps: &[LineStep],
        deadline: Deadline,
    ) -> Self {
        let mut exposure = Exposure::default();
        // Read on the line's own states: a permanent the line itself puts onto
        // the battlefield is exposed once it is there.
        let own_permanent = |sim: &GameState, id: ObjectId| {
            sim.objects.get(&id).is_some_and(|object| {
                object.zone == Zone::Battlefield && object.controller == player
            })
        };
        replay(
            state,
            player,
            steps,
            deadline,
            |sim, step, moment| match moment {
                Moment::Before => match step.action() {
                    GameAction::CastSpell { object_id, .. }
                        if spell_can_be_countered(sim, *object_id) =>
                    {
                        push_new(&mut exposure.spells, *object_id);
                    }
                    GameAction::ActivateAbility { source_id, .. }
                        if own_permanent(sim, *source_id) =>
                    {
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
            },
        );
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
/// every step was played; a step the reducer refuses, a prompt the line cannot
/// answer, or `deadline` passing ends the replay.
fn replay(
    state: &GameState,
    player: PlayerId,
    steps: &[LineStep],
    deadline: Deadline,
    mut visit: impl FnMut(&GameState, &LineStep, Moment),
) -> bool {
    let mut sim = state.clone();
    for step in steps {
        if deadline.expired() || !answer_for_opponents(&mut sim, player) {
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
/// the line cannot answer, and after [`MAX_ANSWERS_PER_STEP`] answers.
fn answer_for_opponents(sim: &mut GameState, player: PlayerId) -> bool {
    for _ in 0..MAX_ANSWERS_PER_STEP {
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
    false
}

/// Whether `player` plays `steps`, a certified line found at `state`, now or
/// holds it back this turn ([`GoOff`]). Records a turn held back in the seat's
/// deck plan. Once `deadline`, the search's, has passed, the line is played.
pub(crate) fn go_off(
    state: &GameState,
    player: PlayerId,
    steps: &[LineStep],
    session: &AiSession,
    deadline: Deadline,
) -> GoOff {
    if deadline.expired() {
        return GoOff::Now;
    }
    let exposure = Exposure::of(state, player, steps, deadline);
    if deadline.expired()
        || exposure.is_empty()
        || answer_risk(state, player, &exposure) < WAIT_RISK
        || under_pressure(state, player)
    {
        return GoOff::Now;
    }
    // A replay the deadline cut short says nothing of cover: the line is played.
    if covered(state, player, steps, &exposure, deadline) || deadline.expired() {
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
    let opponents: Vec<PlayerId> = players::opponents(state, player)
        .into_iter()
        .filter(|&opponent| !state.players[opponent.0 as usize].is_eliminated)
        .collect();
    // The table's prior, split among those still in the game (module docs).
    let prior_answers = PRIOR_ANSWERS / opponents.len().max(1) as f64;
    let none_answers: f64 = opponents
        .into_iter()
        .map(|opponent| 1.0 - opponent_risk(state, opponent, exposure, prior_answers, &visible))
        .product();
    1.0 - none_answers
}

/// The chance that `opponent` holds an answer to `exposure` it can cast now,
/// with `prior_answers` answers in [`PRIOR_CARDS`] as its prior.
fn opponent_risk(
    state: &GameState,
    opponent: PlayerId,
    exposure: &Exposure,
    prior_answers: f64,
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
    let rate = (answers as f64 + prior_answers) / (seen as f64 + PRIOR_CARDS);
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

/// Whether `player` can protect what `steps` exposes. Each spell the line
/// casts needs a counterspell (CR 701.6a) the seat can still pay for after the
/// cast (CR 117.3c, CR 601.2h): protection for permanents does not stop a
/// counterspell. A line that exposes only permanents needs, payable now, a
/// spell that protects them, or a counterspell while every answer the seat has
/// seen ([`seen_answers_counterable`]) is a spell it can counter. The line is
/// replayed on a copy of `state`; a step the reducer refuses, or `deadline`
/// passing, leaves the line uncovered.
pub(crate) fn covered(
    state: &GameState,
    player: PlayerId,
    steps: &[LineStep],
    exposure: &Exposure,
    deadline: Deadline,
) -> bool {
    let hand = &state.players[player.0 as usize].hand;
    let held = |test: fn(&GameObject) -> bool| -> Vec<ObjectId> {
        hand.iter()
            .copied()
            .filter(|id| state.objects.get(id).is_some_and(test))
            .collect()
    };
    let counters = held(is_counter_protection);
    let payable = |cards: &[ObjectId], state: &GameState, except: Option<ObjectId>| {
        cards.iter().any(|&card| {
            Some(card) != except
                && state.objects.get(&card).is_some_and(|object| {
                    object.zone == Zone::Hand
                        && can_pay_cost_after_auto_tap(state, player, card, &object.mana_cost)
                })
        })
    };
    if exposure.spells.is_empty() {
        return payable(&held(is_permanent_protection), state, None)
            || (payable(&counters, state, None)
                && seen_answers_counterable(state, player, exposure));
    }
    if counters.is_empty() {
        return false;
    }
    let mut paid_up = true;
    let played = replay(state, player, steps, deadline, |sim, step, moment| {
        if moment == Moment::After {
            if let Some(spell) = step.cast().filter(|spell| exposure.spells.contains(spell)) {
                paid_up &= payable(&counters, sim, Some(spell));
            }
        }
    });
    played && paid_up
}

/// Whether every answer to `exposure` that `player` has seen an opponent hold
/// (as [`opponent_risk`] reads them) is a spell `player` can counter: none of
/// them can't be countered (CR 101.2). The unseen ones are, by the
/// deck-agnostic prior, spells too.
fn seen_answers_counterable(state: &GameState, player: PlayerId, exposure: &Exposure) -> bool {
    let visible = visible_identity_test(state, player);
    let opponents = players::opponents(state, player);
    state.objects.values().all(|object| {
        !opponents.contains(&object.owner)
            || object.zone == Zone::Library
            || !object.is_represented_by_a_card()
            || !visible(object.id)
            || !answers_exposure(state, object, exposure)
            || spell_can_be_countered(state, object.id)
    })
}

#[cfg(test)]
mod tests {
    use engine::game::scenario::{GameScenario, P0};
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::types::game_state::LoopDetectionMode;
    use engine::types::phase::Phase;

    use super::*;
    use crate::combo::certify::{find_winning_line, SearchOutcome};
    use crate::test_support::shared_integration_card_db;

    /// A game of `shown.len() + 1` seats, P0 in its first main phase with
    /// Basalt Monolith on the battlefield, Power Artifact and Walking Ballista
    /// in hand and two Islands. Each opponent has two Islands open, three cards
    /// in hand (Hill Giants, hidden) and its entry of `shown` in its graveyard,
    /// public. Returns the state and Power Artifact.
    fn table(shown: &[&[&str]]) -> (GameState, ObjectId) {
        let db = shared_integration_card_db();
        let mut scenario = GameScenario::new_n_player(shown.len() as u8 + 1, 42);
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_real_card(P0, "Basalt Monolith", Zone::Battlefield, db);
        let artifact = scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        for _ in 0..2 {
            scenario.add_real_card(P0, "Island", Zone::Battlefield, db);
        }
        for (seat, graveyard) in shown.iter().enumerate() {
            let opponent = PlayerId(seat as u8 + 1);
            for _ in 0..2 {
                scenario.add_real_card(opponent, "Island", Zone::Battlefield, db);
            }
            for _ in 0..3 {
                scenario.add_real_card(opponent, "Hill Giant", Zone::Hand, db);
            }
            for card in *graveyard {
                scenario.add_real_card(opponent, card, Zone::Graveyard, db);
            }
        }
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        state.loop_detection = LoopDetectionMode::Interactive;
        (runner.state().clone(), artifact)
    }

    const NO_ANSWERS: &[&str] = &["Hill Giant", "Hill Giant", "Hill Giant"];
    const ANSWERS: &[&str] = &["Counterspell", "Counterspell", "Counterspell"];

    /// The chance that some opponent counters Power Artifact, at `shown`.
    fn counter_risk(shown: &[&[&str]]) -> f64 {
        let (state, artifact) = table(shown);
        let exposure = Exposure {
            spells: vec![artifact],
            permanents: Vec::new(),
        };
        answer_risk(&state, P0, &exposure)
    }

    /// The deck-agnostic prior is the table's, split among the opponents: three
    /// opponents who have each shown three cards, none an answer, are no more
    /// likely to answer than [`WAIT_RISK`]. Read whole for each of them, the
    /// prior alone would hold the line. One of them showing three Counterspells
    /// holds it.
    #[test]
    fn a_pod_of_four_splits_the_prior_among_the_opponents() {
        let quiet = counter_risk(&[NO_ANSWERS, NO_ANSWERS, NO_ANSWERS]);
        assert!(quiet < WAIT_RISK, "risk {quiet}");
        let one_shows = counter_risk(&[ANSWERS, NO_ANSWERS, NO_ANSWERS]);
        assert!(one_shows >= WAIT_RISK, "risk {one_shows}");
    }

    /// Two players read the whole prior: one opponent with three cards in hand,
    /// and five cards seen, none an answer (two Islands open and three Hill
    /// Giants in its graveyard).
    #[test]
    fn a_two_player_game_reads_the_whole_prior() {
        let rate = PRIOR_ANSWERS / (5.0 + PRIOR_CARDS);
        let expected = 1.0 - (1.0 - rate).powi(3);
        assert!((counter_risk(&[NO_ANSWERS]) - expected).abs() < 1e-9);
    }

    /// The search's deadline bounds the check: once it has passed, the line is
    /// played as it was before the check. With time left, the same line is
    /// held back across from an opponent who has shown three Counterspells.
    #[test]
    fn a_passed_deadline_plays_the_line() {
        let (state, _) = table(&[ANSWERS]);
        let pieces = ["Basalt Monolith".to_string(), "Power Artifact".to_string()];
        let SearchOutcome::Found(steps) = find_winning_line(
            &state,
            P0,
            &pieces,
            Deadline::none(),
            crate::combo::drive::FinishRule::Reserved(&[]),
        ) else {
            panic!("fixture premise: the line is found");
        };
        let decide = |deadline| go_off(&state, P0, &steps, &AiSession::from_game(&state), deadline);
        assert_eq!(decide(Deadline::none()), GoOff::Wait);
        assert_eq!(decide(Deadline::after(0)), GoOff::Now);
    }
}
