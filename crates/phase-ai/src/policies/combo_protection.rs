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
//! So while such a combo is complete, this policy rejects casting a protection
//! card, unless:
//!
//! - an opponent's spell or ability on the stack would counter, destroy, exile,
//!   bounce or damage one of the combo's cards: a permanent of the seat's, or a
//!   spell or ability of the seat's on the stack (this is what the card is kept
//!   for); or
//! - the seat loses without it: the opponents' spells and abilities on the stack
//!   deal the seat at least its life in damage (CR 120.3a, CR 104.3b).
//!
//! A rejection, not a score: at an ordinary root decision the search weighs a
//! policy score at a tenth of the position it leads to, at a stack response at
//! 0.35, and the exceptions are what make a rejection safe.
//!
//! Only the deciding seat's own pursuit is read ([`crate::context::AiContext::pursuit`]):
//! its own hand and the stack, never another seat's hidden cards or rehearsal.
//! A seat with no complete combo, and every seat without a catalog, decides as
//! it did without this policy.

use engine::game::effects::stack_reach::stack_entry_node_reach;
use engine::game::game_object::GameObject;
use engine::types::ability::{AbilityKind, Effect, QuantityExpr, TargetRef};
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::player::PlayerId;

use crate::features::control::is_counterspell_parts;
use crate::features::DeckFeatures;

use super::context::PolicyContext;
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use super::self_protection_classify::ability_grants_self_protection;
use super::stack_awareness::{nodes_acting_on, removes_or_damages};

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
        if stack_damage_to(ctx.state, ctx.ai_player)
            >= ctx.state.players[ctx.ai_player.0 as usize].life.max(0)
        {
            return PolicyVerdict::neutral(PolicyReason::new("combo_protection_survival"));
        }
        PolicyVerdict::reject(
            PolicyReason::new("combo_protection_reserved")
                .with_fact("complete_cards", complete.len() as i64),
        )
    }
}

/// Whether `object` is protection a seat can hold for the turn its combo goes
/// off: a spell it may cast at instant speed (CR 117.1a; an instant, or a card
/// with flash, CR 702.8a) that counters a spell (CR 701.6a) or gives the seat's
/// permanents a protective quality (hexproof, shroud, indestructible,
/// protection, phasing out or damage prevention: CR 702.11b, CR 702.18a,
/// CR 702.12b, CR 702.16a). Structural, by the card's own abilities.
pub(crate) fn is_protection(object: &GameObject) -> bool {
    let instant_speed = object.card_types.core_types.contains(&CoreType::Instant)
        || object.has_keyword(&Keyword::Flash);
    instant_speed
        && (is_counterspell_parts(&object.abilities)
            || object
                .abilities
                .iter()
                .filter(|ability| ability.kind == AbilityKind::Spell)
                .any(ability_grants_self_protection))
}

/// Whether an opponent's spell or ability on the stack would counter, destroy,
/// exile, bounce or damage one of `cards`: a permanent `player` controls, or a
/// spell or ability of `player`'s on the stack (by its source's name). CR 701.6a,
/// CR 701.8a, CR 120.3.
fn combo_card_threatened(state: &GameState, player: PlayerId, cards: &[&str]) -> bool {
    let named = |object: &GameObject| {
        cards
            .iter()
            .any(|card| card.eq_ignore_ascii_case(&object.name))
    };
    let permanents = state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|object| object.controller == player && named(object))
        .map(|object| object.id);
    let spells = state
        .stack
        .iter()
        .filter(|entry| entry.controller == player)
        .filter(|entry| {
            state
                .objects
                .get(&entry.source_id)
                .is_some_and(|source| named(source))
        })
        .map(|entry| entry.id);
    let exposed: Vec<ObjectId> = permanents.chain(spells).collect();
    exposed.into_iter().any(|id| {
        nodes_acting_on(state, id, removes_or_damages)
            .iter()
            .any(|reach| reach.node.controller != player)
    })
}

/// The damage with a fixed amount that the opponents' spells and abilities on
/// the stack would deal `player` (CR 120.3a: damage to a player is life lost).
/// An amount only known at resolution (an X) counts nothing.
fn stack_damage_to(state: &GameState, player: PlayerId) -> i32 {
    state
        .stack
        .iter()
        .filter(|entry| entry.controller != player)
        .flat_map(|entry| stack_entry_node_reach(state, entry))
        .filter(|reach| reach.acted_on.contains(&TargetRef::Player(player)))
        .map(|reach| match &reach.node.effect {
            Effect::DealDamage {
                amount: QuantityExpr::Fixed { value },
                ..
            } => (*value).max(0),
            _ => 0,
        })
        .sum()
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
    #[derive(Clone, Copy)]
    enum P1Casts {
        /// Hill Giant: a creature spell, no threat to the combo.
        Creature,
        /// Shatter ("Destroy target artifact.") at Basalt Monolith.
        ShatterTheMonolith,
        /// Lightning Bolt ("Lightning Bolt deals 3 damage to any target.") at P0.
        BoltAtP0,
    }

    /// The reason P0's Counterspell gets, in answer to what P1 cast, while P0
    /// holds Basalt Monolith on the battlefield and Power Artifact and Walking
    /// Ballista in hand at `p0_life`. With `catalog`, P0's session holds the
    /// combo and its winning rehearsal; `artifact_drawn` false leaves Power
    /// Artifact in P0's library, so the combo is not complete.
    fn counterspell_reason(
        p1_casts: P1Casts,
        catalog: bool,
        artifact_drawn: bool,
        p0_life: i32,
    ) -> (bool, &'static str) {
        let db = shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_life(P0, p0_life);
        let monolith = scenario.add_real_card(P0, "Basalt Monolith", Zone::Battlefield, db);
        let artifact_zone = if artifact_drawn {
            Zone::Hand
        } else {
            Zone::Library
        };
        scenario.add_real_card(P0, "Power Artifact", artifact_zone, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        let counterspell = scenario.add_real_card(P0, "Counterspell", Zone::Hand, db);
        for _ in 0..2 {
            scenario.add_real_card(P0, "Island", Zone::Battlefield, db);
        }
        let spell_name = match p1_casts {
            P1Casts::Creature => "Hill Giant",
            P1Casts::ShatterTheMonolith => "Shatter",
            P1Casts::BoltAtP0 => "Lightning Bolt",
        };
        let spell = scenario.add_real_card(P1, spell_name, Zone::Hand, db);
        for _ in 0..4 {
            scenario.add_real_card(P1, "Mountain", Zone::Battlefield, db);
        }
        let mut runner = scenario.build();
        {
            let state = runner.state_mut();
            crate::test_support::register_deck_lists(state, Some(db));
            state.active_player = P1;
            state.priority_player = P1;
            state.waiting_for = WaitingFor::Priority { player: P1 };
        }
        let cast = runner.cast(spell);
        let cast = match p1_casts {
            P1Casts::Creature => cast,
            P1Casts::ShatterTheMonolith => cast.target_object(monolith),
            P1Casts::BoltAtP0 => cast.target_player(P0),
        };
        cast.commit();
        // CR 117.3c: P1 holds priority after casting; it passes to P0.
        runner.act(GameAction::PassPriority).expect("P1 passes");
        let state = runner.state();
        assert_eq!(
            state.waiting_for,
            WaitingFor::Priority { player: P0 },
            "fixture premise: P0 answers P1's spell"
        );
        let combo = CatalogCombo {
            id: "c".to_string(),
            cards: vec!["Basalt Monolith".to_string(), "Power Artifact".to_string()],
        };
        let mut session = AiSession::from_game(state);
        if catalog {
            session = session.with_combos(P0, vec![combo]).with_rehearsals(
                P0,
                [(
                    "c".to_string(),
                    Rehearsal::Wins {
                        with: vec!["Walking Ballista".to_string()],
                        cast: vec!["Power Artifact".to_string()],
                        setup: Vec::new(),
                        makes: Vec::new(),
                    },
                )],
            );
        }
        let config = AiConfig::default();
        let context = build_ai_context_with_session(state, P0, &config, Arc::new(session));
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

    /// Counterspell ("Counter target spell.") is protection; Lightning Bolt and
    /// Hill Giant are not.
    #[test]
    fn protection_is_an_instant_speed_counterspell_or_protective_spell() {
        let db = shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let ids: Vec<_> = ["Counterspell", "Lightning Bolt", "Hill Giant"]
            .into_iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        let runner = scenario.build();
        let protection: Vec<bool> = ids
            .iter()
            .map(|id| is_protection(&runner.state().objects[id]))
            .collect();
        assert_eq!(protection, vec![true, false, false]);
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
}
