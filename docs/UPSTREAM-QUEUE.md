# Upstream candidates

Status of each upstream candidate on `sync/upstream-20261210` (rebased onto `phase-rs/phase` `main`
at `79f0411376`, `v0.143.0` + `#12000`). Commits are named by subject, because SHAs change on every
rebase. Every item goes upstream via fresh-upstream-based branches through `/engine-implementer`
(or `Method: not-applicable` when strictly outside engine/parser scope) per [YAMA.md](YAMA.md)
and upstream [AI-CONTRIBUTOR.md](AI-CONTRIBUTOR.md) / [CONTRIBUTING.md](../CONTRIBUTING.md).

Status:
- **ready**: review clean, or only LOW notes listed here.
- **work**: a MED finding or follow-up check to resolve first.
- **evidence**: needs measurements, open-PR overlap check, or maintainer acceptance before a PR.
- **blocked**: cannot be opened now (duplicate in flight or protected architecture awaiting issue acceptance).

## Sync verification note (2026-12-10, base `79f0411376`)

Local checks on `sync/upstream-20261210` (stable Rust, `CARGO_BUILD_JOBS=1`):
- `cargo fmt --all -- --check`: clean.
- `./scripts/check-parser-combinators.sh upstream/main`: Gate A PASS.
- `node scripts/check-protocol-version.mjs --base upstream/main`: passes.
- `cargo +stable check -p phase-engine --test integration`: passes.
- `cargo +stable check -p phase-ai -p phase-llm -p phase-parser --tests`: passes.
- `cargo +stable test -p phase-engine --test integration furygale_flocking`: 1 passed (`furygale_flocking_makes_two_hasty_flyers_for_each_opponent`).

Full test suites, Clippy, WASM, frontend, and AI gate checks run on the check-only CI PR into `sync-base/upstream-20261210`.

---

## Upstream PR wave plan (Waves 1–4)

Upstream PRs are grouped into coherent CR/subsystem waves rather than one mega-PR or dozens of tiny
isolated edits. Every PR branch is cut cleanly from fresh `upstream/main` and verified for still-present
reproduction and absence of duplicate open upstream PRs before opening.

### Wave 1 (PRs 1–7 — fast, clean wins)

| PR | Candidate commit(s) | Status | Notes / Pre-PR checks |
|---|---|---|---|
| 1 | `fix(parser): "exile all the cards from your hand" is the whole hand` | **merged** | `phase-rs/phase#12026`, merged `2026-12-11` |
| 5 | `fix(engine): The Lord of Pain targets a player other than the caster` + `Preserve the all-player domain of retained another-player choices` | **merged** | `phase-rs/phase#12073`, merged `2026-12-14` |
| 6 | 11 `fix(llm):` commits (`show eliminated players as eliminated in the position`, `say which stack entries are abilities, with their text`, `show summoning sickness only on creatures it restricts`, `describe a delve payment as delve, not convoke`, `name the spell, ability or trigger a decision belongs to`, `say which optional cost is offered and how often it was paid`, `show tokens, copies and the command zone in the position`, `print keywords, counters and type lines as a player reads them`, `name a granted activated ability by its keyword and cost`, `say what pending abilities will do and what they target`, `tell a token and a copy from their namesake card in option labels`) | **in progress** | Auditing each against current upstream `crates/phase-llm/` and keeping changes inside `crates/phase-llm/` via `DerivedViews` |

### Wave 2 (PRs 8–12 — coherent engine subsystem bundles)

| PR | Candidate commit(s) | Status | Notes / Pre-PR checks |
|---|---|---|---|
| 8 | Required additional cost joint castability (`judge a required cost's sacrifice and life beside its mana`, `keep a target discount when judging a kept sacrifice`, `reserve a required cost's life and sacrifice for each target assignment`, `price a target discount with the permission's costs and past the assignment cap`, `judge the assignment cap's best total without widening the declaration preview`, `judge each target assignment's committed cost by the declaration authority`, `name the declaration authority's target pricing with SpellCostTargets`, `a reserved creature can't also pay for harmonize or delve`, `delve fuel excludes a held card in the shared predicate`, and integration pins for Deadly Dispute + Phyrexian life + Killian + harmonize/Water Whip) | ready | Confirm Killian sacrifice mana-payment interaction behavior on `upstream/main` |
| 9 | Repeatable optional cost & minimum-X offer/decline pricing (`price an X offer at its stated minimum X`, `offer a repeatable cost's payment only while the total is payable`, `price a repeatable cost's committed total by the authority that offered it`) | ready | Inspect open upstream `#11110` for any overlap before opening |
| 10 | Surviving-player & active-team post-resolution priority (`give post-resolution priority to a surviving seat`, `preserve active-team priority after a representative leaves`, `retain the living active seat for priority`, `Keep reset priority prompts on the surviving recipient`) | ready | Cohesive multiplayer elimination / priority bundle |
| 11 | Mana announcement probes within enclosing announcement (`probe mana payments within their enclosing announcement`, `require filter probes to preserve the outer action boundary`, `Settle intrinsic mana probe frames through the completed-frame collector`) | work | Upstream `#11944` (`7c38619418`) superseded the `exact_mana_ability_successors` / `settle_exact_mana_ability_prompts` rewrite; verify only the remaining `CastOffer` / `ModeChoice` prompt transition in `exact_cast_payment_mana_successors` against `upstream/main` |
| 12 | `fix(engine): a land's costed "Add one mana of any color" activates when chosen` | evidence | Study Hall; upstream `#11896` (Overflowing Basin) merged `2026-12-15`: check whether it already covers this |

### Wave 3 (Remaining Rules & Parser queue + non-combo `phase-ai` policies)

#### Rules and parser

| Commit | Status | Before a PR |
|---|---|---|
| `fix(engine): don't re-stack a chain whose later target is already chosen` | ready | LOW: move the guard below the modal router; add the 10-MV case |
| `fix(parser): stop token keyword lists before relative clauses (Furygale Flocking)` | work | Parser cut in `token.rs` + runtime test only (`effects/mod.rs` hunk superseded by upstream `#11902`); verify word-boundary cut passes nom combinator audit |
| `feat(engine): parse "~ is every nonbasic land type" (Planar Nexus)` | work | Fold into one `AddAllLandTypes { scope }` variant and review sibling-variant audit |
| `feat(parser): command-zone cast counts for any player and any phrasing` + `engine: a card that says "it's been cast" counts that commander's casts, not its partner's` | ready | Send both together: the second adds `CountedCommander` to `QuantityRef::CommanderCastFromCommandZoneCount` (Myth Unbound, Opal Palace, Study Hall; CR 702.124d) with runtime tests. Needs a game protocol bump upstream |
| `fix(parser): "becomes a <creature type>" keeps the object's card types` | ready | |
| `fix(engine): "if that player / an opponent has more ... than you" reads the right players` | ready | Verify whether a protocol bump is required on current upstream |
| `fix(engine): a consumer that relays the chain set doesn't block its producer` | ready | |
| `fix(parser): "a creature card put into a graveyard this way" reads the moved cards` | work | One shared `"this way"` combinator instead of the fold-and-peel. Has a Necromantic Selection runtime test; binds Danse Macabre's singular die row (`#9920`), so check upstream's current refusal pin first |
| `fix(parser): an unreadable "for each" cost reduction is a gap, not a count of everything` | work | Reject a partly read remainder too; the `oracle_cost.rs` guard is unreachable |
| `fix(parser): "Turn it face up if it's face down. Then it deals damage" keeps its source` | work | Runtime test for face-up and face-down |
| `fix(engine): declined "up to one" targets leave "that creature" with no referent` | work | Cast-path test with zero targets |
| `fix(parser): "that spell's mana value" after "counter target spell" is the target` | work | Add `Token { count }` to the quantity visitor; runtime test |
| `fix(parser): "if it's a <type>" gates on the object the sentence names` | work | Drop the CR 109.2 citation in `assembly.rs`; runtime test |
| `fix(parser): counter placements on mixed-type lists and "among those cards"` | work | Clear the `"that's a"` guard only when that span was read |
| `fix(parser): "for each opponent who ..." population predicates` | work | Move the grammar out of frozen `oracle_quantity.rs`; drop CR 107.1; check every player anaphor |
| `fix(parser): "They're <types> in addition to ..." and returned-card type lines` | work | `#11738` addressed Grimoire of the Dead / Loam upstream; audit remaining Otherworldly Escort dies binding and Fallaji Wayfarer rider, and require a battlefield-to-graveyard trigger for the dies binding |
| `fix(parser): damage and life amounts from the event or the turn` | work | LOW: word-bound the recipient words; check Venerable Warsinger / Mask of the Schemer coverage on current upstream |
| `engine: attackers tap before the mana for an attack tax is made` | ready | CR 508.1f before CR 508.1i: an attacker can't tap itself for Propaganda, and one that stops being a creature while the tax is paid doesn't attack (CR 508.1k). `upstream/main` still taps at the end of the declaration (checked at `95813b2a20`) |
| `engine: auto-pay covers what a Signet's own cost took` | ready | CR 118.10 + CR 601.2g: the plan counts a Forest's mana toward the spell and then spends it on the Signet's `{1}`, so `{1}{W}{U}` from a Signet and two basics stops one short. Cut it from upstream's auto-tap: the fork's useful-mana bound (`#45`) and Ancient Tomb preference (`#47`) touch the same function |
| `engine: a Two-Headed Giant team blocks as one` | work | CR 805.10a + CR 805.10d: both teammates are asked for blocks against an attack on either, and their blockers of one attacker add up (the second declaration replaced the first). Each teammate still declares in turn: the second can add one creature to a menace block, but the first can't begin it with one, nor block with a lone creature that can't block alone; decide whether that belongs in the same PR |
| `engine: leaving at a combat prompt leaves the others their combat` | ready | CR 802.4 + CR 800.4a: a defending player who conceded at a tax on its blocks ended the declaration for the defending players after it, and one who conceded at an exert or enlist choice left its attack events to the next attacker, whose own attack triggers were lost. `elimination.rs` only |
| `fix(engine): grant protection and hexproof from a non-persisting chosen color` | evidence | Needs fresh review + failure-without-fix verification of its 8 integration tests on `upstream/main` |

#### Non-combo `phase-ai` policies

Each candidate below needs `cargo ai-gate` evidence on `upstream/main` before opening an upstream PR:

| Commit | Status | Before a PR |
|---|---|---|
| `perf(ai): cache a projection bail that the clock did not decide` | ready | `cargo ai-gate` |
| `fix(ai): classify named counters by the placing card's statics` | ready | `cargo ai-gate` |
| Man-land animation bundle (`fix(ai): animate a man-land only if it can and would attack or block`, `fix(ai): a man-land with a lasting payoff needs no combat ahead`, `fix(ai): read a man-land's animation duration as the resolver does`) | work | Size body from X only when P/T is `CostXPaid`; let crew and tap-cost animations through; check X-animation non-land mana sources (Lair of the Hydra + Sol Ring) and granted haste layer flush (`Mass Hysteria`) per PR #18 follow-ups; `cargo ai-gate` |
| `fix(ai): value "becomes a copy of target permanent" by what the copy gets` | ready | `cargo ai-gate` |
| `fix(ai): score free-for-all attacks as a whole against the defender's block` | work | Reuse `BlockStats`/`block_exchange` for gang blocks (indestructible, first strike); `cargo ai-gate` |
| `fix(ai): time board wipes by the leading opponent's board in a free-for-all` | work | Apply the sweeper's filters to the leader's count too; `cargo ai-gate` |

### Wave 4 (Benchmarked engine performance)

All four preserve behavior according to prior review. Each needs fresh benchmark numbers (`perf-baseline` / criterion / AI gate counters) on `upstream/main`:

| Commit | Status | Notes |
|---|---|---|
| `perf(engine): keep the off-battlefield static sources on the object store until it is next written` | evidence | Feeds `#10405`'s `off_zone_static_effect_source_candidates`; cache field is boxed to stay within `game_state_size.rs`'s ceiling |
| `perf(engine): skip the off-zone keyword query for objects no effect can give a companion` | evidence | Reads scope's `#10405` off-zone list; compose `collect_continuous_effects` from the part helpers |
| `perf(engine): share a scope's static-source gather when only the transients depend on context` | evidence | Reuses `#10405` scope walk and updates `upkeep_collection_scans_off_zone_static_sources_once_per_keyword_scope`; compose from part helpers |
| `perf(engine): build a trigger source's snapshot only when a trigger can read it` | evidence | Benchmarks on `upstream/main` |

---

## Blocked / Do-Not-Duplicate upstream items

- `fix(engine): "each creature deals damage to itself" damages each source` — **do not submit**: upstream `#11972` (merged `2026-12-16`) already implements this.
- `fix(engine): decide layer-4 dependency on the board (CR 613.8)` — **blocked (protected architecture)**: waiting on upstream issue `#10560` to receive the maintainer `accepted` label; still needs incremental-pass test and reduced per-pair state clones before submission.
- **Tracked upstream issues:** `#10560` (CR 613.8 layer-4 dependency), `#10563` (Creative Technique recast), `#10732` (Overgrowth bonus mana), `#10803` (draft common counts, addressed by open upstream PR `#11873`).

---

## Kept separate on `yama-phase` (excluded from upstream queue)

- **Combo Awareness Project** (stays on `yama-phase`, not pushed upstream):
  - `feat(ai): register the Thespian's Stage + Dark Depths combo line`
  - Combo catalog, certified line search, Tainted Pact proof & long-lap search, open card-name contract & sampling, combo rehearsal, tutor credit & matching, payoff projection/hold, combo protection timing, and combo-aware mulligans & dead-cast/self-sabotage discipline (PRs `#13`–`#17`, `#21`, `#23`–`#32`; `#31` & `#32` merged onto `main` and replayed onto `sync/upstream-20261210`).
- **Fork-only infrastructure**:
  - Stable Rust build (`fork: build on stable Rust`), `docs/YAMA.md`, `docs/UPSTREAM-QUEUE.md`, `fork:` parser rewrites, `fork:` free-for-all two-player attack scoring, hosted client (`PHASE_BASE_PATH`, `VITE_HOSTED_CARD_ART=1` art attribution & unmodified-illustration policy, `gameplay_preferences` reconnect envelope & un-card opt-in hydration), `sync-base/**` CI workflow trigger, and Yama perf baselines / acceptance docs.

---

## Merged upstream & dropped/reduced history

### Merged upstream PRs from Wave 1 (Dec 11)

- `#12027` — `fix(engine): energy counters are counters (CR 107.14) — Final Act/Suncleanser remove energy; Izzet Generatorium's paid-or-lost gate` (merged `2026-12-11`; also updates energy log wording to `"loses N energy"`, while Izzet Generatorium's first replacement line `"that many plus one {E} instead"` remains a separate pre-existing gap)
- `#12029` — `fix(engine): log a speed change as the player's speed` (merged `2026-12-11`)

### Merged upstream PRs from earlier waves (Nov 3–17)

- `#10561` — `fix(engine): bound sibling payment search applications`
- `#10564` — `fix(engine): finish a paused resolution when its card is cast again`
- `#10565` — `Do not start cast undo for a mana-ability reversal` (plus the Nov/Dec dead `CastUndoAction` add+delete pair)
- `#10566` — `fix(engine): retire suspended resolution when a game ends`
- `#10568` — `Fix tap and sacrifice payment for X-cost activations`
- `#10579` — `fix(parser): bind animation where-X quantity expressions`
- `#10583` — `fix(engine): account for full any-one-color mana output`
- `#10804` — `fix(draft): break equal suggestion-color scores deterministically`
- `#10811` — `Fix paused resolution cleanup after trusted match forfeits`

### Dropped/skipped & reduced in the 2026-12-10 sync (onto `79f0411376`)

- **Skipped:** `fix(engine): build the forge feature against the current types` (`Sac<N/...>`) — upstream issue `#9634` and PR `#12064` (merged `2026-12-11`) remove the dead `forge` feature.

- **Dropped/verified fixed upstream:** `fix(engine): tap a source before sacrificing it to its own activation` (Hashep Oasis non-X) — superseded by upstream `#10568` (`7674c4bda1`), confirmed passing on fresh `upstream/main` (`c719b8243b`). The fork commit and its test are still in the stack.
- **Reduced in reconciliation:** `fix(engine): probe mana payments within their enclosing announcement` + `Settle intrinsic mana probe frames through the completed-frame collector` — `exact_mana_ability_successors` and `settle_exact_mana_ability_prompts` were superseded by upstream `#11944` (`7c38619418`), keeping only `exact_cast_payment_mana_successors`'s transition from `CastOffer` / `ModeChoice` prompts on the witness clone.
- **Dropped:** `perf(engine): build the sorted card-name list once per database and share it` — superseded by upstream `#11980` (`bdad105ccc`, `CardDatabase::card_names()` returning `Arc<[String]>`). Remaining fork callers were updated to `card_names()`.
- **Dropped:** `fork: keep two legacy-compat tripwires open through v0.141` — superseded by upstream `#11831` (`f55f627721`).
- **Dropped:** Dead `CastUndoAction` add+delete no-op commit pair — already merged upstream as `#10565`.
- **Reduced:** `fix(parser): stop token keyword lists before relative clauses (Furygale Flocking)` — dropped its `crates/engine/src/game/effects/mod.rs` hunk (superseded by upstream `#11902`, `fb00a5f6b0`'s repeated-creation referent union); retained `token.rs` relative-clause cut and integration test.
- **Fork-dropped note:** `fix(ai): no two-player race chumps with two or more opponents left` was deliberately dropped inside the fork (`ca937dd1e4`, `drop the chump guard`).

### Earlier sync drops (2026-10-30 & 2026-12-05)

- **2026-12-05 (PR `#18`, onto `v0.141.0` `064a520817`):** upstream absorbed `#10583` (any-one-color mana), `#10009` (`creatures can't attack Jaces` and `"they may pay"`), `#10016` (`<permanents> can't have <kind> counters put on them`), `#9546` (`"enters with a counter for each ..."`), `#10864` (`"if you're the monarch"`), `#10954` & `#11032` (LLM option labels & trigger order), `#11461` (`ExileWithEnergyCost` / Amped Raptor), `#11016` & `#11056` (LLM keyword/counter/commander rendering reductions), `#11795` (shared WASM build script), and `#11345`/`#11346`/`#11365`/`#11388` (forge module updates except sacrifice count).
- **2026-10-30 (`archive/pre-sync-20261030`):** upstream `#9920` (`fac93d0`, `publish_completed_sacrifice_clause_set`) absorbed `fix(engine): a per-player sacrifice publishes what it sacrificed`, and upstream `#10417` (`6102571`, `ai_support::structurally_valid_prompt_answer`) absorbed `perf(ai): reuse the engine's named-choice validity proof in the planner's legality gate`.
