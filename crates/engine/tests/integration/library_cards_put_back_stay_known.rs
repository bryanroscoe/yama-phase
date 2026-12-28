//! CR 401.2: nobody may look at a library, but a player who looked at a card and
//! put it back, or put it there from its own hand, knows where it is until the
//! library is shuffled or the card is lost among others.
//!
//! The engine kept that knowledge for some instructions ("arrange the top N")
//! and dropped it for most: a scry, a surveil, Ponder, Brainstorm and a tutor
//! that puts its card on top all left the player who chose not knowing.

use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::actions::GameAction;
use engine::types::game_state::WaitingFor;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use crate::support::shared_card_db;

const LIBRARY: [&str; 8] = [
    "Lightning Bolt",
    "Shock",
    "Island",
    "Mountain",
    "Forest",
    "Counterspell",
    "Grizzly Bears",
    "Hill Giant",
];

/// P0 casts `spell` with `LIBRARY` under it and `hand` beside it, and answers its
/// prompts with `answer`.
fn after_casting(
    spell: &str,
    hand: &[&str],
    mut answer: impl FnMut(&WaitingFor) -> GameAction,
) -> Option<GameRunner> {
    let db = shared_card_db()?;
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    for name in LIBRARY {
        scenario.add_real_card(P0, name, Zone::Library, db);
    }
    for name in hand {
        scenario.add_real_card(P0, name, Zone::Hand, db);
    }
    let spell = scenario.add_real_card(P0, spell, Zone::Hand, db);
    scenario.with_mana_pool(
        P0,
        [ManaType::Blue, ManaType::Black]
            .map(|color| ManaUnit::new(color, ObjectId(0), false, vec![]))
            .to_vec(),
    );
    let mut runner = scenario.build();
    runner.cast(spell).commit();
    for _ in 0..12 {
        let action = match &runner.state().waiting_for {
            WaitingFor::Priority { .. } if runner.state().stack.is_empty() => return Some(runner),
            WaitingFor::Priority { .. } => GameAction::PassPriority,
            prompt => answer(prompt),
        };
        runner.act(action).expect("the answer is legal");
    }
    panic!("the spell never finished: {:?}", runner.state().waiting_for);
}

/// The library places whose card `viewer` knows, with that card's name.
fn known(runner: &GameRunner, viewer: PlayerId) -> Vec<(usize, String)> {
    let state = runner.state();
    state
        .library_of(P0)
        .iter()
        .enumerate()
        .filter(|(_, id)| state.viewer_knows_card_identity(viewer, **id))
        .map(|(place, id)| (place, state.objects[id].name.clone()))
        .collect()
}

fn named(cards: &[(usize, &str)]) -> Vec<(usize, String)> {
    cards
        .iter()
        .map(|&(place, name)| (place, name.to_owned()))
        .collect()
}

fn unexpected(prompt: &WaitingFor) -> ! {
    panic!("unexpected prompt {}", prompt.variant_name())
}

/// CR 701.20e: Ponder's cards go back in an order its caster chose.
#[test]
fn ponder_leaves_its_caster_knowing_the_top() {
    let Some(runner) = after_casting("Ponder", &[], |prompt| match prompt {
        WaitingFor::DigChoice { cards, .. } => GameAction::SelectCards {
            cards: cards.iter().rev().copied().collect(),
        },
        WaitingFor::OptionalEffectChoice { .. } => {
            GameAction::DecideOptionalEffect { accept: false }
        }
        other => unexpected(other),
    }) else {
        return;
    };
    // Island, Shock, Lightning Bolt from the top, and the Island is drawn.
    assert_eq!(
        known(&runner, P0),
        named(&[(0, "Shock"), (1, "Lightning Bolt")])
    );
    assert_eq!(known(&runner, P1), named(&[]));
}

/// CR 701.24a: "You may shuffle" makes the same cards unknown again.
#[test]
fn a_shuffle_after_ponder_leaves_nothing_known() {
    let Some(runner) = after_casting("Ponder", &[], |prompt| match prompt {
        WaitingFor::DigChoice { cards, .. } => GameAction::SelectCards {
            cards: cards.clone(),
        },
        WaitingFor::OptionalEffectChoice { .. } => {
            GameAction::DecideOptionalEffect { accept: true }
        }
        other => unexpected(other),
    }) else {
        return;
    };
    assert_eq!(known(&runner, P0), named(&[]));
}

/// CR 701.22a: a scried card is known on the bottom as well as on top. Opt draws
/// the card left on top.
#[test]
fn a_scried_card_is_known_where_it_was_put() {
    let Some(runner) = after_casting("Opt", &[], |prompt| match prompt {
        WaitingFor::ScryChoice { .. } => GameAction::SelectCards { cards: vec![] },
        other => unexpected(other),
    }) else {
        return;
    };
    assert_eq!(known(&runner, P0), named(&[(6, "Lightning Bolt")]));
    assert_eq!(known(&runner, P1), named(&[]));
}

/// CR 701.25a: a surveilled card left on top is known there until it is drawn.
#[test]
fn a_surveilled_card_kept_on_top_is_known() {
    let Some(db) = shared_card_db() else { return };
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    for name in LIBRARY {
        scenario.add_real_card(P0, name, Zone::Library, db);
    }
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Survey", false, "Surveil 2.")
        .id();
    let mut runner = scenario.build();
    runner.cast(spell).commit();
    runner.pass_both_players();
    let WaitingFor::SurveilChoice { cards, .. } = runner.state().waiting_for.clone() else {
        unexpected(&runner.state().waiting_for);
    };
    runner
        .act(GameAction::SelectCards {
            cards: vec![cards[1]],
        })
        .expect("keep the second card");
    assert_eq!(known(&runner, P0), named(&[(0, "Shock")]));
    assert_eq!(known(&runner, P1), named(&[]));
}

/// CR 401.4: Brainstorm puts two cards from the hand on top in an order only their
/// owner knows.
#[test]
fn brainstorm_leaves_its_caster_knowing_both_cards() {
    let Some(runner) = after_casting("Brainstorm", &["Divination", "Fog"], |prompt| {
        match prompt {
            // The hand holds Divination and Fog first, then the three drawn.
            WaitingFor::EffectZoneChoice { cards, .. } => GameAction::SelectCards {
                cards: cards[..2].to_vec(),
            },
            other => unexpected(other),
        }
    }) else {
        return;
    };
    let mut top = known(&runner, P0);
    assert_eq!(
        top.iter().map(|(place, _)| *place).collect::<Vec<_>>(),
        [0, 1]
    );
    top.sort_unstable_by(|(_, one), (_, other)| one.cmp(other));
    assert_eq!(
        [top[0].1.as_str(), top[1].1.as_str()],
        ["Divination", "Fog"]
    );
    assert_eq!(known(&runner, P1), named(&[]));
}

/// CR 701.23a + CR 701.24g: Vampiric Tutor's card is known on top although the
/// library was shuffled first.
#[test]
fn a_tutored_card_put_on_top_is_known() {
    let Some(runner) = after_casting("Vampiric Tutor", &[], |prompt| match prompt {
        WaitingFor::SearchChoice { cards, .. } => GameAction::SelectCards {
            cards: vec![cards[5]],
        },
        other => unexpected(other),
    }) else {
        return;
    };
    let top = known(&runner, P0);
    assert_eq!(top.len(), 1, "only the card found: {top:?}");
    assert_eq!(top[0].0, 0);
    assert_eq!(known(&runner, P1), named(&[]));
}
