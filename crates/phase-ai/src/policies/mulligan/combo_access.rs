//! `ComboAccessMulligan` — opening hands scored by what they offer toward the
//! combos the seat rehearsed and won with.
//!
//! CR 103.5: deciding whether to keep an opening hand. The inputs carry
//! [`crate::combo::plan::HandAccess`]: for every live combo (a rehearsal won
//! with it and every card it is missing may still be in the library), how many
//! of its cards the hand is still short once its pieces and the tutors that can
//! find a missing card are counted. A seat without a catalog, or without a
//! rehearsed win, sees an empty access and this policy abstains.
//!
//! The policy only ever adds a delta. It never forces a keep (a combo hand
//! with one land is still a mulligan: the land policies' `ForceMulligan`
//! decides it) and never forces a mulligan (the card floor and the land checks
//! own those). The deltas sit against `KeepablesByLandCount`'s `+3.0` for a
//! sound hand, so they decide the hands the archetype policies mark down and
//! leave sound and unsound hands to the other policies.
//!
//! | Hand | Exhibition, Core, Upgraded | Optimized, Cedh |
//! |---|---|---|
//! | No live combo | 0 | 0 |
//! | Short 0 cards | `+COMPLETE` | `+COMPLETE` |
//! | Short 1 card | `+ONE_AWAY` | `+ONE_AWAY` |
//! | Short 2 or more, some access | 0 | 0 |
//! | No access to any live combo | 0 | `−NO_ACCESS_FREE` while the next mulligan is free (CR 103.5c), else `−NO_ACCESS_FIRST_HAND` on the first hand, else 0 |
//!
//! A casual table keeps a fair hand without the combo: in Commander most
//! seven-card hands hold no piece and no tutor, so mulliganing for access is
//! only right where the table expects the combo.

use engine::game::bracket_estimate::CommanderBracketTier;
use engine::game::mulligan::kept_hand_size_after;
use engine::types::game_state::WaitingFor;

use crate::policies::registry::{PolicyId, PolicyReason};

use super::{MulliganInputs, MulliganPolicy, MulliganScore};

/// The hand holds a live combo, or holds it bar what its tutors find.
const COMPLETE: f64 = 4.0;
/// The hand is one card short of a live combo after its tutors are counted.
const ONE_AWAY: f64 = 2.0;
/// No access at all, and the next mulligan costs no card (CR 103.5c): larger
/// than a sound hand's sum at a cEDH table (`KeepablesByLandCount`'s `+3.0`
/// plus `BracketKeepablesMulligan`'s `+1.0` baseline), so a free mulligan is
/// taken for a hand that cannot reach the combo.
const NO_ACCESS_FREE: f64 = 5.0;
/// No access at all on the first hand, when the next mulligan costs a card:
/// enough to send back a marginal hand, not a sound one.
const NO_ACCESS_FIRST_HAND: f64 = 2.0;

pub struct ComboAccessMulligan;

impl MulliganPolicy for ComboAccessMulligan {
    fn id(&self) -> PolicyId {
        PolicyId::ComboAccessMulligan
    }

    fn evaluate(&self, inputs: &MulliganInputs<'_>) -> MulliganScore {
        let MulliganInputs {
            state,
            features,
            mulligans_taken,
            combo,
            ..
        } = *inputs;
        let Some(best) = combo.best() else {
            return MulliganScore::Score {
                delta: 0.0,
                reason: PolicyReason::new("combo_access_no_live_combo"),
            };
        };
        let facts = |reason: PolicyReason| {
            reason
                .with_fact("short", i64::from(best.short))
                .with_fact("size", i64::from(best.size))
                .with_fact("pieces_in_hand", i64::from(best.pieces_in_hand))
                .with_fact("tutors_in_hand", i64::from(best.tutors_in_hand))
        };
        match best.short {
            0 => {
                return MulliganScore::Score {
                    delta: COMPLETE,
                    reason: facts(PolicyReason::new("combo_access_complete")),
                }
            }
            1 => {
                return MulliganScore::Score {
                    delta: ONE_AWAY,
                    reason: facts(PolicyReason::new("combo_access_one_away")),
                }
            }
            _ => {}
        }
        if !combo.has_no_access() || !expects_the_combo(features.effective_bracket_tier.tier()) {
            return MulliganScore::Score {
                delta: 0.0,
                reason: facts(PolicyReason::new("combo_access_far")),
            };
        }
        // CR 103.5c: in a multiplayer game the first mulligan does not count
        // toward the cards put on the bottom. `kept_hand_size_after` is the
        // engine's single authority for the kept hand size; the next mulligan
        // is free when it keeps as many cards as keeping now does.
        let next_is_free = match &state.waiting_for {
            WaitingFor::MulliganDecision {
                free_first_mulligan,
                ..
            } => {
                kept_hand_size_after(mulligans_taken.saturating_add(1), *free_first_mulligan)
                    == kept_hand_size_after(mulligans_taken, *free_first_mulligan)
            }
            _ => false,
        };
        let delta = if next_is_free {
            -NO_ACCESS_FREE
        } else if mulligans_taken == 0 {
            -NO_ACCESS_FIRST_HAND
        } else {
            0.0
        };
        MulliganScore::Score {
            delta,
            reason: facts(PolicyReason::new("combo_access_none_in_hand"))
                .with_fact("next_is_free", i64::from(next_is_free))
                .with_fact("mulligans_taken", i64::from(mulligans_taken)),
        }
    }
}

/// Whether a table at `tier` expects the combo, so a hand that cannot reach it
/// is worth a mulligan. Casual tables keep a fair hand without it.
fn expects_the_combo(tier: CommanderBracketTier) -> bool {
    match tier {
        CommanderBracketTier::Exhibition
        | CommanderBracketTier::Core
        | CommanderBracketTier::Upgraded => false,
        CommanderBracketTier::Optimized | CommanderBracketTier::Cedh => true,
    }
}

#[cfg(test)]
mod tests {
    use engine::game::bracket_estimate::effective_tier;
    use engine::game::scenario::{GameScenario, P0};
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::types::game_state::GameState;
    use engine::types::identifiers::ObjectId;
    use engine::types::zones::Zone;
    use strum::IntoEnumIterator;

    use super::*;
    use crate::combo::plan::{HandAccess, PursuitView};
    use crate::combo::{CatalogCombo, Rehearsal};
    use crate::features::DeckFeatures;
    use crate::plan::PlanSnapshot;
    use crate::policies::mulligan::{MulliganDecision, MulliganRegistry, TurnOrder};
    use crate::session::AiSession;

    /// A board of `players` seats on the mulligan step (CR 103.5c: `free_first` for a
    /// multiplayer game), P0 holding the real cards `hand` with `library` in its library and its
    /// deck list registered. Returns the state and the hand.
    fn opening_hand(
        players: u8,
        free_first: bool,
        hand: &[&str],
        library: &[&str],
    ) -> (GameState, Vec<ObjectId>) {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = if players == 2 {
            GameScenario::new()
        } else {
            GameScenario::new_n_player(players, 7)
        };
        let cards: Vec<ObjectId> = hand
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        state.waiting_for = WaitingFor::MulliganDecision {
            pending: Vec::new(),
            free_first_mulligan: free_first,
            declared: Vec::new(),
        };
        (state, cards)
    }

    /// What P0's hand offers toward `combo`, rehearsed to `rehearsal`.
    fn access(
        state: &GameState,
        hand: &[ObjectId],
        combo: &[&str],
        rehearsal: Rehearsal,
    ) -> HandAccess {
        let entry = CatalogCombo {
            id: "combo".to_string(),
            cards: combo.iter().map(|card| card.to_string()).collect(),
        };
        let session = AiSession::from_game(state)
            .with_combos(P0, vec![entry])
            .with_rehearsals(P0, [("combo".to_string(), rehearsal)]);
        PursuitView::of(&session, P0).hand_access(state, hand)
    }

    /// Basalt Monolith + Power Artifact's rehearsed win: Walking Ballista spends the mana.
    fn mana_combo_wins() -> Rehearsal {
        Rehearsal::Wins {
            with: vec!["Walking Ballista".to_string()],
            cast: vec!["Power Artifact".to_string()],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        }
    }

    const MANA_COMBO: [&str; 2] = ["Basalt Monolith", "Power Artifact"];

    fn features_at(tier: CommanderBracketTier) -> DeckFeatures {
        DeckFeatures {
            effective_bracket_tier: effective_tier(Some(tier), None),
            ..DeckFeatures::default()
        }
    }

    fn decide(
        state: &GameState,
        hand: &[ObjectId],
        features: &DeckFeatures,
        mulligans_taken: u8,
        combo: &HandAccess,
    ) -> MulliganDecision {
        MulliganRegistry::default().evaluate_hand(
            &MulliganInputs::new(
                hand,
                state,
                features,
                &PlanSnapshot::default(),
                TurnOrder::OnPlay,
                mulligans_taken,
            )
            .with_combo(combo),
        )
    }

    /// The `(delta, reason)` `id` gave in `decision`; panics when it gave no score.
    fn score_of(decision: &MulliganDecision, id: PolicyId) -> (f64, &'static str) {
        decision
            .trace
            .iter()
            .find_map(|(policy, score)| match score {
                MulliganScore::Score { delta, reason } if *policy == id => {
                    Some((*delta, reason.kind))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{id:?} gave no score: {:?}", decision.trace))
    }

    /// A deck committed to landfall, aristocrats and go-wide tokens marks down a hand with none
    /// of their cards (−1 each), which sums with the land policy's +3 to zero: a mulligan.
    /// The same hand holds Basalt Monolith and Demonic Tutor, one card short of the rehearsed
    /// combo, and is kept with the policy's reason in the trace.
    #[test]
    fn a_hand_one_card_short_of_the_combo_is_kept_over_the_archetype_markdowns() {
        let (state, hand) = opening_hand(
            2,
            false,
            &[
                "Basalt Monolith",
                "Demonic Tutor",
                "Walking Corpse",
                "Gifted Aetherborn",
                "Swamp",
                "Swamp",
                "Swamp",
            ],
            &["Power Artifact", "Walking Ballista", "Swamp"],
        );
        let mut features = features_at(CommanderBracketTier::Core);
        features.landfall.commitment = 0.9;
        features.aristocrats.commitment = 0.9;
        features.tokens_wide.commitment = 0.9;
        let combo = access(&state, &hand, &MANA_COMBO, mana_combo_wins());

        let control = decide(&state, &hand, &features, 0, &HandAccess::NONE);
        assert!(
            !control.keep,
            "premise: summed to zero: {:?}",
            control.trace
        );
        assert_eq!(
            score_of(&control, PolicyId::ComboAccessMulligan),
            (0.0, "combo_access_no_live_combo")
        );

        let decision = decide(&state, &hand, &features, 0, &combo);
        assert!(decision.keep, "{:?}", decision.trace);
        assert_eq!(
            score_of(&decision, PolicyId::ComboAccessMulligan),
            (ONE_AWAY, "combo_access_one_away")
        );
    }

    /// The combo's cards in a one-land hand: still a mulligan. The policy adds its delta and
    /// the land policy's veto decides.
    #[test]
    fn a_combo_hand_with_one_land_is_still_mulliganed() {
        let (state, hand) = opening_hand(
            2,
            false,
            &[
                "Basalt Monolith",
                "Power Artifact",
                "Walking Ballista",
                "Demonic Tutor",
                "Walking Corpse",
                "Gifted Aetherborn",
                "Swamp",
            ],
            &["Swamp", "Island"],
        );
        let combo = access(&state, &hand, &MANA_COMBO, mana_combo_wins());
        let decision = decide(
            &state,
            &hand,
            &features_at(CommanderBracketTier::Core),
            0,
            &combo,
        );
        assert!(!decision.keep, "{:?}", decision.trace);
        assert_eq!(
            score_of(&decision, PolicyId::ComboAccessMulligan),
            (COMPLETE, "combo_access_complete")
        );
        assert!(decision.trace.iter().any(|(policy, score)| {
            *policy == PolicyId::KeepablesByLandCount
                && matches!(score, MulliganScore::ForceMulligan { reason } if reason.kind == "hand_too_few_lands")
        }));
    }

    /// The no-access row by tier: casual tables keep a fair hand; at Optimized and cEDH a hand
    /// with no card of the combo and no tutor that finds one is marked down by the larger delta
    /// while the next mulligan is free (CR 103.5c: a multiplayer game's first), the smaller on a
    /// two-player first hand, and not at all once a mulligan was taken.
    #[test]
    fn a_hand_without_access_is_marked_down_only_where_the_table_expects_the_combo() {
        let hand_cards = [
            "Mystical Tutor",
            "Counterspell",
            "Brainstorm",
            "Grizzly Bears",
            "Island",
            "Island",
            "Forest",
        ];
        let library = ["Basalt Monolith", "Power Artifact", "Walking Ballista"];
        for tier in CommanderBracketTier::iter() {
            let features = features_at(tier);
            let (multiplayer, hand) = opening_hand(4, true, &hand_cards, &library);
            let combo = access(&multiplayer, &hand, &MANA_COMBO, mana_combo_wins());
            assert!(combo.has_no_access());
            let (two_player, two_hand) = opening_hand(2, false, &hand_cards, &library);
            let two_combo = access(&two_player, &two_hand, &MANA_COMBO, mana_combo_wins());
            let free = score_of(
                &decide(&multiplayer, &hand, &features, 0, &combo),
                PolicyId::ComboAccessMulligan,
            );
            let first = score_of(
                &decide(&two_player, &two_hand, &features, 0, &two_combo),
                PolicyId::ComboAccessMulligan,
            );
            let later = score_of(
                &decide(&two_player, &two_hand, &features, 1, &two_combo),
                PolicyId::ComboAccessMulligan,
            );
            let expected = if expects_the_combo(tier) {
                (-NO_ACCESS_FREE, -NO_ACCESS_FIRST_HAND, 0.0)
            } else {
                (0.0, 0.0, 0.0)
            };
            assert_eq!((free.0, first.0, later.0), expected, "{tier:?}");
        }
    }

    /// cEDH, with the registry's hand-written Thassa's Oracle + Demonic Consultation line in
    /// hand and the same combo catalogued and rehearsed: the combo is counted once, by the
    /// catalog. Without the catalog the registry's bonus stands.
    #[test]
    fn a_catalogued_combo_in_hand_is_counted_once_at_cedh() {
        let (state, hand) = opening_hand(
            2,
            false,
            &[
                "Thassa's Oracle",
                "Demonic Consultation",
                "Counterspell",
                "Brainstorm",
                "Island",
                "Island",
                "Swamp",
            ],
            &["Island", "Swamp"],
        );
        let features = features_at(CommanderBracketTier::Cedh);
        let wins = Rehearsal::Wins {
            with: Vec::new(),
            cast: vec![
                "Thassa's Oracle".to_string(),
                "Demonic Consultation".to_string(),
            ],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        };
        let combo = access(
            &state,
            &hand,
            &["Thassa's Oracle", "Demonic Consultation"],
            wins,
        );
        let combo_deltas = |decision: &MulliganDecision| {
            score_of(decision, PolicyId::BracketKeepablesMulligan).0
                + score_of(decision, PolicyId::ComboAccessMulligan).0
        };

        let catalogued = decide(&state, &hand, &features, 0, &combo);
        assert!(catalogued.keep);
        assert_eq!(
            score_of(&catalogued, PolicyId::BracketKeepablesMulligan),
            (0.0, "bracket_keepables_combo_in_hand_by_catalog")
        );
        assert_eq!(combo_deltas(&catalogued), COMPLETE);

        let registry_only = decide(&state, &hand, &features, 0, &HandAccess::NONE);
        assert_eq!(
            score_of(&registry_only, PolicyId::BracketKeepablesMulligan),
            (5.0, "bracket_keepables_combo_in_hand")
        );
        assert_eq!(combo_deltas(&registry_only), 5.0);
    }

    #[test]
    fn a_registry_combo_no_live_combo_covers_still_counts_beside_a_catalogued_one() {
        // A complete Thassa's Oracle + Demonic Consultation in hand while the
        // seat's live catalogued combo is a different one, with none of its
        // cards in hand: the registry still credits the win in hand, so the
        // catalog's no-access markdown does not mulligan it.
        let (state, hand) = opening_hand(
            4,
            true,
            &[
                "Thassa's Oracle",
                "Demonic Consultation",
                "Counterspell",
                "Brainstorm",
                "Island",
                "Island",
                "Swamp",
            ],
            &[
                "Basalt Monolith",
                "Power Artifact",
                "Walking Ballista",
                "Island",
            ],
        );
        let combo = access(&state, &hand, &MANA_COMBO, mana_combo_wins());
        assert!(combo.has_no_access());

        let decision = decide(
            &state,
            &hand,
            &features_at(CommanderBracketTier::Cedh),
            0,
            &combo,
        );
        assert_eq!(
            score_of(&decision, PolicyId::BracketKeepablesMulligan),
            (5.0, "bracket_keepables_combo_in_hand")
        );
        assert_eq!(
            score_of(&decision, PolicyId::ComboAccessMulligan),
            (-NO_ACCESS_FREE, "combo_access_none_in_hand")
        );
        assert!(decision.keep, "{decision:?}");
    }

    #[test]
    fn a_registry_combo_a_live_combo_covers_is_scored_by_the_catalog_alone() {
        // The live catalogued combo holds Thassa's Oracle and Demonic
        // Consultation and one card more, still in the library: the hand is
        // one card short of it, and the registry's line of the two cards is
        // the catalog's to score, not a second +5.
        let (state, hand) = opening_hand(
            2,
            false,
            &[
                "Thassa's Oracle",
                "Demonic Consultation",
                "Counterspell",
                "Brainstorm",
                "Island",
                "Island",
                "Swamp",
            ],
            &["Walking Ballista", "Island", "Swamp"],
        );
        let wins = Rehearsal::Wins {
            with: vec!["Walking Ballista".to_string()],
            cast: vec![
                "Thassa's Oracle".to_string(),
                "Demonic Consultation".to_string(),
            ],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        };
        let combo = access(
            &state,
            &hand,
            &[
                "Thassa's Oracle",
                "Demonic Consultation",
                "Walking Ballista",
            ],
            wins,
        );
        assert_eq!(combo.best().map(|best| best.short), Some(1));

        let decision = decide(
            &state,
            &hand,
            &features_at(CommanderBracketTier::Cedh),
            0,
            &combo,
        );
        assert_ne!(
            score_of(&decision, PolicyId::BracketKeepablesMulligan).1,
            "bracket_keepables_combo_in_hand"
        );
        assert_eq!(
            score_of(&decision, PolicyId::ComboAccessMulligan),
            (ONE_AWAY, "combo_access_one_away")
        );
    }
}
