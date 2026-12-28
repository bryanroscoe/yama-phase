# Combos and deck plans in phase-ai

Status: started 2026-11-12. Built so far: the bench (step 1), the engine change and the
certified line search (steps 3 and 4, first version), and a host-supplied catalog with its
join against a deck (the first part of step 5). See "What is built" below.

## Goal

The built-in AI should know what its deck is for. Before the first turn it works out how
the deck wins, which cards are the win conditions and which cards find or protect them.
During the game it works toward that, and when the pieces are there it plays the line and
wins. Infinite combos are the largest part of this, so they come first.

This is for the heuristic AI in `crates/phase-ai`, not the LLM seat in `crates/phase-llm`.

## What exists today

Engine (upstream work, in `crates/engine/src/analysis` and `crates/engine/src/game`):

- A loop detector. After a player plays one full repetition of a loop by hand, the engine
  recognises it, replays it on copies to confirm it, and offers a shortcut
  (`WaitingFor::LoopShortcut`, CR 732.2a). The player answers with a count, "until
  lethal", or a decline.
- It is off by default (`LoopDetectionMode::Off`). `On` resolves only mandatory lethal
  loops. `Interactive` makes the offers.
- A corpus of 62 named combos with hand-written drivers (`analysis/corpus.rs`,
  `cargo combo-verify`). 24 are driven, the rest are gated on a card or deferred by class.

AI (`crates/phase-ai`):

- `policies/loop_shortcut.rs` answers an offer once the engine makes one. It takes a
  winning shortcut and refuses a losing one.
- `combo/` holds four hand-written, name-matched lines. `ComboLinePolicy` uses them only
  for a deck declared cEDH, and only when every piece is already present and affordable.
- `reach/` finds lethal burn: it proposes a set of sources, plays them on a copy of the
  game, and commits only a line the engine confirmed. This is the model for step 4.
- `DeckFeatures` detects 24 structural axes of a deck, and `PlanSnapshot` is a mana-curve
  schedule built once per game. Nothing records how the deck wins or carries a goal from
  one decision to the next.
- Two caps stop runaway play: four activations of one ability per turn and three casts of
  one card per turn (`search.rs`). They also stop a seat from playing the first repetition
  of a real loop.

## The bench

`crates/phase-ai/tests/combo_execution.rs` puts an assembled combo of real cards in front of
the AI with loop detection on and records whether it wins. It is the measure for every step
below: a step is done when the cases it targets turn from lost to won without others
regressing.

```sh
cargo +stable test --profile tool -p phase-ai --test combo_execution -- --ignored --nocapture
```

Baseline, 2026-11-12, fork main `273ad56c8`: see "Baseline" at the end of this file.

## What is built

- **Catalog** (`combo/catalog.rs`). `ComboCatalog` is a list of entries, each an id and
  the names of the cards that combine. `AiSession::with_combo_catalog` keeps, per seat,
  the entries whose cards are all in that seat's deck. `AiSession::with_combos` gives a
  seat its entries directly.
- **Certified lines** (`combo/certify.rs`). When every card of one of a seat's entries is
  somewhere the seat can use it, and it is the seat's main phase with an empty stack, the
  seat searches copies of the game for a line that wins. It tries the named cards' casts
  and activations, mana abilities included. Once the line holds an unbounded resource it
  tries the seat's other cards too, so the payoff need not be in the entry (a test finds
  Walking Ballista and Fireball in hand behind an entry naming only Basalt Monolith and
  Power Artifact). Only a line the reducer plays to a won game is kept. The seat then plays it one step per decision and drops it if the game
  stops matching what the line expected.
- **Engine** (`ai_support/context.rs`). The AI's decision contract admits two things the
  candidate sample leaves out: a permanent's mana ability at priority (CR 605.3a), checked
  against the engine's mana-source enumerator, and any repetition count from one to a
  counted loop offer's capacity (CR 732.2a), under the checks the declare handler makes of
  a count and with the engine's own suggested declaration. Neither is added to the
  candidates the AI scores, so ordinary play is unchanged.

A seat with no catalog, or a game without interactive loop detection, plays exactly as
before. So does a seat at the lowest difficulty (no play lookahead), a preset that samples
hidden zones, and a seat whose turn another player controls.

Everything a seat decides, combo lines included, is decided from a copy of the game that holds
what that seat may see and nothing else (`ai_support::imagined_position`, taken at every entry
point of `phase-ai`'s `search`): the opponents' unseen cards are blank, its own library holds
the cards it knows are left in it in an imagined order, and the random stream is another one
(CR 400.2, CR 401.2, CR 402.3). Until December 2026 the search ran on the game itself. Win
rates, line counts and gate numbers in this file and in earlier lab write-ups that were
measured before then were made by that AI and do not compare with later ones.

A search is bounded by a work budget and, outside measurement mode, by the clock (two
seconds, or the decision's own time budget if that is shorter). A seat starts at most three
searches a turn, and one that ran out of budget waits three of the seat's turns.

### With the combo catalogued

The bench again, with each case's cards given to the seat as a catalog entry
(`assembled_combos_played_by_the_ai_with_a_catalog`), four rows per case:

| Case | No catalog | Catalogued | Search |
|---|---|---|---|
| Heliod + Walking Ballista | 0 of 4 | 4 of 4 | about 40 ms |
| Basalt Monolith + Power Artifact, Ballista | 0 of 4 | 4 of 4 | about 340 ms |
| Devoted Druid + Vizier of Remedies, Ballista | 0 of 4 | 4 of 4 | about 340 ms |
| Food Chain + Eternal Scourge, Ballista | 0 of 4 | 4 of 4 | about 360 ms |
| Kiki-Jiki + Felidar Guardian | 0 of 4 | 4 of 4 (since 2026-12-08; see "Token loops") | 4,001 work, then 75 for the attack trials |
| Kiki-Jiki + Zealous Conscripts (added 2026-12-08) | 0 of 4 | 4 of 4 | 2,344 work, then 36 |
| Kiki-Jiki + Restoration Angel in hand (added 2026-12-08) | 0 of 4 | 0 of 4 | the take leaves a trigger on the stack; the trial declines |
| Kiki-Jiki + Deceiver Exarch (added 2026-12-08) | 0 of 4 | 4 of 4 | 2,025 work, then 53 |
| Splinter Twin in hand + Pestermite (added 2026-12-08) | 0 of 4 | 4 of 4 | 840 work, then 37 |
| Mikaeus + Triskelion | 0 of 4 | 0 of 4 | no lethal offer: an engine gap (see "Long laps" below) |
| Phyrexian Altar + Gravecrawler + Blood Artist | 0 of 4 | 4 of 4 (since 2026-12-07; see "Long laps") | 4,361 work in two passes |
| Thassa's Oracle + Demonic Consultation | 0 of 4 | 4 of 4 (since 2026-12-06; see below) | a few ms |
| Thassa's Oracle + Tainted Pact (added 2026-12-06) | 0 of 4 | 4 of 4 (since 2026-12-14; see "Singleton Tainted Pact") | 222 work over 30 cards |
| Underworld Breach + Lion's Eye Diamond or Lotus Petal + Brain Freeze, Thassa's Oracle in the library (added 2026-12-14) | 0 of 4 | 4 of 4 with the rehearsal kept (see "Escape + Storm") | 121 and 145 work |

Times are one search on an M-series Mac, `tool` profile. A four-player game with Heliod and
Ballista is also won: the line finishes one opponent and carries on to the next (222 ms).

Eight tests in the same file are gates, not measurements: the damage loop at three
difficulties, the three mana loops, an unnamed payoff, the four-player game, two controls
(no catalog; loop detection off), and the two decision-contract rules on their own.

### The deck plan: rehearse, then look for the pieces

Added 2026-11-15 (`combo/plan.rs`). Until now a seat played a combo only once it held
every card. It did nothing to get there, and nothing told it which of its combos it could
play at all.

- **Learning.** Before the first turn, at its first keep decision or opening-hand bottoming,
  a seat rehearses every combo it has not tried (see "Rehearsing before the first turn"
  below). A combo the clock cut short there is rehearsed in the game: once a turn, at its
  first decision in its own main phase, the seat rehearses one combo it has not tried. On a
  copy of the game it puts the combo's cards out as though earlier turns had played them,
  with up to fourteen of its own lands, and runs the same search it runs in a real game.
  Permanents go onto the battlefield; instants, sorceries, Auras and anything cast for X go
  into hand. If that makes nothing, the combo is tried once more with every card in hand,
  for a combo that wins as a card is cast or enters. The copy is built by a new engine
  function,
  `ai_support::practice_position`, through the zone-change pipeline. Up to four combos a
  game are rehearsed, in the order the host listed them.
- **Payoffs.** A combo that makes an unbounded resource and wins nothing is rehearsed once
  more with the deck's X spells in hand (up to six). If that wins, the spell that did it is
  kept as part of the goal (`with`).
- **Payoffs on the battlefield (2026-12-08, goal 4 Parts A–B).** Then, after every search
  above, the deck's permanents that may spend what the loop made are set out ahead of it,
  one at a time: repeatable mana sinks, drains on deaths, damage on entries
  (`combo/payoff.rs`, read off the engine's ability graph). This also happens for a loop the
  engine offers only as a plain repeat, by the events its cards make, and after those by the
  spells the loop casts again each lap (`certify::LineSearch::recast`): a creature recast from
  the graveyard or hand enters each time, so Impact Tremors is tried behind it. A game's rehearsal
  tries two, a host's six; the first that wins is kept as the combo's `setup`, looked for
  and kept like its cards but never held. Only what the seat knows is staged.
- **Typed outcomes.** A rehearsal keeps what the loop made, as the engine's loop
  certificates name it (`AxisKey`): `Wins { makes }`, and `Makes { makes }` for a loop no
  payoff it tried turned into a win (it was `NoWin`).
- **Looking.** For each combo a rehearsal won with, the cards the seat does not have yet
  are what it looks for, as long as they are all still in its library. A search of the
  library takes the last card a combo is missing over any other card; one of two missing
  counts half, about level with the best card otherwise. A spell whose search could find
  one is worth more to cast.
- **Hosts.** `combo::rehearse` is public, and `AiSession::with_rehearsals` takes results a
  host kept, so a deck need not be rehearsed in every game. `AiSession::rehearsals` reads
  them back. `combo::combo_work_due` tells a host that shows the AI a copy of the game
  with loop detection off when to hand over the game itself.

A combo not rehearsed, or rehearsed and not won, is still played if the seat happens to
hold all of it. It is only not looked for. So the seat no longer spends a tutor on a combo
it cannot play.

Gates: `a_rehearsal_shows_which_combos_a_seat_can_win_with` (the damage loop wins as it
stands, the Basalt Monolith loop wins once Walking Ballista is tried and names it, the
Oracle combo wins by naming a card the seat owns none of, and the game is untouched),
`a_seat_rehearses_a_combo_at_its_first_main_phase_decision`, and in `policies/tutor.rs`
`a_search_takes_the_card_a_rehearsed_combo_is_missing`.

### Holding the payoff, and whole games (2026-11-16)

A first whole-game measurement showed the seat fetching its pieces twice as often and
winning no more. Traced games showed why: it fetched Walking Ballista, cast it for X=1 as a
small creature and lost it, then assembled the mana loop with nothing to spend it on. Three
changes followed:

- **Hold the payoff** (`policies/combo_hold.rs`, `combo::plan::cards_to_hold`). While a seat
  is putting together a combo it rehearsed and won with, or holds every card of it, it does
  not cast the cards the rehearsal's winning line cast (`Rehearsal::Wins::cast`: an Aura, a
  spell, a creature whose arrival is the combo) nor the payoff (`with`): the line casts them.
  A rejection, not a score: at an ordinary root decision the search weighs a policy score at
  a tenth of the position it leads to, so a strong-band penalty did not stop the cast (gate:
  `a_seat_holds_its_payoff_until_the_combo_is_in_place`).
- **A card in the graveyard or exile is gone.** It no longer counts as held when the seat
  decides what it is missing, and a combo with such a card is not pursued.
- **Rehearse with a clean hand.** `practice_position` now leaves the seat holding the staged
  cards and nothing else it can put back (a commander stays), so a rehearsal no longer
  answers differently with the hand the seat happens to hold. A library copy of a piece is
  staged before one in the graveyard.

`deck_knowledge_in_whole_games` (ignored; a measurement) plays whole two-player games at
20 life, Medium AI on both seats, loop detection on: a blue-black list with Basalt Monolith,
Power Artifact and Walking Ballista (one each), six open tutors and two Fabricate, against
a red-green creature deck. The same 40 seeds for each kind of knowledge:

| The seat was told | Wins | Combo assembled | Loop declared | Pieces tutored | AI s/game |
|---|---|---|---|---|---|
| Nothing | 1 | 3 | 2 | 18 | 1.0 |
| The combo, rehearsal showed no win | 2 | 3 | 3 | 18 | 1.8 |
| The combo, rehearsed in the game | 11 | 16 | 11 | 53 | 3.5 |

Seed for seed against the second row, nine games turned into wins and none the other way.
The list is weak against that opponent either way: most games are still lost. The rehearsal
costs time in every game until a host keeps its results (Yama does, per list).

Not done yet: mulligans (done 2026-12-10, below), holding a piece back from a block, and protecting the turn the
combo goes off. Progress in the position score is counted since 2026-12-09 (below), which
also keeps a piece through a discard the evaluator picks. A rehearsal costs up
to three searches. A rehearsal is one position: a card an opponent has in play when it runs
can decide the answer for the whole game. One the clock cuts short is not kept.

What the four misses need:

- **Kiki-Jiki + Felidar Guardian**: the search has to hand back to ordinary play after it
  takes the tokens, so the seat attacks with them. Found since 2026-12-08 by finishing the line
  in combat instead (see "Token loops" below).
- **Mikaeus + Triskelion, Altar + Gravecrawler + Blood Artist**: the lap is long and has
  many answers (which creature, which color, which target), and the search runs out of
  budget. The Altar loop is found since 2026-12-07; Mikaeus waits on the engine (see "Long
  laps" below).
- **Thassa's Oracle + Demonic Consultation**: the AI had no answer to the card-name prompt.
  Fixed 2026-12-06 (see "Card-name prompts" below).

### Card-name prompts (2026-12-06)

An open "choose a card name" prompt (CR 201.4) has every name in the Oracle card reference as
its domain. Three gaps kept the Oracle line from being found:

- The bench never seeded `GameState::all_card_names`, so the AI had no names at all. Every live
  host seeds it; the bench now does too.
- The engine's sample of names (24) filled up first-come with battlefield names, and nothing in
  it was a name the chooser's library cannot hold. Other players' permanents now have a share
  of twelve and the chooser's library one of eight (by sorted name, never library order); the
  rest fills what is left, and only objects whose identity the chooser can see are read
  (CR 406.3). `ai_support::absent_card_name` adds, beyond the cap, one name the chooser owns
  no card of (CR 400.3).
- The decision contract admitted only sampled names. It now admits any name the resolution
  seam accepts (`filter::is_oracle_card_name`, one validator for both), so a line or a rule
  can answer with a name the sample left out.

In ordinary play `policies/reveal_until_name_choice.rs` scores the sample, as before: it looks
for a hit when tutoring and a miss when an empty-library win is set up, and the absent name is
now always there for the second case. A certified line (`name_choice::line_answers`) tries the
absent name first, then the combo's cards still in the library, then the best library card,
and lets the reducer decide. The absent name is tried, and offered by the engine's sample, only
where the name feeds a reveal of the chooser's own library (`ai_support::name_reveals_own_library`).

Bench, catalogued: Oracle + Consultation 0 of 4 before, 4 of 4 after. Tainted Pact ("may put
that card into your hand", repeated until a card is taken) is a row of its own and still 0 of
4: since 2026-12-07 no line through it is certified at all (see "Long laps").

### Long laps (2026-12-07)

A lap several choices long, where only one order of the answers closes it, ran the search out of
budget. Everything here is move order in `combo/certify.rs`; legality and certification stay with
the reducer and the engine's loop detector.

- **What spent the work.** Each search pass logs its work by the kind of decision it answered
  (`Ledger`, with prunes, offers and replays) at debug level. The bench prints it with
  `RUST_LOG=phase_ai::combo=debug`.
- **Reorder, never cut.** At a prompt the search tries five answers. Which five, and in which
  rank, is still the first ranking's to decide (named pieces, an opponent's face, and so on).
  The orders below only break ties within a rank, so a lethal answer is never cut or put behind
  one they prefer. The one exception is a replay (below).
- **A sacrifice the lap can undo first.** At a prompt that selects cards, each selection is
  played on a copy, and one that takes a permanent off the battlefield to where the seat may
  cast it again comes first in its rank (`ai_support::castable_from_its_zone`, the casting
  authority's own admission, CR 601.2a). Phyrexian Altar sacrifices Gravecrawler, which a Zombie
  lets it recast, before Blood Artist, which nothing brings back; Craw Wurm, a named piece, stays
  ahead of cards Lurrus could recast. The plays ahead are billed to their own allowance (an eighth
  of the search's work), never to the work the search explores with, and a play starts only if
  its whole cost fits what the allowance has left; once it is spent the rest keep the ranking's
  order. The search keeps the copies it played and visits them even once its work is spent.
- **Put back what the stage began with.** At priority, a cast (or a graveyard ability) that
  returns a permanent the stage began with comes first in its rank: a lap ends where it began.
  Across ranks it would detour (Goblin Bombardment recasting Gravecrawler before sacrificing the
  Zombie that kills).
- **The color the pieces cost.** At a mana-color prompt, colors are tried by how many symbols of
  each the named pieces' costs hold (CR 106.4: mana a lap makes is spent in that lap). Black
  first for Gravecrawler; Food Chain with Eternal Scourge asks for none, so the order stands.
- **Play the next lap as the last.** The answers the line gave are kept by a key for the position
  that leaves out what a lap changes (life, activation counts, libraries), and tried first when
  the line stands there again.
- **Only what the seat can see.** The ranking and the lap key read an object's name only where
  the seat can see it (`ai_support::visible_identity_test`, CR 406.3): a card an opponent exiled
  face down is no piece and no color demand.
- **No Tainted Pact lines.** In a "repeat this process until" exile of the seat's own library
  (`ai_support::repeat_walks_own_library`), which card each repetition shows and how many it
  exiles before it stops rest on the library's hidden order (CR 401.2), and a card taken there
  can count toward a win without being named or moved (a hand-size count). No line through one
  is certified, except over a deck list that rules out a duplicate name (see "Singleton
  Tainted Pact").
- **One reading of a card's names.** `filter::object_names` gives the names an object has where
  it is: a split card outside the stack has both halves' names (CR 709.4a), a Room on the
  battlefield its unlocked doors' names (the Room authority, CR 709.5c), a double-faced card only
  its front face's outside the battlefield and stack (CR 712.8a). Tainted Pact's duplicate stop,
  its "unless it has the same name" rider and "a card with the chosen name" among objects read
  it: Demonic Consultation and Unmoored Ego naming Trouble find Toil // Trouble in a library. A
  source's chosen name (protection, last-known names) and a spell being cast keep their own
  readings (CR 709.3a: only the half being cast).

Bench, catalogued: Altar + Gravecrawler + Blood Artist 0 of 4 before, 4 of 4 after. Without the
selection order it runs out of budget again.

Still missing:

- **Mikaeus + Triskelion is an engine gap.** Driven by hand through the reducer
  (`mikaeus_triskelion_lap_offer.rs`), undying returns Triskelion with its four +1/+1 counters
  (CR 122.6 + CR 614.1c + CR 702.93a), but laps that end where they began are never offered as
  a loop: over eight laps the engine offers only to shoot the opponent once more (the ignored
  test records it). The corpus keeps the row `Deferred(ObjectReentry)`.
- **Tainted Pact** over a library that may hold two cards of a name (see "Singleton Tainted
  Pact").

### Token loops that win by attacking (2026-12-08)

A loop that makes hasty tokens (Kiki-Jiki or Splinter Twin with an untapper or a blinker) wins
in combat, which the search never reached: it never passed priority on an empty stack. Now the
search keeps each offer of an unbounded resource it takes in its precombat main phase of a
two-seat game, and if its own passes find no line, it tries an attack from those offers, in the
order it took them (`Search::attack_trials_after` in `combo/certify.rs`):

- **Last, and on its own budget.** The trials run only after the search's own passes found
  nothing, with their own work (a quarter of the search's) and only in the time left before the
  caller's deadline. Every trial apply checks both first, the first take at an offer included.
  So the search keeps every line it finds without them, in the same work and time.
- **Measure.** Takes of 4 and 8 repetitions on copies show what a repetition adds to the
  seat's attack power (`combat_ai::attack_power`: creatures that could attack now, CR 508.1a +
  CR 702.10b). The difference is used, not the total, so whatever the loop was in the middle of
  when it was offered (Kiki-Jiki tapped or not) does not skew it. A take that adds nothing
  (mana) ends the trial.
- **Size.** Enough repetitions to reach the opponent's life plus, for each untapped creature
  of theirs, the seat's strongest attacker (CR 509.1a: each blocker stops one attacker), at
  most 120 and within the offer's capacity. Deceiver Exarch is 1/4, so against 40 life the take
  is 35.
- **A closed window.** The take must leave the seat its open precombat main phase, and from
  there to the witness players only pass priority on an empty stack, which moves the game to
  the declaration of attackers (CR 117.4). If anything would resolve there (a trigger at the
  beginning of combat, a trigger the take's last lap left on the stack), if a prompt comes up,
  or if what is hidden changes, the trial declines. The measuring takes and the take itself
  must leave what is hidden as it was too. What is hidden is the engine's
  `ai_support::hidden_information_footprint`: libraries in order, hands, private looks,
  reveals and the random stream (CR 400.2, CR 401.2, CR 402.3). A parley (Phabine) or a random
  counter (Crystalline Giant) at the beginning of combat cannot decide the line.
- **Every block.** Before attacking, the engine's combat witness
  (`ai_support::adversarial_swarm_witness_within`, CR 508.1 + CR 509.1 + CR 510.1) replays that
  attack through every legal block and combat damage, and gives a typed verdict:
  `GuaranteedAttackerWin` (every replay ends the game with the attacker the winner, CR 104.2a),
  `Counterexample` (a block whose replay does not), or `Indeterminate`. Only a guaranteed win is
  played. Life loss alone is not enough, since Platinum Angel keeps a player at 0 life in the
  game (CR 101.2). The witness declines what it cannot replay exactly: trample, a creature that
  can block more than one, a trigger or damage replacement on the way. It debits every reducer
  apply it makes (`SwarmWitnessBudget`) and stops at the allowance or the deadline.
- **The claim.** A win through every legal block if the opponent passes priority. Like every
  certified line, it assumes the opponent passes (CR 117.3d): a Fog, a blocker cast with flash,
  or any other response is outside it.

Bench, catalogued, against main: Kiki-Jiki with Felidar Guardian, Zealous Conscripts or Deceiver
Exarch, and Splinter Twin on Pestermite, 0 of 4 each before and 4 of 4 each after. Kiki-Jiki
with Restoration Angel stays 0 of 4: every take of its loop leaves the last Angel trigger on
the stack, so the window declines it. Felidar Guardian wins from a different offer, whose take
leaves the stack empty. Every other row is unchanged (44 of 56). Since the trials run last, a
row first spends the search's own work: Felidar 4,001 (all of it, about 18 s a row in a debug
build) and then 75 for its trials; Conscripts 2,344 and 36; Exarch 2,025 and 53; Twin 840 and 37.

Still missing:

- **More than one blocker.** The witness enumerates blocks (up to 4,096), so two untapped
  creatures against forty tokens is past its cap and past the trial's allowance. A bound on
  what blocks can stop would certify these; the engine test
  `swarm_witness_certifies_a_wide_attack_through_a_few_blockers` (ignored) records the gap.
- **Several opponents.** The witness certifies an attack at one player in a two-seat game.
- **Tokens without haste** (Midnight Guard + Presence of Gond) make no attack this turn, and
  nothing keeps them for the next: the hand-back unit of the plan is not built.
- **A take that ends mid-lap.** Restoration Angel's loop is offered with the last Angel trigger
  still to resolve, so its take never leaves an empty stack. Finishing it needs the take's
  own tail certified with the loop (an engine shortcut ending point after the lap), not a
  resolution in the window.

### Progress in the position score (2026-12-09)

The search valued a line by life, board, cards and mana. A line that cast Demonic Tutor for the
last card of a rehearsed combo and a line that cast a 2/2 differed only by the 2/2's body, and
losing a piece cost only that card's scalar. Now a seat pursuing a combo it rehearsed and won
with adds how close it stands (`combo/progress.rs`, `PlannerServices::combo_progress_term`):

- **The curve.** For each pursued combo, the steps still to take: each card not in reach
  (hand, command zone, the seat's battlefield) is one, a tutor in hand that can find it covers
  it at half a step, and a tutor cast in the line that found a card covers it. The term is
  `2^-steps` of `ASSEMBLED_COMBO_VALUE` (16) for the nearest combo, not the sum of them. A combo
  with a card that can no longer be in the library is worth nothing, so a piece lost with no
  other copy costs the whole share.
- **What it reads.** Only what the seat knew where it began deciding (`RootSight`): the search
  plays on the real game, so a simulated draw takes the real top card (CR 401.2). A card the
  seat could not see there counts at a leaf by where it is, never by what it is: drawing the
  missing piece and drawing a land score alike. A cast tutor is credited with the card it was
  cast for when its own resolution moved a card the seat could not see out of its library into
  the zone the tutor puts what it finds, and that card is in reach: read from the turn's moves
  (`zone_changes_this_turn`, CR 400.7), between its cast in the line and its leaving the stack
  (CR 608.2n), wherever it goes (Green Sun's Zenith shuffles itself into the library), never
  from which card it was. A draw (CR 121.1), a fetched land, or a card another spell put into
  the hand finds nothing for it, nor does a tutor discarded or countered. At a later turn, where
  those moves are gone, every tutor the seat held counts as held: casting one never scores below
  holding it. Other seats score no progress.
- **Simulated tutors.** Quiescence answers the deciding seat's own prompts with its pursuit, so
  a simulated Demonic Tutor takes the missing piece (it took the scalar-best card before). A
  leaf where the seat owes its own prompt while a spell is still resolving (the library search
  of a tutor whose stack entry is gone, CR 608.2c, CR 608.2n) is resolved before it is scored; before,
  the deeper rungs valued the tutor as if it had found nothing.
- **Unchanged for everyone else.** A seat with no catalog, or whose rehearsal showed no win,
  scores exactly as before: every new path is gated on a pursued win. The combo search
  (`combo/certify.rs`) does not read the evaluator.

Whole games (`deck_knowledge_in_whole_games`, seeds 1000-1199, paired with main on the same
seeds):

| Opponent | Knowledge | Wins main → branch | Gained | Lost | Assembled |
|---|---|---|---|---|---|
| Fair | Rehearsed | 55 → 64 | 25 | 16 | 78 → 99 |
| Fair | KnownBeforeGame | 55 → 66 | 27 | 16 | 81 → 103 |
| Interactive | Rehearsed | 44 → 52 | 17 | 9 | 55 → 70 |
| Interactive | KnownBeforeGame | 45 → 52 | 17 | 10 | 58 → 74 |

Pooled, 86 games turned into wins and 51 into losses (sign test p = 0.004). The weight was
chosen on seeds 1000-1079: 8 and 16 gained about the same and cannot be told apart over all
200 seeds; 32 and 48 assembled more often but lost more of those games, and against the
interactive opponent gave the gain back. 16 is the smallest of them at which a seat made to
discard keeps a piece it has no other copy of.

Known gaps (`combo/progress.rs`): a card the seat saw, shuffled back into its library by a line
and drawn again, counts as itself (whether the line draws it rests on the shuffle); a tutor that
puts the card on top of the library or into the graveyard (Vampiric Tutor, Entomb) finds nothing
once cast; at a position in a later turn, where the turn's moves are cleared, a tutor counts as
held whether it found its card or was discarded or countered; a tutor countered while an ability
of the seat's (a landcycling, an enters-the-battlefield trigger, a fetchland) put a card it could
not see into the zone the tutor delivers to is taken for one that found it, as no record says
whether a spell left the stack resolved or countered (the engine's `resolved_rules_journal`,
which keeps each move's cause, could close this); quiescence's answers to the
seat's own search and discards read the leaf with no blinds, as main does at every decision; the
seat still loses many of the games in which it assembled the combo (lost-assembled rises with
the assembly count).

### Protection and when to go off (2026-12-09)

A certified line wins if every opponent passes (CR 117.3d). Two pieces now weigh the opponent
who does not:

- **Protection kept for the combo turn** (`policies/combo_protection.rs`,
  `ComboProtectionReservePolicy`). While the deciding seat holds every card of a combo it
  rehearsed and won with, and the cards of it still to be cast cost at most one mana more than
  its mana sources make, tapped ones included (`PursuitView::complete_cards`,
  `zone_eval::mana_capacity`; a `with` payoff with an X is left out, since it spends what the
  combo makes), casting its protection is rejected: an instant-speed counterspell (CR 701.6a)
  whose target may be a noncreature spell (CR 115.1a; Counterspell, Negate, Swan Song, not
  Essence Scatter or Stifle, which cannot counter what the line casts), or an instant-speed
  spell that gives its permanents hexproof, shroud, indestructible, protection, phasing or
  damage prevention (CR 702.11b, CR 702.18a, CR 702.12b, CR 702.16a, CR 702.26a, CR 615.1a).
  Preventing combat damage only (Fog) protects nothing from removal, so it is never kept.
  Exceptions keep the rejection safe:
  - an opponent's spell or ability on the stack that would take one of the combo's cards: by
    target (counter, destroy, exile, bounce or damage it), or without one, by its filter:
    destroy all (CR 701.8a, Wrath of God, Shatterstorm), exile or return all from the
    battlefield (CR 406.1, Farewell, an overloaded Cyclonic Rift), damage to each creature
    (CR 120.3, Blasphemous Act), -X/-X that leaves a creature no toughness, or no more than the
    damage already marked on it (CR 704.5f, CR 704.5g; Disfigure, Toxic Deluge), or the seat sacrificing one of a kind (CR 701.21a, Diabolic
    Edict; "each player" and "each opponent" edicts such as Innocent Blood and Liliana's
    Triumph, read for the seat as the resolver repeats them for each player). Taking control
    takes a piece too (CR 613.1b): a theft or exchange that targets it (Act of Treason,
    Switcheroo), "gain control of each" of a kind (Subjugate the Hobbits), or an Aura spell
    that gives its controller the permanent it enchants, aimed at it (CR 303.4a; Control Magic,
    Steal Artifact). That is what the card is kept for.
  - the seat losing without it: the opponents' damage and life loss on the stack adding up to
    its life (CR 120.3a, CR 119.3, CR 104.3b), with X read as announced on casting (CR 601.2b;
    Exsanguinate, Blaze) and an X not yet known taken as lethal; or a spell or ability that
    makes it lose the game (CR 104.3e) or an opponent win (CR 104.2b, CR 104.1); or the
    creatures attacking it dealing at least its life in combat damage (CR 510.1a), on an empty
    stack as well: every attacker before blockers are declared, then the unblocked ones and the
    blocked ones with trample (CR 509.1h, CR 702.19b), double strike counted twice
    (CR 702.4b). Teferi's Protection is cast to survive a lethal attack, never held for a
    combo the seat would not live to play.
- **When to go off** (`combo/timing.rs`, called from `certify::next_line_action` for a new line
  only, never one being played). The found line is replayed on a copy, the opponents passing
  as the search assumed, to read what it exposes: the spells it casts that can be countered,
  and the seat's permanents it targets or activates (CR 608.2b). For each opponent the chance
  it answers now comes only from what the seat may know (CR 400.2, CR 402.3): no card in hand
  or no untapped mana is no risk; otherwise each unseen card in its hand is an answer at the
  rate of the cards it has shown (graveyard, battlefield, exile, a revealed card) that answer
  this line and that its open mana can cast, pulled toward a deck-agnostic prior. Its hand,
  library, deck list and the random stream are never read.
  - **The prior is the table's.** Half an answer in ten cards, split among the opponents still
    in the game: a pod of four is not taken to hold three times the answers before any of
    them shows one. A two-player game reads the whole prior, as before.
  - **Cover matches the threat.** A spell of the line is covered only by a counterspell the
    seat can still pay for after that spell is cast (read on the replay) and that can counter
    a noncreature spell (Essence Scatter covers nothing); a spell that
    protects permanents, such as Heroic Intervention, does nothing for a spell on the stack.
    A line that exposes only permanents is covered by a payable spell that protects them, or
    by a payable counterspell while every answer the seat has seen can be countered.
  - **Holding back.** The line is held back for the turn when that chance is at least
    `WAIT_RISK` (0.25), the seat has no cover, and its opponents' creatures could not deal it
    its life next turn (CR 508.1a). A seat holds back at most one turn a game. A held line is
    searched again in the same phase (the search memo does not count it as a miss), so an
    opponent tapping out later lets it go; the searches a turn stay capped at three.
  - **Bounded.** The check shares the search's deadline and plays the line once it has
    passed, as main does; the replay answers at most 32 prompts for the opponents per step.

  While it waits, the payoff and the cards the line casts stay held (`combo_hold.rs`).

A seat with no catalog decides as before: the policy finds no complete combo, and the gate
runs only on a line the catalog search found.

Whole games (`deck_knowledge_in_whole_games`, seeds 1000-1199, paired with main on the same
seeds; `WAIT_RISK` chosen on seeds 1000-1079):

| Opponent | Knowledge | Wins main → branch | Gained | Lost | Went off into an answer | Lost while assembled |
|---|---|---|---|---|---|---|
| Fair | Rehearsed | 64 → 64 | 0 | 0 | 0 → 0 | 36 → 36 |
| Fair | KnownBeforeGame | 66 → 66 | 0 | 0 | 0 → 0 | 39 → 39 |
| Interactive | Rehearsed | 52 → 53 | 1 | 0 | 7 → 5 | 18 → 19 |
| Interactive | KnownBeforeGame | 52 → 53 | 1 | 0 | 7 → 5 | 19 → 20 |

Two games turned into wins and none into losses (sign test p = 0.5); 14 of 800 rows changed.
Rerun after the round-1 review fixes (threats without a target, lethal X and game loss, the
imminence gate, cover matched to the threat, the prior split among opponents, a held line
searched again in its phase): the same 800 rows, row for row. Rerun again after the round-2
fixes (lethal combat, Fog left out, the counterspell's target read, theft, each-player
edicts): again the same 800 rows, row for row, seed 1057 included. The bench has no lethal
attacks into a held counterspell, no theft and no edicts at the combo seat, so none of them fires
there; their tests cover them. The bench is two-player and its
combo deck holds no protection, so of those only the re-search could have moved a game, and
none did.
The gain is one game, seed 1057, in both arms: the seat waited out a turn in which the
opponent, with four lands open and three cards in hand, cast Essence Scatter on Walking
Ballista on main. At 0.35 no game changed
its winner. The seat that waits does not always gain: on seed 1084 it held its line, was not
answered, and lost on the turn main lost after being countered (so one more game is lost
while assembled), and on seed 1028 it ends a game main left undecided at the turn cap with a
loss on turn 28. The bench's combo deck holds no protection, so Step 2 and the cover rule do
not fire in it; their tests do. The combo bench (`assembled_combos_played_by_the_ai` and
`_with_a_catalog`) is unchanged, row for row: its opponents hold no cards, so every gate reads
no risk.

Cost: the gate replays the found line once to read its exposure, and once more for cover
when the risk is high enough. It runs only when the search finds a new line, at most once per
position the search memo covers. In a debug build, under a loaded bench, a 48-step line took
0.3-0.9 s (median 0.73 s over 114 gates in 480 games, about 0.2 s a game); a seat without a
catalog never reaches it, and the policy returns at its first, card-local check for every cast
that is not protection.

Still missing:

- **Next-turn cover.** The plan's rule "wait only if cover is likely next turn" is not built;
  waiting buys only the chance that the opponent taps out or empties its hand. A seat that
  could draw or tutor protection next turn does not weigh that.
- **Free answers and abilities.** A counterspell cast for an alternative cost (CR 118.9), which
  open mana does not limit, is outside the model, on both sides: the engine has no production
  check of whether an alternative cost is payable (only a test-support probe), so neither the
  opponents' free answers nor the seat's own free protection (Force of Will, Pact of Negation)
  are counted. An opponent's activated ability on the battlefield is not modelled either.
- **Several opponents.** The prior is split among them, but their risks are combined as if
  independent, and the seat waits for the table, not for a window per opponent.
- **Recording the exposure during the search.** The gate replays the line instead of reading
  what the search saw on the way, which is what costs the time above.

### Mulligans (2026-12-10)

The keep decision (CR 103.5) now reads the seat's rehearsed combos.

- **What the hand offers** (`PursuitView::hand_access`). For each live combo (a rehearsal
  won with it, and every card it still lacks may be in the library), how many of its cards
  and `with` payoff the hand is short once its pieces are counted and each tutor in hand
  stands in for one missing card it can find (`ComboRoles::finds`). Tutors and missing cards
  are paired by a maximum matching, so two tutors that can only find the same card count
  once, and a tutor that is itself one of the combo's cards does not count as its own
  finder. The best combo is the one fewest cards short.
- **Scoring it** (`policies/mulligan/combo_access.rs`, `ComboAccessMulligan`).

  | Hand | Exhibition, Core, Upgraded | Optimized, cEDH |
  |---|---|---|
  | Short 0 cards | +4 | +4 |
  | Short 1 card | +2 | +2 |
  | Short 2 or more, some access | 0 | 0 |
  | No piece and no tutor for any live combo | 0 | −5 while the next mulligan is free (CR 103.5c), −2 on a two-player first hand, else 0 |

  The policy never forces a keep or a mulligan: a combo hand with one land and no fast mana
  is still mulliganed by the land checks. The plan's −2 for no access was too small to
  turn down a sound cEDH hand (+3 for its lands and +1 for its staples), so a free mulligan
  takes −5; a costly first mulligan keeps the plan's −2.
- **One authority per combo.** `BracketKeepablesMulligan` no longer adds the hand-written
  registry's +5 for a line whose cards a live catalogued combo also holds: the catalog
  scores that combo. A registry line no live combo covers (Thassa's Oracle + Demonic
  Consultation in hand while the live combo is another) still counts, so the no-access
  markdown does not mulligan a win in hand. A hand the catalog calls complete still skips
  the staple checks, as before.
- **Bottoming.** The bottoming before the mulligan decision (Tiny Leaders, TL:R 906.6) reads
  the seat's combo roles, as the bottoming after a mulligan already did, and answers from
  the seat's own issued selections.
- **Fast mana in a one-land hand** (`policies/mulligan/fast_mana.rs`). `KeepablesByLandCount`
  (six- and seven-card hands) and `BracketKeepablesMulligan` at cEDH no longer force a
  mulligan on a one-land hand that holds artifact mana it can put on the battlefield and
  tap on its first turn, plus another spell those sources can cast early. Read from the
  parsed cards, failing closed:
  - the mana ability may cost only tapping or sacrificing the rock (CR 605.1a; Lion's Eye
    Diamond is out; an artifact creature without haste cannot tap on turn one, CR 302.6) and
    must have no spend restrictions (CR 106.6; Jeweled Lotus is out);
  - activation restrictions are asked on the turn-one board (CR 602.1b; Mox Opal counts
    with three artifacts, not one), and the ability must make mana there: a fixed positive
    amount or a count that resolves above zero (Everflowing Chalice cast from the hand has
    no charge counters);
  - a rock must be cast for a payable cost (CR 118.6, CR 202.1b) with no {X} (CR 107.3):
    Lotus Bloom, Sol Talisman and Astral Cornucopia are not counted, and duplicate
    legendary rocks respect the legend rule (CR 704.5j);
  - the land face (including modal DFC land back faces via `swap_object_faces`, CR 712.12)
    must remain on the battlefield through both entry replacements (Lotus Vale and Lake of
    the Dead sacrifice permanents on turn one that the hand lacks) and its own enters
    triggers (CR 603.6a — Simic Growth Chamber, Coral Atoll, and Lotus Field leave the lone
    land gone) and must have an unrestricted (CR 106.6), non-summoning-sick (CR 302.6 — Dryad
    Arbor), conservatively payable (CR 119.4 `< life`), positive-yielding mana ability on
    the turn-one board via the engine's `activatable_land_mana_options` (Dark Depths, Maze
    of Ith, Temple of the False God, Cabal Coffers, an empty-board Gaea's Cradle, and lands
    whose dynamic type set is empty like Reflecting Pool, Exotic Orchard, or Meteor Crater
    leave the hand unread per CR 106.5 and CR 106.7; Wastes, Ancient Tomb, and Mana
    Confluence count);
  - a land whose enters-tapped replacement applies on turn one (CR 614.12 — Remote Isle,
    Hagra Mauling // Hagra Broodpit, a checkland with no other lands, a Battlebond land with
    one opponent, or a reveal land like Port Town without a matching card in hand per
    CR 701.20b) pays for no one-cost rock, whereas an optional tap replacement (Echoing Deeps),
    a shock land (Watery Grave) or bolt-land back face (Shatterskull Smashing //
    Shatterskull, the Hammer Pass) with enough life (`< life`, CR 119.4), a fast land with
    zero other lands (Blackcleave Cliffs), or a four-player Battlebond land does;
  - a rock that enters by discarding a card instead needs a spare card its discard filter
    accepts, other than the hand's one land (Mox Diamond does not count beside the only
    land), and the card it discards is not the hand's spell;
  - Chrome Mox takes the colors of a colored card nothing else spends;
  - colors read from other permanents or the commander (Mox Amber, Arcane Signet, which
    also costs two) are not counted.

  Zero-land hands are unchanged.

Measured 2026-12-10 on branch `ai/goal-1-combo-mulligans-20261210` (release build).
`combo_mulligan_hands` (ignored; `MULLIGAN_HANDS`, `MULLIGAN_THREADS`) deals
the same seeded opening hands to the combo seat twice, without and with its rehearsal, and
plays the mulligan step through `deterministic_choice`. Two tables: the bench's 60-card deck,
two players, and a 99-card Commander list of the three pieces, six tutors and U/B filler, four
players with the free first mulligan. "Near" is a kept hand at most one card short of the
combo; "access" is a kept hand with any piece or a tutor that finds one; the last two columns
are combo pieces and tutors bottomed per 100 hands. 2000 hands per arm:

| Table | Arm | keep@0 | keep@1 | keep@2 | near | access | pieces/100 | tutors/100 |
|---|---|---|---|---|---|---|---|---|
| Bench | without | 81.3% | 79.9% | 100% | 32.0% | 73.2% | 2.4 | 5.4 |
| Bench | rehearsed | 81.3% | 79.9% | 100% | 34.9% | 76.5% | 0.0 | 0.2 |
| Commander | without | 79.0% | 78.4% | 96.7% | 8.9% | 46.1% | 0.2 | 0.7 |
| Commander | rehearsed | 79.0% | 78.4% | 96.7% | 9.4% | 46.5% | 0.0 | 0.0 |

Seed for seed, the bench gains 58 near hands and 67 with access and loses none; the
Commander table gains 11 and 8. The keep rate does not move at any depth: in these hands the
land checks decide every mulligan, and what the rehearsal changes is which cards go to the
bottom. Neither list holds fast mana, and the no-access markdown (Optimized and cEDH tables
only) turns no keep into a mulligan here; the tests hold both.

Whole games (`deck_knowledge_in_whole_games`, 40 games per arm and opponent) were measured
row for row at the base and `25ce72828b`: KnownBeforeGame wins 11 of 40 against the fair
deck and 8 of 40 against the interactive one, as before. Neither benchmark list holds fast
mana, reveal lands, or creature/dynamic lands; paired-seed `cargo ai-gate` (30/30 games
identical against base) and `cargo ai-perf-gate` (0 FAIL / 45 PASS, no baseline refreshed)
passed locally at `25ce72828b`, and subsequent fail-closed `fast_mana.rs` tightenings are
re-verified on every PR commit by the `AI gate/Paired-seed AI gate` and
`AI gate/Decision-cost perf gate` CI workflows (no baseline refreshed).

Still missing: the plan's mana-progression read of a hand (whether its lands and rocks cast
the combo on curve), a protection count for the combo turn, and hands that need a second
land drawn by turn two.

### Singleton Tainted Pact (2026-12-14)

A Tainted Pact walk is certified when the seat's registered deck list (CR 401.1) shows that no
two cards can share a name among those the walk already exiled and those that may still be in
the library (`LibraryAccount::rules_out_two_of_a_name`, names compared by the engine's
`filter::some_two_share_a_name`, a card's other face counted too). Then every repetition offers
the card, and the answers no longer rest on hidden order (CR 401.2): decline until the library
is empty, take the last card. Taking it stops the walk with the library empty; declining it
would exile an empty library with nothing to stop it, the CR 104.4b draw the engine pins.

- **Played out in `settle`.** The walk's answers are no choice of the search's: one step per
  card, no depth spent. With the last-card replays below, a search over a 30-card library
  spends 222 work and one over 85 cards 607, against `MAX_WORK` 4,000 and `REHEARSAL_WORK`
  2,500 (3,500 since 2026-12-16).
- **Order-free steps.** The steps name no library card, and the fingerprint reads counts only,
  so the line is the same steps in any library order and replays through `PlannedLine` and the
  go-off gate (`timing.rs`) like any other.
- **Read as the seat saw it at the root.** The account is built with a `Sight` blind to every
  card the seat could not see where the search started (`Search::unseen_at_root`): a card the
  line drew or the walk exiled is still an unknown card, so its deck-list entry stays among
  those that may be in the library. Only the exiled cards the seat did see are compared
  besides.
- **The walk's cards stay unknown.** Which cards the walk exiles and which one it puts into
  hand rest on hidden order: in another order any exiled card could have been the last. So no
  later step may name any of them (`Path::hidden`): not cast from hand or exile, activated,
  targeted, selected (Karn's face-up exile pick), discarded or sacrificed.
- **The win holds for every last card.** An effect that reads the whole hand or exile without
  naming a card still sees which card is where: Crackling Drake's power counts the instants
  and sorceries in exile, so over Brainstorm and Grizzly Bears, Fling wins only in the order
  that exiles Brainstorm. So the walk's end position is kept (`Path::walks`), and at a won game
  the line's steps after the walk are replayed from it once for each card the walk exiled
  unseen, that card swapped into hand for the one taken
  (`Search::verify_walk_last_cards`). The swap trades the two cards' objects and keeps each
  place's id, zone, timestamp, incarnation and exile marks, then recomputes the layers. Any
  replay that does not win rejects the line, and the search goes on for another. A line
  through two walks is rejected, and no attack is tried from an offer taken after a walk. The
  swap leaves the turn's zone-change history alone. A `ZoneChangeRecord` records all of each
  card's characteristics (name, types, power and toughness, colors and the rest), and only the
  taken card's move from exile to hand varies with library order, so a later count filtered on
  that move (such as `ZoneChangeCountThisTurn` filtered by type) still reads the walk's order.
- **Fails closed** with no deck list, no card database, more unseen library cards than the
  list leaves, a card whose other face the database cannot tell, or a name the library may
  hold twice.

Bench, catalogued: Thassa's Oracle + Tainted Pact 0 of 4 before, 4 of 4 after (29 declines, the
last card taken, then the Oracle on an empty library); uncatalogued it stays 0 of 4. The row's
board now registers its deck list and attaches the card database, as a host does, and has a
third Island: the search does not tap lands for mana before it holds a resource, and the Pact's
automatic payment may spend an Island on its generic mana.

### Escape + Storm (2026-12-14)

Underworld Breach with Lion's Eye Diamond or Lotus Petal and Brain Freeze is certified. Each
lap exiles other graveyard cards (CR 702.138a) and each Brain Freeze is copied once more than
the last (CR 702.40a), so no two laps leave the same board and the engine has no loop to
shortcut. A search that branched at each of the line's hundreds of prompts would not finish.

- **The drive** (`combo/drive.rs`) plays the engine forward without branching, on a copy, through
  the reducer, as one step of the search: deploy the pieces in hand, cast the storm spell (from
  hand first, else by escape), recast by escape each piece that makes more mana than its escape
  costs (a converter, measured on a copy, never named), activate the converters (CR 605.3a).
  Every apply is billed to the search (`MAX_DRIVE_WORK` 2,000) and passes its firewall. Once
  the aim is met it casts no more storm spells but keeps charging mana with the converters,
  always leaving `FINISH_FODDER` (6) graveyard cards for the finisher's own escape. The
  search then descends from the drive's end with one stage fewer, and a finisher cast there
  leads.
- **Two aims.** `Own` mills the seat's library for a finisher that wins with an empty library
  (CR 104.2b): every copy keeps the seat as its target (one `CopyRetarget` prompt per copy, so
  `KeepAllCopyTargets` is answered per copy). It is tried only when no card the seat's deck may
  hold notices being milled (`LibraryAccount::mill_proof`: Gaea's Blessing, Kozilek, Ulamog's
  shuffle) and the finisher is already seen, or surely in the library and one the line may cast
  once milled unseen (any in a rehearsal, a reserved one in a game). `Opponents { keep }`
  sends just enough copies at the seat to refuel the graveyard and the rest at the largest
  opponent library, then a forced draw (Faerie Mastermind) finishes them (CR 121.4,
  CR 704.5b). What a copy mills is measured on a trial copy aimed at the largest library it
  may mill (the seat's only when self-mill is proven inert). A count that emptied that library
  is only a floor, so it is not kept, and no copy goes to the seat. It is tried only with such a finisher seen outside the library, and `keep` is
  the fewest cards a seen one makes the seat draw (`payoff::forced_draw_keep`: the fixed count
  when each player draws, one for a count the game decides, none when only opponents draw).
  Milling the opponents out alone is never a win: they lose only at their next draw
  (CR 504.1).
- **Finishers** are read from the deck list (`payoff::graveyard_finishers`, at most three of
  each kind, by name, so forced-draw cards never crowd out an empty-library one): a card
  whose typed abilities win under a count of its controller's library or make players draw.
  Nothing there says it wins; only the reducer's line does. The rehearsal records which one
  won (`Rehearsal::Wins.finish`), and live play may cast only those.
- **The firewall.** A card the seat could not see in its library is no card the line names,
  with two exceptions. It may be exiled to a cost that takes any other graveyard card alike
  (Breach's escape leg, no filter); a filtered cost or a hand cost rests on what the card is.
  And a search of the seat's own library may choose it once each name chosen is certain in the
  library (`LibraryAccount::certain_in_library`, CR 701.23a); the line then knows it
  (`Path::found`) until a later search shuffles it back. It may be cast, activated or targeted
  once the library is empty, and only if it is a finisher the rehearsal named (live play) or
  any card (the rehearsal itself). Once a line drove, no library may grow, and nothing may
  rest on chance. The rehearsal's blind set is the printed set-out cards still in the library:
  the ones it put on the battlefield or in hand are known. Drives are cached by position, aim,
  and the line's hidden and found cards.
- **Fodder** excludes pieces and finishers and prefers cards that cannot be cast from the
  graveyard, then unseen cards, then seen ones, oldest first. The count the drive relies on
  (`drive::worst_case_fodder`) is the same in every library order: the seen graveyard cards
  that are no piece or finisher, plus the unseen graveyard cards less every copy of a piece or
  finisher the seat sees nowhere (`LibraryAccount::unseen_named`), whether that copy is still
  in the library or already milled.
- **Live play.** An AI pass over a stack is a verified pass, which lets the engine pass for the
  seat at later windows while the stack resolves. So `PlannedLine` skips a recorded seat pass
  over a deeper stack in the same step once the game is past it.

Bench (`breach_lines_played_by_the_ai`, `tool` profile on an x86-64 Linux machine, rehearsal
kept by the host): 16 of 16 won, both boards at 2 and 4 players and every difficulty. Without
the rehearsal the seat finds no line (the Oracle is milled unseen). Each search finds its line
on its first pass, at depth 8:

| Board | Rehearsal | Live search | Turn |
|---|---|---|---|
| Lion's Eye Diamond, 2p | 188 work, 219 ms | 121 work | 97 actions, 0.68 to 0.69 s |
| Lion's Eye Diamond, 4p | 288 work, 240 ms | 181 work | 135 actions, 0.94 to 1.12 s |
| Lotus Petal, 2p | 194 work, 227 ms | 145 work | 102 actions, 0.75 to 0.86 s |
| Lotus Petal, 4p | 294 work, 254 ms | 215 work | 140 actions, 0.94 to 1.01 s |

phase-ai ships no catalog: the two entries live in the bench and tests.

### Rehearsing before the first turn (2026-12-16)

Until now a seat rehearsed one combo a turn, at its first decision in its own main phase. Two
things followed. The keep decision and the cards bottomed (CR 103.5) came before any
rehearsal, so a seat whose host handed in no rehearsals had no live combo there:
`ComboAccessMulligan` abstained and `PursuitView::roles` was `None`, and whole games bottomed
Demonic Consultation and Vampiric Tutor from opening hands. And the later rehearsals ran on
crowded boards: on turns 5 to 16, with 20 to 45 permanents in play, every apply costs more,
and 9 of 64 rehearsals (3 Tainted Pact, 6 Breach) ran out of `REHEARSAL_WORK` and were kept
as `NoWin` for the rest of the game.

- **When.** `plan::rehearse_pregame` runs in `search.rs` right before the context of a
  `MulliganDecision` or `OpeningHandBottomCards` decision is built, so the decision reads what
  it showed. It rehearses each combo not yet rehearsed, in catalog order, up to
  `MAX_REHEARSALS` a game, whether or not the opening hand holds all its cards (no live search
  answers for them before the first turn). It runs nothing for a seat without a catalog, and
  for the configurations that never search for a line (no play lookahead, determinized
  search, or a zero time budget outside measurement mode, as `rehearsal_budget` reads it).
  `combo_work_due` reads the same `combo_search_budget`.
- **Where.** On a copy of the game set to the seat's own precombat main phase of the first
  turn, the seat active and to act, the stack empty, loop detection interactive. Every card
  stays where it is, so the battlefield is empty and each apply is as cheap as it will ever
  be. `rehearse` keeps its own `search_may_start` contract.
- **The clock.** Outside measurement mode the rehearsals of one decision share
  `PREGAME_BUDGET_MS` (3 s), each also held to `REHEARSAL_BUDGET_MS`; measurement mode runs
  on work alone. No rehearsal starts with less than `MIN_PREGAME_SLICE_MS` (10 ms) of the
  shared clock left; a rehearsal the shared clock cuts short has spent it, so none follows.
  Each combo is tried before the first turn once a game (`DeckPlan::pregame_tried`), so a
  slow machine does not spend the clock on the same searches again at each keep decision
  after a mulligan. A rehearsal the clock cut short is not kept and does not count against
  `MAX_REHEARSALS`, so the seat's first main phases still try that combo (`next_to_rehearse`
  reads only what is kept and counted), however many mulligans or however short a
  `time_budget_ms` came first. A rehearsal before the first turn names no turn, so the first
  turn may still rehearse.
- **More work.** `REHEARSAL_WORK` is 3,500 (was 2,500), still under `MAX_WORK` 4,000, so a
  rehearsal the game itself runs on a crowded board has room for a Tainted Pact walk.

The bottoming after a mulligan also reads the hand's mana and early plays
(`search.rs::plan_aware_bottom_cards`). Before, every card that was not a combo card or a land
was ranked by `intrinsic_value`, half a point per mana: a zero-cost Mox scored 0 and went to
the bottom first, a one-mana tutor scored 0.5, below any four- or five-mana spell, and a
one-land hand kept for its fast mana bottomed that mana.

The tiers, lowest first: `Ranked < FastMana < Payoff < Combo(PieceRole) < NeededMana`.

- **Fast mana** (`BottomTier::FastMana`, above every ranked card): a nonland card cast for a
  fixed cost of at most two (CR 202.3) with a mana ability (CR 605.1a) that costs only
  tapping or sacrificing itself and makes mana spent on anything (CR 106.6: an empty
  `restrictions`; Jeweled Lotus's mana, spent only on a commander, is not)
  (`mulligan::cheap_mana_sources`): Moxen, Sol Ring, Mana Vault, Arcane Signet, Talismans,
  mana creatures. A `{1}, {T}` guild Signet spends mana to tap, so it is not fast mana; nor
  is Lion's Eye Diamond, whose ability discards the hand: it is kept only as a card of a
  live combo. What the card's mana reads from the rest of the hand, the hand must hold, read
  on a board with every permanent card of the hand and the player's commanders in play, one
  of each legendary name (CR 704.5j): a condition on activating it holds there (CR 602.1b:
  Mox Opal's metalcraft needs three artifacts, the Mox among them, and a second Mox Opal is
  not one); a color among permanents comes from a colored (CR 105.2) permanent of its filter
  there (Mox Amber needs a legendary creature or planeswalker, in hand or the commander);
  Chrome Mox needs a colored card to exile; Mox Diamond needs a land card to discard besides
  one land the hand keeps to play (CR 614.1a: beside the hand's only land it nets no mana);
  Arcane Signet needs a commander (CR 903.4f) whose color identity has a color (CR 903.4); a
  mana ability whose amount counts permanents makes some on that board (Rofellos, Llanowar
  Emissary needs a Forest in hand). A card spent as a source enters is spent once: two
  Chrome Moxes need two colored cards to exile, two Mox Diamonds two spare lands, and an
  exile takes a card that is no cheap mana-source candidate first, then one that is no
  legendary permanent. A card spent so is off that board: Mox Amber cannot read the legend
  Chrome Mox exiles, and a count that read one is counted again without it. Of two legendary
  cards of one name only the first is fast mana (CR 704.5j).
- **Judged by the hand kept.** Once the cards to bottom are chosen, the fast mana and the
  one-land hand's rocks kept are read again against the cards kept. One that no longer makes
  mana there (bottoming Ornithopter leaves Mox Opal two artifacts; bottoming the only
  colored card leaves Chrome Mox nothing to exile, as fast mana or as a one-land hand's
  rock) is ranked as surplus mana and the bottoming is chosen again, until every card kept
  as mana still makes it. Each pass rules out at least one more card, so it ends.
- **Only the fast mana the hand needs.** With `kept = min(lands, land target) + one-land
  rocks`, at most `min(land target + 2 − kept, final hand size − kept − 1)` cards of fast mana
  are promoted, the cheapest first (ties to the higher `intrinsic_value`). The rest is surplus
  mana, ranked at −2: above a surplus land (−5), below every spell. Two Forests and four
  one-mana dorks in a six-card hand bottom a dork, not the hand's one spell.
- **Payoffs** of the deck's plan (`BottomTier::Payoff`, was ranked at +25) are kept over its
  fast mana.
- **A one-land hand's rocks** (`mulligan::one_land_fast_mana_rocks`, the rocks
  `one_land_fast_mana` counts) are kept with the lands the hand needs
  (`BottomTier::NeededMana`, formerly `NeededLand`), even when the rock is a combo card
  (Lotus Petal with Underworld Breach). A needed land is tiered whenever a combo role, a
  plan payoff, promoted fast mana or such a rock is, so it stays above them. A modal DFC
  with a land back face counts toward the land target (CR 712.12); surplus lands are cut
  from land-only cards first, and a modal DFC the target does not need is ranked as the
  spell it also is.
- **Ranked cards** use `opening_hand_keep_value`, read only here (`intrinsic_value`, which
  scry, dig and discard read, is unchanged): five points for a card of fixed mana value 0 to
  2, falling by one a mana to one at six and up, and one for a card whose cost holds {X}
  (CR 107.3 + CR 202.3e: X is 0 in the hand, so its mana value says nothing of when it is
  cast). A creature adds its body, halved for each mana its fixed cost exceeds the hand's
  kept mana plus one more land drop. A library search of mana value 2 or less (a search that
  delivers its card, cheap land-search ramp included, or a reveal until a named card) adds
  10; an {X} search is read at X 0 (Green Sun's Zenith, Finale of Devastation: its base cost
  is low, so it is cast for a small X in the early turns), while an {X} spell that is no
  search (Exsanguinate, which needs a large X to matter) is left at 1. A permanent of fixed
  mana value 3 or less that draws from a triggered ability that can fire again and again
  adds 6 (Rhystic Study, Mystic Remora, Esper Sentinel; not a trigger on the card's own zone
  change, such as Wall of Omens entering). Cards it cannot tell apart go in
  `intrinsic_value`'s order. Surplus lands (−5) and the combo tiers are as they were.

Measured on an x86-64 Linux machine. The keep-decision gate, which rehearses all four combos
and makes a second keep decision without them, takes 0.65 s in the `tool` profile. The Breach
bench (`breach_lines_played_by_the_ai`, `tool`) is still 16 of 16 won. `cargo ai-gate --games 10
--seed 10573729 --difficulty medium`: 0 FAIL, 1 WARN (affinity-mirror, as on `main` with the
same card data), no baseline refreshed. Against the old perf baseline, recorded on other card
data (hash `bbb7a5bf`), `cargo ai-perf-gate` failed three whole-game counters
(`crew_eligibility_scans`, `mana_display_swept_objects`, `raw_validation_state_clones`) while
every per-decision counter passed; none of its decks has a catalog. The baseline is refreshed
on this card data (hash `977bd245`, the card data CI builds) with
`scripts/validate-ai-perf-reproducibility.sh`: 25 median-of-five runs, 0 of 45 counters over
margin, the slowest run 90 s and the cold build 322 s, well inside the 25-minute CI budget.

Gates: `a_seat_rehearses_its_combos_at_its_first_keep_decision` (a singleton deck with
Thassa's Oracle + Demonic Consultation, Thassa's Oracle + Tainted Pact, and Underworld Breach
+ Brain Freeze with Lotus Petal or Lion's Eye Diamond: all four rehearsed to `Wins` at the
first keep decision with nothing in play, and the hand is kept on combo access),
`a_seat_rehearses_its_combos_before_it_bottoms_its_opening_hand`,
`pregame_rehearsals_the_clock_cuts_short_leave_the_game_its_rehearsals` (a millisecond a
search at the first keep decision keeps nothing and spends none of the game's rehearsals,
and the two keep decisions after it try none of them again; the
first main phase still rehearses Thassa's Oracle + Demonic Consultation to `Wins`),
`an_opening_hand_keeps_its_fast_mana_and_cheap_tutors`,
`an_opening_hand_bottoms_the_fast_mana_it_does_not_need`,
`a_plan_payoff_is_kept_over_the_fast_mana_the_hand_needs`,
`fast_mana_that_needs_the_rest_of_the_hand_is_kept_only_with_it`,
`fast_mana_the_bottoming_would_disable_is_not_kept`,
`a_one_land_hand_keeps_the_rock_that_makes_its_mana`,
`a_one_land_rock_the_bottoming_would_disable_is_not_kept`,
`an_x_tutor_is_kept_over_an_x_spell_that_is_no_search`,
`lions_eye_diamond_is_kept_only_for_its_combo`, and the unit tests
`fast_mana_needs_what_its_mana_ability_reads_from_the_rest_of_the_hand`,
`fast_mana_that_counts_permanents_needs_them_in_the_hand`,
`fast_mana_makes_mana_spent_on_anything`,
`a_card_spent_as_fast_mana_enters_is_spent_once`,
`a_card_spent_as_fast_mana_enters_is_not_on_the_board`,
`no_pregame_rehearsal_starts_on_less_than_the_least_slice`,
`a_pregame_rehearsal_that_spends_the_shared_clock_leaves_no_slice_for_the_next` and
`a_cut_short_pregame_combo_waits_for_the_game_and_is_rehearsed_there`.

### Keeping the pieces, and withdrawn casts (2026-12-16)

Failures from the bench games of the last two waves, each fixed for its class.

- **Exiled cards are pieces only while castable.** `certify::usable` counted every card the
  seat owns outside its library and the stack, exile included, so a Brain Freeze pitched to
  Snapback still made the Breach line look live, and the line search spent the rest of the
  turn on it (g9 T25: 3,993 of 4,000 work at `ManaPayment`). An exiled card now counts only
  while the engine's casting authority admits a cast from there
  (`ai_support::castable_from_its_zone`; CR 601.3 + CR 601.2a): Misthollow Griffin, an
  Adventure, a foretold or plotted card, impulse draw.
- **Mana the spell cannot use is not tried.** At a spell's mana payment the line search no
  longer tries a mana ability whose mana pays nothing the spell still owes (CR 107.4a; CR
  106.6 for a restriction that keeps the mana from the spell): `certify::spell_mana_still_owed`
  and `pays_none_of`. Such a tap can as well be made once the spell is cast (CR 605.3a). The
  prune is off while a permission lets the seat spend mana as though it were any type (CR
  609.4b), for a convoke-family payment, while a `ProduceMana` replacement (CR 614.1a) or a
  trigger on a tap or on mana (CR 605.1b) is on the battlefield, and for an activation. A
  source whose colour is chosen as it resolves (Lotus Petal, Lion's Eye Diamond) is always
  tried, so Treasures, Lotus Petal and Lion's Eye Diamond still fix colours.
- **Pitch costs keep combo cards.** At a cost choice (CR 118.9 + CR 601.2b: Force of Will,
  Snapback) the seat takes the first payable branch whose card selection can give up no card
  with a combo role (`search::choose_cost_keeping_combo_cards`). A spell whose every payable
  branch gives one up is not announced at all unless the seat is under lethal threat: for a
  spell that prints an alternative cost or a branching additional cost, the tactical gate
  casts it in simulation, reads the cost choice it reaches, and rejects the cast
  (`search::only_combo_cards_pay_cost_choice`), so the gate's rule that announcing commits
  the caster still holds. The combo roles and the threat are read once per gate pass. What
  changes after the announcement is the chooser's to catch: it pays such a branch only under
  threat, and otherwise withdraws the spell through the engine's cancel-cast affordance.
  Lethal threat (`tactical_gate::under_lethal_threat`) is the opponents' untapped creatures
  able to attack for the seat's life, or what is already under way against it
  (`combo_protection::combat_or_stack_threatens_loss`, the reading
  `ComboProtectionReservePolicy` releases protection on too): the creatures attacking it,
  tapped or not (CR 508.1k), and the opponents' spells and abilities on the stack, together,
  would cost it its life (a 2-power attacker and Lightning Bolt at 5 life; an unannounced X
  counts as lethal), poison it out (CR 702.90b) or deal it lethal commander damage
  (CR 903.10a); or a spell would make it lose (CR 104.3e) or an opponent win (CR 104.2b).
  g11 T19 pitched Brain Freeze to Snapback with lands that could pay {1}{U}.
  A limit: a pitch spell whose mana branch can be paid only with a self-sacrificing combo
  permanent the seat keeps (Lotus Petal) passes the gate, since a mana branch counts as
  payable, and `ComboHoldPolicy` then withdraws it at the payment, once a step.
- **Self-sacrificing combo permanents are kept.** `ComboHoldPolicy` now also answers
  `ManaPayment`, `ActivateAbility` and `ActivateManaAbility`: it rejects an ability whose cost
  sacrifices or exiles its own source (CR 701.21a, CR 406.2) when that source is a card of a
  live combo, and, at a mana payment, an action whose payment the engine would make with such
  a card. It does not while the spell being paid for is itself a card of that combo, nor under
  lethal threat; the certified line plays its cards before any policy is asked. When every way
  to go on paying is rejected, for this reason or any other, the seat withdraws the spell
  (`search::every_payment_rejected`). Every mana payment is decided by the session chooser;
  the browser asks its score workers only at priority. g13 T1 sacrificed Lotus Petal for
  Faerie Mastermind.
- **A withdrawn cast is not announced again.** The engine forgets a withdrawn cast once
  priority passes (`cancelled_casts`), so a seat that could not finish paying announced and
  withdrew the same spell at every priority (g9 T25 to T29: Culling the Weak, 28 times). The
  session now keeps each cast the seat withdraws (`AiSession::withdrawn_casts`, the last 16 a
  seat) with a digest of the position it withdrew in (`session::cast_resources`: the turn and
  step; the seat's life, player counters, hand, mana pool, graveyard and the exiled cards it
  may cast; the stack's entries and their controllers; the attackers; and every permanent's
  controller, tapped state, power, toughness and counters), and the tactical gate rejects
  announcing that card again while the digest is unchanged. The browser's score workers keep
  sessions of their own, so the main session drops their rows for such a cast before selecting
  (`search::scores_without_withdrawn_casts`). What the seat pays with and what threatens it
  are both in it, so a
  spell withheld at 3 life against a 2/2 is castable again once the 2/2 grows lethal. On the
  repro board (Magus of the Moon against six nonbasic lands, Llanowar Elves and Lotus Petal)
  the seat withdraws at most once a step.

The Culling the Weak withdrawal itself comes from the engine. At its mana payment
`ai_support::witness_payment_continuations` spends its attempt budget (four reducer applies a
root, at least 16) breadth-first across red taps that pay nothing, and tries the pass that
finishes the payment last, so it never reaches Lotus Petal, then black, then the pass, and
`planner::prepare_payment_candidates` keeps only `CancelCast`. Fewer roots do not help: the
budget shrinks with them. The fix belongs in the witness (try the finishing pass first, or
prune mana a cost cannot take), not here.

Measured on an x86-64 Linux machine, card data `b255bbd7` (generated from this tree). The Breach
bench (`breach_lines_played_by_the_ai`, `tool`) is still 16 of 16 won. `cargo ai-gate --games 10
--seed 10573729 --difficulty medium`: 0 FAIL, 1 WARN (affinity-mirror, one paired L→W flip,
sign-test p 0.25), no baseline refreshed. `cargo ai-perf-gate`: 0 FAIL, 45 PASS against the
committed baseline; none of its decks has a catalog, so no live combo turns on the new checks.

Gates: `an_exiled_card_is_the_seats_only_while_it_may_cast_it_from_there`,
`mana_pays_a_cost_where_its_type_pays_a_symbol`,
`a_mana_ability_whose_mana_the_spell_cannot_use_is_not_tried`,
`a_withdrawn_cast_is_remembered_for_the_resources_it_was_withdrawn_with`,
`cast_resources_follow_the_position_the_seat_casts_in`,
`a_withdrawn_cast_is_not_announced_again_with_the_same_resources`,
`score_worker_rows_drop_a_cast_withdrawn_in_this_position`,
`infect_and_commander_damage_count_toward_lethal_combat`,
`combat_and_stack_damage_are_lethal_together`,
`a_combo_card_that_sacrifices_itself_is_kept_for_the_combo`,
`a_self_sacrificing_source_is_free_without_a_combo_or_under_lethal_threat`, and in
`combo_execution`: `a_pitch_spell_keeps_a_combo_card_when_another_payment_exists` (control: a
fresh session with no combo announces it), `a_pitch_spell_pitches_a_card_the_combo_does_not_need`
(Daze, no combo, lethal threat), `a_pitch_spell_only_a_combo_card_pays_for_is_not_announced`
(controls: Daze, Islands, no combo), `a_pitch_spell_pays_with_a_combo_card_against_a_tapped_lethal_attacker`
(control: tapped, not attacking), `a_pitch_spell_pays_with_a_combo_card_against_a_spell_that_ends_the_game`
(Lightning Bolt at 3 life, a "you win the game" spell; control: Bolt at 4 life),
`a_withdrawn_pitch_spell_returns_once_a_threat_turns_lethal` and
`a_seat_keeps_a_self_sacrificing_combo_card_for_its_combo` (with no combo, Petal pays).

## Design

### 1. Deck plan

Built once per game and seat, beside `DeckFeatures` in `AiSession::from_game`. It is a new
type; the existing `plan::PlanSnapshot` is the curve schedule and keeps its name.

- **Combos in this deck.** A join of the deck's cards against a combo catalog. Each entry
  has its pieces, where each piece must be (battlefield, hand, graveyard, command zone), the
  mana it needs, and what it produces.
- **What each combo produces**, as a typed outcome: wins outright, unbounded damage,
  unbounded mana (which colors, any restriction), unbounded tokens, unbounded enters or
  dies triggers, unbounded draw or mill, a lock. An outcome that is not a win names the
  payoffs in the deck that turn it into one (an X spell for unbounded mana, a drain trigger
  for unbounded deaths).
- **Card roles**: combo piece, payoff, tutor, protection, engine, ramp, removal. Detected
  from the parsed card, as `DeckFeatures` does. No card names in code.
- **Win routes**, ranked: each combo, then the deck's fair plans (commander damage, wide
  board, drain, mill, alternate win cards).

The catalog is data, not code. The host supplies it, the way it supplies card data. The
format follows Commander Spellbook's bulk export (pieces by Oracle id, zones, mana,
produced features). phase-ai defines the typed catalog and the join; it ships no list.

### 2. A goal that lasts

The seat keeps a current route (the nearest combo by missing pieces and mana, or a fair
plan) in the session, and re-ranks when the board changes. The route feeds decisions the AI
already makes:

- tutors fetch the missing piece (replacing the registry lookup in `policies/tutor.rs`),
- mulligans keep hands with pieces or tutors (2026-12-10),
- pieces are not thrown away as blockers, discards or sacrifices,
- protection is held for the turn the combo goes off,
- the position score counts progress toward the route, so search sees it too.

### 3. Recognising a loop the engine can shortcut

Loop detection goes on for AI seats (`Interactive`). The two caps stop counting a repetition
the engine is tracking as a candidate loop, so a seat can finish the first lap and receive
the offer. A resource-only offer (unbounded mana, tokens, triggers) is accepted when the
deck plan names a payoff the seat can then use, for a count that covers it.

This needs an engine change as well. For an unbounded offer that names no winner, the
engine gives the AI one candidate, the decline (`ai_support/candidates.rs`), so today an AI
seat cannot accept an unbounded mana loop even when it wants to. Mana abilities on the
battlefield and in the command zone are also left out of the AI's candidates at priority.

### 4. Playing the line

When a route's pieces are in place, the seat searches for the line on a copy of the game:

1. Limit the moves to the route's pieces, mana, and the payoff.
2. Play forward until the engine offers a shortcut, or the game is won.
3. If the offer is a win, commit that exact line at the real decision, as `reach/` does.
4. If the offer is a resource, take it and search again for the payoff.

The engine certifies every step, so a combo the engine cannot yet run is never attempted in
a real game. It shows up as a failed case instead, which is where the bug list comes from.

### 5. Opponents

A seat reads the same roles off the cards an opponent has shown. A visible combo piece or
engine is a removal priority and raises that opponent's threat, replacing "attack whoever
is easiest".

## Where the data comes from

- **Commander Spellbook** (about 115,000 variants in the October 2026 export): the catalog.
  Its site and backend code are MIT. The combo data carries no stated licence that we have
  found; ask before shipping it inside another project. Yama already uses it, with credit.
- **phase's own corpus** (62 rows, MIT): the only source with lines a machine can run.
- **Found by the engine**: `analysis::ability_graph::candidate_cycles` proposes candidate
  cycles from the cards alone and the loop detector confirms them. Slow, but it needs no
  outside data. Worth trying once step 4 exists, since it is the same search.
- **Forge's combo lists** are GPL and are not used. Whoever has read Forge's source does
  not write this code (see `YAMA.md`).

## Sending it upstream

Everything except the Spellbook file is general: the bench, the catalog type and join, the
goal, the cap change, the certified line search. Each is written as an upstream candidate.
The host passes the catalog in, so upstream can choose its own source. Upstream issue
`#10041` (the AI declines a mana loop it needs) is step 3's first case. Nothing is sent
without Bryan's go-ahead.

## Steps

1. **Bench and baseline.** Done 2026-11-12.
2. **Loop detection on** for AI seats in Yama's lab, and the catalog passed in (a Yama
   change). Live Yama games already run with loop detection on.
3. **Finish and accept loops.** First version done 2026-11-13: a certified line is exempt
   from the caps, and the decision contract admits its mana abilities and counts.
4. **Certified line search** for an assembled route. First version done 2026-11-13; see
   the misses above.
5. **Deck plan**: catalog type and join done 2026-11-13; rehearsal and X-spell payoffs
   done 2026-11-15; typed outcomes and payoffs on the battlefield done 2026-12-08 (goal 4
   Parts A–B). Still to do: ranking a rehearsed payoff in the live search (Part C) and
   Spellbook's `produces` as hints (Part D). In the October 2026 Spellbook export about 20% of
   Commander-legal variants win by themselves; about 29% only make mana and about 51% only
   make triggers, tokens or cards, so most entries need a payoff from the deck beside them.
   The search now looks for one among the seat's other cards once it holds a resource
   (2026-11-13); nothing yet ranks a likely payoff above the rest of the hand.
6. **Goal**: tutors done 2026-11-15; keeping pieces (fork #26) and the score term (#29);
   protection held for the combo turn and the choice of when to go off done 2026-12-09;
   mulligans done 2026-12-10.
7. **Roles and opponents.**
8. **Per-deck report** in Yama: for each deck, which of its combos the AI can run, and the
   engine gaps behind the ones it cannot.

## Baseline

2026-11-12, fork main `273ad56c8`, loop detection `Interactive`, one turn, opponent at 40
life with an empty board, measurement mode, seed 7. Four rows per case: Easy, Medium, Hard,
and cEDH with the deck declared cEDH so the combo policy is on.

| Case | Shape | AI wins |
|---|---|---|
| Heliod + Walking Ballista | loop deals the damage | 0 of 4 |
| Basalt Monolith + Power Artifact, Ballista in hand | mana loop and a payoff | 0 of 4 |
| Devoted Druid + Vizier of Remedies, Ballista in hand | mana loop and a payoff | 0 of 4 |
| Food Chain + Eternal Scourge, Ballista in hand | restricted mana loop and a payoff | 0 of 4 |
| Kiki-Jiki + Felidar Guardian | new object each lap, then attack | 0 of 4 |
| Mikaeus + Triskelion | piece dies and returns each lap | 0 of 4 |
| Phyrexian Altar + Gravecrawler + Blood Artist | sacrifice loop with a drain | 0 of 4 |
| Thassa's Oracle + Demonic Consultation | two-card win, no loop | 0 of 4 |
| Exquisite Blood + Sanguine Bond (control) | mandatory once started | 4 of 4 |

The AI wins none of the 32 games that need it to do anything. That includes the cEDH rows
for the three combos the hand-written registry knows (Heliod, Kiki-Jiki, Thassa's Oracle).
What the runs show:

- **It never plays the first lap.** Each step of a loop looks bad alone (shoot your own
  creature, sacrifice a creature, untap something for no reason), so it is never chosen,
  and the engine has nothing to recognise. The only offers the engine made were to repeat
  an ordinary ability a few more times.
- **It cannot start a mana loop at all.** Mana abilities of permanents are left out of the
  actions the AI is given at priority; they are used only to pay for something. Basalt Monolith, Devoted
  Druid, Food Chain and Phyrexian Altar loops all begin with one.
- **It spends the payoff early.** With Ballista in hand it casts it for X=1 or 2 first.
- **Demonic Consultation stops the seat.** After casting it the AI returns no action
  (`ChooseActionNone`); the card-name prompt has no answer the AI can give.
- **The static ability graph sees little of this.** `candidate_cycles` names a cycle for
  Basalt Monolith and fragments for three other cases, and nothing for the rest, so it
  cannot be the only guide to which cards combine. A catalog is needed.

### What a guided search finds

The same file holds a prototype (`assembled_combos_found_by_a_plain_search`). It is told
only the names of the combo's cards, tries their casts and activations on copies of the
game (mana abilities included), answers prompts, and accepts what the engine offers. It
knows nothing about what a card does.

| Case | Prototype | Engine steps | What the engine offered |
|---|---|---|---|
| Heliod + Walking Ballista | certified win | 32 | a lethal count (39 repetitions) |
| Basalt Monolith + Power Artifact, Ballista | certified win | 546 | unbounded colorless mana, then a lethal count |
| Devoted Druid + Vizier of Remedies, Ballista | certified win | 582 | unbounded green mana, then a lethal count |
| Food Chain + Eternal Scourge, Ballista | certified win | 1,013 | unbounded mana of each color, then a lethal count |
| Kiki-Jiki + Felidar Guardian | no win | 172 | unbounded tokens; the win is an attack, which the prototype does not make |
| Mikaeus + Triskelion | no win | 8,908 | short counts and an unbounded counter loop, no lethal offer |
| Phyrexian Altar + Gravecrawler + Blood Artist | no win | 10,169 | short counts only |
| Thassa's Oracle + Demonic Consultation | no win | 60 | nothing: the card-name prompt has no answer |
| Exquisite Blood + Sanguine Bond (control) | no win | 0 | nothing: the prototype does not attack |

Four of the eight real combos are found and certified from the card names alone. What this
settles for the design:

- The engine already certifies these loops once the laps are played, including the
  two-stage ones (make the mana, then spend it). The AI's missing part is the search.
- The search has to be allowed to activate mana abilities at priority.
- A resource loop and its payoff are two searches. The second starts from the board the
  first one reached. Without that split the prototype finished none of the three mana
  cases.
- After a token loop the right move is to hand back to ordinary play (attack), so taking an
  unbounded resource has to be a result the search can return, not only a win.
- Mikaeus + Triskelion and the Altar loop ran out of budget without a lethal offer. Each is
  either a search-order problem or an engine gap; both go on the bug list until known.
  (2026-12-07: the Altar loop was search order, Mikaeus is an engine gap; see "Long laps".)

The prototype is test code. It keys visited states by serializing the game, which is slow
and leaves out the loop detector's own history (those fields are not serialized), so two
boards that differ only in that history count as one. Its lines repeat steps they do not
need. `planner::quick_state_hash`
was tried first and merged states that differ, so the production search needs its own key
(the loop detector's normalized state is the candidate).
