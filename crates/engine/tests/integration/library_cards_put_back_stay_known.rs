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

/// P0 casts `spells` one after the other, answering every look at the library with
/// the cards in the order shown and never shuffling. A name with a text beside it
/// is a card the fixture doesn't hold.
fn after_looks(spells: &[(&str, Option<&str>)]) -> Option<GameRunner> {
    let db = shared_card_db()?;
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    for name in LIBRARY {
        scenario.add_real_card(P0, name, Zone::Library, db);
    }
    let spells: Vec<ObjectId> = spells
        .iter()
        .map(|(name, text)| match text {
            Some(text) => scenario
                .add_spell_to_hand_from_oracle(P0, name, false, text)
                .id(),
            None => scenario.add_real_card(P0, name, Zone::Hand, db),
        })
        .collect();
    scenario.with_mana_pool(
        P0,
        vec![ManaUnit::new(ManaType::Blue, ObjectId(0), false, vec![]); spells.len()],
    );
    let mut runner = scenario.build();
    for spell in spells {
        runner.cast(spell).commit();
        for _ in 0..12 {
            let action = match &runner.state().waiting_for {
                WaitingFor::Priority { .. } if runner.state().stack.is_empty() => break,
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                WaitingFor::DigChoice { cards, .. } | WaitingFor::ScryChoice { cards, .. } => {
                    GameAction::SelectCards {
                        cards: cards.clone(),
                    }
                }
                WaitingFor::OptionalEffectChoice { .. } => {
                    GameAction::DecideOptionalEffect { accept: false }
                }
                other => unexpected(other),
            };
            runner.act(action).expect("the answer is legal");
        }
    }
    Some(runner)
}

const INDEX: (&str, Option<&str>) = (
    "Index",
    Some("Look at the top five cards of your library, then put them back in any order."),
);

/// CR 701.20e: Index leaves five cards known. Looking at the top of them again
/// says nothing new about the ones below, which the seat still knows.
#[test]
fn a_second_look_keeps_what_was_known_below_it() {
    // Ponder looks at the top three and draws one of them.
    let Some(runner) = after_looks(&[INDEX, ("Ponder", None)]) else {
        return;
    };
    assert_eq!(
        known(&runner, P0),
        named(&[(0, "Shock"), (1, "Island"), (2, "Mountain"), (3, "Forest")])
    );
    assert_eq!(known(&runner, P1), named(&[]));

    // Opt scries one, kept on top here, and draws it.
    let Some(runner) = after_looks(&[INDEX, ("Opt", None)]) else {
        return;
    };
    assert_eq!(
        known(&runner, P0),
        named(&[(0, "Shock"), (1, "Island"), (2, "Mountain"), (3, "Forest")])
    );
}

/// CR 400.2: everybody saw the creature Griptide ("Put target creature on top of
/// its owner's library.") put there.
#[test]
fn a_permanent_put_on_top_is_known_to_everyone() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let bear = scenario.add_creature(P1, "Bear", 2, 2).id();
    scenario.with_library_top(P1, &["Wastes"; 3]);
    let griptide = scenario
        .add_spell_to_hand_from_oracle(
            P0,
            "Griptide",
            true,
            "Put target creature on top of its owner's library.",
        )
        .id();
    let mut runner = scenario.build();
    runner.cast(griptide).target_object(bear).resolve();
    let state = runner.state();
    let library: Vec<ObjectId> = state.library_of(P1).iter().copied().collect();
    assert_eq!(library[0], bear);
    for viewer in [P0, P1] {
        for (place, card) in library.iter().enumerate() {
            assert_eq!(
                state.viewer_knows_card_identity(viewer, *card),
                place == 0,
                "{viewer:?}, place {place}"
            );
        }
    }
}

/// CR 400.2: everybody saw the spell Memory Lapse put on top of its owner's
/// library.
#[test]
fn a_spell_countered_onto_a_library_is_known_to_everyone() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let bear = scenario
        .add_creature_to_hand_from_oracle(P0, "Bear", 2, 2, "")
        .id();
    scenario.with_library_top(P0, &["Wastes"; 3]);
    let lapse = scenario
        .add_spell_to_hand_from_oracle(
            P0,
            "Memory Lapse",
            true,
            "Counter target spell. If that spell is countered this way, put it on top of its \
             owner's library instead of into that player's graveyard.",
        )
        .id();
    let mut runner = scenario.build();
    runner.cast(bear).commit();
    runner.cast(lapse).target_object(bear).resolve();
    let state = runner.state();
    assert_eq!(state.library_of(P0)[0], bear);
    for viewer in [P0, P1] {
        assert!(state.viewer_knows_card_identity(viewer, bear), "{viewer:?}");
    }
}

/// P0 casts `spells` (name, text) in turn on `bear`, its own creature, over a
/// library of three cards, and answers the prompts with `answer`.
fn after_putting_away(
    commander: bool,
    spells: &[(&str, &str)],
    mut answer: impl FnMut(&WaitingFor) -> GameAction,
) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let bear = {
        let mut card = scenario.add_creature(P0, "Bear", 2, 2);
        if commander {
            card.as_legendary().commander();
        }
        card.id()
    };
    scenario.with_library_top(P0, &["Wastes"; 3]);
    let spells: Vec<ObjectId> = spells
        .iter()
        .map(|(name, text)| {
            scenario
                .add_spell_to_hand_from_oracle(P0, name, true, text)
                .id()
        })
        .collect();
    let mut runner = scenario.build();
    runner.state_mut().format_config.command_zone = commander;
    for (index, spell) in spells.into_iter().enumerate() {
        let cast = runner.cast(spell);
        if index == 0 {
            cast.target_object(bear).commit();
        } else {
            cast.commit();
        }
        for _ in 0..12 {
            let action = match &runner.state().waiting_for {
                WaitingFor::Priority { .. } if runner.state().stack.is_empty() => break,
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                prompt => answer(prompt),
            };
            runner.act(action).expect("the answer is legal");
        }
    }
    (runner, bear)
}

const GRIPTIDE: (&str, &str) = (
    "Griptide",
    "Put target creature on top of its owner's library.",
);

/// CR 400.2: the owner's choice of top or bottom is made in the open, and so is
/// the card.
#[test]
fn a_permanent_put_on_top_or_bottom_is_known_to_everyone() {
    for top in [true, false] {
        let (runner, bear) = after_putting_away(
            false,
            &[(
                "Run Out of Town",
                "The owner of target nonland permanent puts it on their choice of the top or \
                 bottom of their library.",
            )],
            |prompt| match prompt {
                WaitingFor::TopOrBottomChoice { .. } => GameAction::ChooseTopOrBottom { top },
                other => unexpected(other),
            },
        );
        let place = if top { 0 } else { 3 };
        assert_eq!(runner.state().library_of(P0)[place], bear);
        for viewer in [P0, P1] {
            assert_eq!(known(&runner, viewer), named(&[(place, "Bear")]));
        }
    }
}

/// CR 903.9b: the move waits for the owner to say whether its commander goes to
/// the command zone instead. Only a card that did go into the library is known
/// there.
#[test]
fn a_commander_left_in_the_library_is_known_to_everyone() {
    for (index, expected) in [(0, named(&[])), (1, named(&[(0, "Bear")]))] {
        let mut asked = false;
        let (runner, _) = after_putting_away(true, &[GRIPTIDE], |prompt| match prompt {
            WaitingFor::ReplacementChoice { .. } => {
                asked = true;
                GameAction::ChooseReplacement { index }
            }
            other => unexpected(other),
        });
        assert!(asked, "reach: the move stopped for the owner's choice");
        for viewer in [P0, P1] {
            assert_eq!(known(&runner, viewer), expected, "{viewer:?}");
        }
    }
}

/// CR 708.9: a face-down permanent is revealed to all players as it leaves the
/// battlefield, so everybody knows which card went on top.
#[test]
fn a_face_down_permanent_put_on_top_is_known_to_everyone() {
    let Some(db) = shared_card_db() else { return };
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    for name in LIBRARY {
        scenario.add_real_card(P0, name, Zone::Library, db);
    }
    let manifest = scenario
        .add_spell_to_hand_from_oracle(
            P0,
            "Manifest",
            false,
            "Manifest the top card of your library.",
        )
        .id();
    let griptide = scenario
        .add_spell_to_hand_from_oracle(P0, GRIPTIDE.0, true, GRIPTIDE.1)
        .id();
    let mut runner = scenario.build();
    let top = runner.state().library_of(P0)[0];
    let name = runner.state().objects[&top].name.clone();
    runner.cast(manifest).resolve();
    assert!(
        runner.state().objects[&top].face_down,
        "reach: the card is a face-down creature"
    );
    runner.cast(griptide).target_object(top).resolve();
    for viewer in [P0, P1] {
        assert_eq!(known(&runner, viewer), named(&[(0, name.as_str())]));
    }
}

/// CR 701.22a + CR 701.25a: how many of the cards looked at stay on top is public
/// and which ones is not. With one card looked at, or one kept and the rest in
/// the graveyard, there is nothing to tell apart.
#[test]
fn a_look_at_several_cards_hides_the_known_one_among_them() {
    // With the Bear on top, P0 keeps it there each time.
    for (text, kept, still_known) in [
        ("Scry 1.", 1, true),
        ("Scry 2.", 2, false),
        ("Surveil 1.", 1, true),
        ("Surveil 2.", 1, true),
        ("Surveil 2.", 2, false),
    ] {
        let mut asked = false;
        let (runner, bear) =
            after_putting_away(false, &[GRIPTIDE, ("Look", text)], |prompt| match prompt {
                WaitingFor::ScryChoice { cards, .. } | WaitingFor::SurveilChoice { cards, .. } => {
                    asked = true;
                    GameAction::SelectCards {
                        cards: cards[..kept].to_vec(),
                    }
                }
                other => unexpected(other),
            });
        assert!(asked, "reach: {text}");
        let state = runner.state();
        assert_eq!(state.library_of(P0)[0], bear, "{text}");
        assert!(state.viewer_knows_card_identity(P0, bear), "{text}");
        assert_eq!(
            state.viewer_knows_card_identity(P1, bear),
            still_known,
            "{text} keeping {kept}"
        );
    }
}
