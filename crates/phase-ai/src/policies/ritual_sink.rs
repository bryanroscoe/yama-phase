//! Ritual-with-no-sink veto (fixed-output ritual class).
//!
//! Report (Discord thread 1544203436172648468): the AI casts a ritual that adds
//! {B}{B}{B} at the opponent's end step with nothing to spend the mana on. CR 106.4 — each
//! player's mana pool empties at the end of each step and phase — so the three
//! black mana are lost and the card is spent for nothing.
//!
//! Mechanism. A ritual that adds {B}{B}{B} parses as an instant whose spell chain is
//! `Effect::Mana { produced: Fixed [B,B,B] }`, which
//! `features::mana_ramp::is_ritual_parts` classifies as a ritual (CR 605.5b: a
//! spell is never a mana ability). Every arm of `ramp_timing` that sees that
//! shape reasons about *whether* to ramp — on-curve, or unreachable threats in
//! hand — and never about whether the produced mana has a sink in this window;
//! `self_cost` prices `Effect::Mana` as a non-trivial payoff. So nothing
//! foreclosed the cast.
//!
//! Why a separate policy rather than an arm of `ramp_timing`. That policy's
//! `activation` opts out below a deck ramp-commitment floor and after turn 4.
//! The waste this veto describes is a property of the *window*, not of the
//! deck's ramp profile or the turn number, so it must not inherit those gates.
//!
//! Why `Reject` and not a penalty. Under the softmax a graduated penalty is a
//! rate: a candidate that is strictly value-negative would still be sampled at
//! some frequency. Only `Reject` (mapped to `NEG_INFINITY` by
//! `PolicyRegistry::score`) is a bound.
//!
//! The veto is deliberately biased toward standing down, because it is
//! categorical:
//!
//! * The reach estimate first counts *sources* — `zone_eval::available_mana`
//!   is a count of untapped mana sources plus pool, one mana each. A source
//!   that makes more (a land that taps for {C}{C}) leaves that count short,
//!   so before a veto stands the assessment is asked again with
//!   `reach::mana_capacity`, the engine's affordability sweep of what every
//!   source really makes. Only a veto is re-asked: that pass can turn a veto
//!   into a keep, never a keep into a veto, and a `Needed` from it both lifts
//!   this veto and lets `RampTimingPolicy` award its burst-mana bonus, which
//!   reads the same assessment. A capacity that over-states (a sacrifice
//!   source, mana that can be spent only on some things) can only stand the
//!   veto down. The first pass consults the same capacity before a set
//!   costing more than the count keeps the ritual: a set the sources may
//!   make is auto-pay probed rather than taken as beyond them. A ritual
//!   whose `Effect::Mana` carries non-empty `restrictions` ("spend this
//!   mana only on…") is counted toward reach as though it were free. Each over-count is the safe direction.
//! * A ritual whose output is not a fixed colour list — a second half scaled
//!   by cards in graveyards, any `AnyOneColor`/`Colorless` quantity
//!   expression — is never vetoed at all, because its output is not knowable
//!   card-locally.
//! * Colour is checked only when paying for the ritual can use up every mana
//!   source the reach counts (`available_mana <=` effective casting cost from
//!   `display_spell_cost`, CR 601.2f): the mana left is then the ritual's own
//!   fixed output plus anything floating, so a follow-up's coloured pips must
//!   come out of it ({B}{B}{B} does not cast a {U}{U} spell).
//!   With a source to spare, that source might make the missing colour, so the
//!   check stays count-only. The pip match is card-local
//!   (`ManaSupply::covers_pips`), never a payment solve.
//! * A temporary mana-ability grant ("Until end of turn, lands you control
//!   gain 'Sacrifice this land: Add {B}.'") is a ritual whose
//!   output is one activation per permanent it grants to. It is recognised
//!   card-locally (`temporary_mana_grant_parts`) before one battlefield walk
//!   counts those permanents, and then faces the same sink question.
//! * A ritual-class spell that also does something besides adding mana (it
//!   searches, draws, deals damage), in any branch or mode
//!   (`spell_only_adds_mana`), is cast for that too: it is never vetoed, and
//!   is a sink like any other card.
//! * Another pure ritual or grant the AI may cast, from any zone, is not
//!   counted as a sink: chaining rituals only defers the same question, so it
//!   must not be the thing that answers it. Its mana may still add to what
//!   this ritual reaches: once the sinks alone veto the ritual, the other
//!   fixed-output rituals and cards exiled from hand for mana are chained
//!   beside it, cheapest first, each paid out of the reach before it and,
//!   when only burst mana is left, out of that mana by colour, with the
//!   chained cards no sinks (`assess_chained_bursts`). A burst that spends
//!   the last source by count may be paid from the floating mana instead, so
//!   the colours the untapped sources make are then counted beside it. A card exiled from
//!   hand for mana may be left out of the chain to be cast instead. One whose
//!   output the card doesn't fix keeps the ritual unassessed while something
//!   else is live.
//! * The ritual, and the cheapest four castable other fixed-output rituals,
//!   chosen before any is chained, may be cast again once they resolve, and
//!   each recast is burst mana chained after its card's cast, never a sink
//!   (`burst_recasts`): from the graveyard with flashback, harmonize or
//!   jump-start, with escape once for each payment its graveyard makes, with
//!   retrace once for each land card in hand, and from hand after buyback as
//!   often as that is paid (CR 608.2n, CR 702.27a). A permission to cast a
//!   card from the graveyard that is no keyword of its own recasts one card
//!   at most, the one it nets the most more for. A card cast now from its
//!   graveyard is taken to be cast by escape or retrace when either can pay
//!   for that cast, and recast after by any way but a permission, or,
//!   otherwise, not at all, and a
//!   replacement that applies as it would be put into the graveyard
//!   ("exile it instead") leaves it none from there. The way that nets the
//!   most is taken, at most eight recasts per card (nine casts counting the
//!   first); one that nets mana past that, or that the state once the ritual
//!   resolves is not known for, keeps the ritual unassessed while something
//!   else is live.
//! * A payment the stack may still ask the AI for as it resolves (a counter
//!   that taxes its target's controller, ward, a tax or upkeep trigger, a
//!   cost paid during resolution) can take the ritual's mana, so no veto
//!   stands while one is there (`stack_may_charge_mana`).
//! * Spell sinks are every card the engine says the AI may cast (CR 601.3,
//!   `spell_objects_available_to_cast`): its hand, its graveyard (flashback,
//!   escape, a cast permission), exile (an impulse draw, a plotted or foretold
//!   card), and the top of its library. A card outside its hand is priced at
//!   what the engine charges from where it is, never at its printed cost.
//! * A commander in the command zone is a sink like a hand card: CR 903.8 lets
//!   it be cast from there for its cost plus the tax, so the ordinary
//!   Commander line of ritualing into the commander is not vetoed.
//! * A mana-costed activated ability on our own board is a sink too — the
//!   ritual buys an activation (an X sink, an equip, a counter put on for
//!   each activation) rather than a card. So is one of another player's
//!   permanent whose text lets the AI activate it (CR 602.2), and one the
//!   engine lets the AI activate
//!   from a card in its hand, a graveyard or exile (cycling, a graveyard
//!   return), and a card off the battlefield is one sink however it is cast
//!   or activated. Mana abilities are never sinks (CR 605.1a: they make
//!   mana, they do not spend it), sorcery-speed activations count only
//!   in our own main phase unless a static lets them be activated as an
//!   instant, a `{T}` one only on an untapped permanent (CR 107.5), a `{Q}`
//!   one only on a tapped one (CR 107.6), and neither on a summoning-sick
//!   creature (CR 302.6). The board's grants are taken to apply to the AI's
//!   own permanents; another player's are read as the engine reads them, and
//!   the AI can't sacrifice one for a cost (CR 701.21a). A `{T}` ability
//!   needs the ritual too when an
//!   untapper the AI may use, an ability or a spell, lets it be activated
//!   again, or at all on a tapped permanent, for more than the sources pay
//!   and no more than the ritual reaches, alone or beside other offered
//!   sinks it doesn't spend, or, with an {X}, at all on a tapped one (CR
//!   701.26b, `untaps_need_the_ritual`).
//! * A special action that costs mana is a sink too (CR 116.2): turning a
//!   face-down permanent face up for its morph, megamorph or disguise cost or
//!   a manifested creature card's mana cost, and foretelling a card from hand
//!   for {2} in our own turn. So is ninjutsu, an activated ability of a card
//!   in hand (CR 702.49a) that the engine offers as an action of its own,
//!   while an unblocked attacker can be returned. The engine offers each only
//!   when it is payable. Where the engine alone reads what an action costs or
//!   whether it is legal, the ritual is kept unassessed rather than vetoed:
//!   unlocking a Room's door and rolling the planar die again, priced only as
//!   they are taken; putting a companion into hand, a fixed {3} (CR 116.2g)
//!   whose legality the engine keeps to itself; plotting from the top of the
//!   library; paying to end an effect (CR 116.2c); and casting the copy of a
//!   prepared permanent's prepare spell (CR 722.3c), a cast at that spell's
//!   own timing. So does a disguise cost that varies, or a static that
//!   changes what turning face up or foretelling costs.
//! * An alternative casting method or alternate spell face on a castable card
//!   (Morph/Disguise `{3}`, Prototype, Evoke, Adventure, Split)
//!   that spends positive mana, fits reach and colours, and is legal in the
//!   current timing window is a sink too (CR 601.2b, CR 708.4, CR 715.3a).
//!   A card is one sink however it is cast: an alternative the AI cannot pay
//!   yet stands for the card even when its normal cast is offered, and
//!   alternatives and surcharged casts it can pay are extra prices a set may
//!   take the card at.
//! * A spell is priced with the mana its cast may add (CR 601.2f): what every
//!   cast adds (Spree's cheapest legal mode), and each other way of paying
//!   its mode costs, entwine, escalate, kicker, offspring or splice costs.
//!   One paid any number of times (multikicker, squad, replicate) takes any
//!   amount of mana.
//! * A card in hand is also priced cast and then cast again this phase:
//!   from the graveyard it goes to as it resolves (flashback, harmonize,
//!   escape, jump-start, retrace, an aftermath half), back from hand after
//!   buyback, or as its creature from exile after its Adventure (CR 608.2n,
//!   CR 715.3d). Each such total is one more price of the card.
//! * Storm/prowess payoffs on our own board (a trigger on each spell cast,
//!   magecraft, prowess) make the cast itself the payoff, independent of what
//!   the mana buys. That is the last stand-down. One the AI controls off the
//!   battlefield, an emblem (CR 114.4), a trigger stated to function in the
//!   command zone (CR 113.6b), or a delayed trigger left by a spell
//!   (CR 603.7a) that casting the ritual triggers, keeps it at once; a
//!   commander in the command zone whose triggers function only on the
//!   battlefield is no payoff there. A delayed trigger that
//!   copies the spell cast (CR 707.10) copies the ritual too, whoever
//!   controls it, so its mana is not known: no veto stands while something
//!   else the AI may cast or activate is live. One of the AI's that also does
//!   something else pays off the cast all the same. A ritual with
//!   storm cast after another spell this turn is copied for it (CR 702.40a),
//!   so its output is not known either, and one with cascade casts another
//!   card (CR 702.85a), so it is no pure ritual.
//!
//! A sink must also *need* the ritual. When every sink in the window is one the
//! engine already offers as a legal action — castable with the mana the AI has
//! — and together they cost no more than that mana, the ritual's output
//! empties unspent just the same (CR 106.4), so the cast is vetoed as
//! `ritual_sink_unneeded`. The ritual is needed for a storm spell (CR 702.40a:
//! the ritual's own cast is one more copy), for an open-ended sink (an {X}
//! cost the AI pays), for an activation whose effect adds up when repeated —
//! counters, damage, cards, tokens, power and toughness, not an equip, an
//! animation, or a keyword grant — or for an equip or other attach whose
//! moves pay off (CR 701.3a): one per creature it may move to when it kills
//! or arms what it equips (CR 704.5f) or triggers on it, and any number when
//! a permanent of the AI's triggers on becoming a target or on an
//! attachment, or as often as such a trigger may each turn (CR 603.2) —
//! when the ritual buys one more activation
//! than the sources and its non-mana costs (life, energy, counters, cards
//! to discard, permanents to sacrifice; never a {T} or the source itself)
//! allow — no limit when the activation or a trigger of the AI's gives the
//! resource back, as often as hand and library allow a discard it draws
//! for — for a sink not offered now, for a set of sinks that costs more
//! than the AI has but no more than the ritual brings it to, and for two or
//! more sinks the sources cannot pay together but the ritual's output can
//! (by colour, or beyond what the sources make). Sinks in a set share the
//! AI's graveyard: delve cards' generic mana is paid from one count of its
//! cards (CR 702.66a), and a set where one sink exiles cards from there
//! beside another that exiles or counts them keeps the ritual. A spell
//! with nothing to answer now (a counter with no opposing spell, a combat trick
//! outside an attack, colour hate with no target of that colour) and a card
//! held for a combo line are not sinks that make a multi-spell turn. A combat
//! trick does have an attack to answer when a sorcery-speed ritual is cast in
//! the AI's own precombat main phase and a creature that can attack survives
//! its sacrifice costs: that mana empties before combat (CR 106.4), so the
//! trick is cast with it then, when a targeted trick must be able to target
//! one of those creatures (CR 601.2c).
//!
//! Perf: the card-local class check (`is_ritual_parts` with
//! `fixed_mana_output`, or `temporary_mana_grant_parts`) runs first and exits
//! every non-ritual `CastSpell` candidate before any state read beyond the
//! candidate's own object. The scan gate (`too_large_to_scan_per_offer`: out
//! of time, more than 256 permanents, 256 transient continuous effects, 1024
//! objects or 256 objects on the stack, or more than 256 offers) follows at
//! once and leaves the ritual kept, before its effective cascade and storm
//! keywords, `granted_mana_output`, `available_mana`, `display_spell_cost`,
//! `combat_trick_window`, `mana_capacity` and `assess_sinks` read anything.
//! Past it, the command zone and the delayed triggers, at most 128 each or
//! the ritual is kept, are read once for cast payoffs, each delayed trigger's
//! instructions at most 64 deep. Then a ritual pays for `available_mana`
//! (one battlefield count), then the engine's list of cards the AI may cast
//! (`spell_objects_available_to_cast`: hand, graveyard, exile, library top),
//! a command-zone scan (a handful of objects), one battlefield walk for
//! activation sinks, and a look at no more than 256 cards off the
//! battlefield for activated abilities there, or the ritual is kept;
//! the cast-payoff walk runs only when no sink needs the ritual. The
//! `mana_capacity` sweep runs when the colour check needs it, when a set costs
//! more than the count, or before a veto, at most once per assessment, and a
//! second sink pass follows only when it finds more mana than the count. The
//! combat-window walk (`get_valid_attacker_ids`) runs at most once, only for
//! a sorcery-speed ritual in the AI's own precombat main phase, and only once
//! a spell sink cast at instant speed is judged in that window. Auto-pay
//! probes run in
//! `spell_sink` for a card's own cost only when the engine lists an
//! alternative for it, and once per fitting alternative and kicked cost; in
//! `sink_offered_now` once for an alternative or kicked sink; once for a
//! repeatable activation whose sources make enough by count; and for sets
//! only when two or more sinks are each offered, at most 16 over at most 8
//! prices (`SUBSET_PROBE_PRICES`), a set's second probe (with the ritual's
//! output, on a state clone) only when the sources cannot pay it; a set
//! search that cannot finish keeps the ritual.
//! `find_legal_targets` runs for a live sink only when an opponent controls a
//! permanent with mana ward, once per target slot of the sink, each target
//! looked up by identity. Every auto-pay probe draws on one budget of 64 per
//! assessment (`MAX_AUTO_PAY_PROBES`); running out, or out of time, leaves
//! the ritual kept. Pricing a surcharge or a follow-up cast under a cost
//! reduction or floor copies the state once per card, when first needed,
//! from the same eight copies that tell alternative casts apart; a
//! follow-up is priced on that copy with the card moved where the first
//! cast puts it (its graveyard, or exile after an Adventure) and that cast
//! counted as made. A card whose cost can change once the ritual has
//! resolved (a cost that varies with the game, delve, surge), or an escape
//! card in the graveyard, is read on one more copy, made once per
//! assessment from the same eight: the ritual in its owner's graveyard and
//! its cast counted. With none left the card takes any amount of mana, and
//! so does a follow-up cast while a one-shot reduction or next-spell
//! modifier that names some spells is pending for the AI: the ritual is
//! kept.
//!
//! Only once every pass so far vetoes: the bursts besides the ritual cost one
//! look at the castable list and one at the hand, the recasts the state once
//! the ritual resolves, one more copy for the other rituals, a look at the
//! replacements of every object for each of at most five cards and, without
//! a keyword to recast it, the castable list on that state; the chained
//! passes reuse
//! the same `RitualCast`, so its caches, eight state copies and 64 probes
//! cover every pass, the chain is redrawn at most four more times to leave
//! out a card exiled from hand, and all of that runs again at most once with
//! what the sources really make. Each chained pass reads the castable list,
//! the cards castable once the ritual resolves and the same 256 cards off
//! the battlefield again, so one assessment runs those scans at most about
//! twelve times; each pass also walks the AI's permanents and hand for
//! special actions, whose cost changes are read from the battlefield's
//! statics once per assessment, and a chain that spends the last source by
//! count walks the AI's permanents, at most 128, for their colours. The
//! live-sink check behind an unknown burst reads the castable list, the AI's
//! permanents, the same 256 cards off the battlefield and the special
//! actions, and so does a delayed copy of the ritual before a veto. A veto then
//! reads the AI's permanents and the transient continuous effects the gate
//! bounds for a special action it can't price, and then the stack, at most 256 entries and 64
//! instructions an entry.

use engine::game::ability_utils::{
    generate_modal_index_sequences, modal_choice_for_player, modal_spell_mode_abilities,
    spell_modal_unavailable_modes,
};
use engine::game::casting::{
    activated_ability_definitions, activation_cost_before_target_selection,
    activation_source_and_activator_are_structurally_eligible,
    can_pay_ability_mana_cost_after_auto_tap_excluding, can_pay_cost_after_auto_tap,
    display_alternative_spell_casts, display_spell_cost, find_eligible_sacrifice_targets,
    object_permits_non_controller_activation, spell_objects_available_to_cast,
    DisplayAlternativeSpellCast,
};
use engine::game::combat::{get_valid_attacker_ids, has_summoning_sickness};
use engine::game::commander::commander_tax;
use engine::game::effects::draw::can_draw_at_least_one;
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::functioning_abilities::{
    battlefield_active_statics, game_active_statics, trigger_opts_in_to_command_zone,
};
use engine::game::game_object::{BackFaceData, GameObject};
use engine::game::keywords::{
    effective_disturb_cost, effective_escape_data, effective_flashback_cost,
    effective_foretell_cost, effective_harmonize_cost, effective_keyword_instances, has_flash,
    ninjutsu_family_activatable_sources, ninjutsu_timing_ok, object_has_effective_keyword_kind,
    returnable_creatures_for_variant,
};
use engine::game::mana_abilities::is_mana_ability;
use engine::game::planechase::planar_die_roll_cost;
use engine::game::players;
use engine::game::replacement::{find_applicable_replacements, replacement_registry};
use engine::game::restrictions::{ability_confined_to_sorcery_timing, ability_usage_key};
use engine::game::room::eligible_doors;
use engine::game::static_abilities::{
    check_static_ability, player_mana_spend_permission_for_spell_object,
    prohibition_scope_matches_player_anchored, StaticCheckContext,
};
use engine::game::targeting::find_legal_targets;
use engine::game::turn_control::turn_decision_maker;
use engine::types::ability::{
    cost_has_component, extract_target_filter_from_effect, is_variable_remove_counter_cost_count,
    AbilityCost, AbilityDefinition, AbilityKind, AbilityTag, ActivationRestriction, AdditionalCost,
    CastingPermission, ContinuousModification, ControllerRef, CostCategory,
    DelayedTriggerCondition, DigSource, DoorLockOp, Duration, Effect, FilterProp, LibraryPosition,
    ManaProduction, ManaSpendPermission, ModalChoice, PlayerFilter, PlayerRelation,
    PreventionAmount, PtValue, QuantityExpr, QuantityRef, ReplacementPlayerScope, ResolvedAbility,
    SacrificeCost, SacrificeRequirement, SpellContext, StackAbilityKind, StaticDefinition,
    TapCreaturesRequirement, TapStateChange, TargetChoiceTiming, TargetFilter, TargetRef,
    TriggerConstraint, TriggerDefinition, TriggerDefinitionRef, TriggerLimitSpend,
    EXILE_COST_ANY_NUMBER, EXILE_COST_X,
};
use engine::types::actions::GameAction;
use engine::types::card::LayoutKind;
use engine::types::card_type::{CardType, CoreType};
use engine::types::counter::CounterMatch;
use engine::types::game_state::{GameState, SpellCastRecord};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::{
    BestowCost, BlitzCost, BuybackCost, DisguiseCost, EvokeCost, FlashbackCost, Keyword,
    KeywordKind, MorphCost, ReplicateCost, WardCost,
};
use engine::types::mana::{
    ManaColor, ManaCost, ManaCostShard, ManaExpiry, ManaType, ManaTypeSet, ManaUnit, SpecialAction,
};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::proposed_event::ProposedEvent;
use engine::types::replacements::ReplacementEvent;
use engine::types::statics::{CastFrequency, CostModifyMode, CostReductionReach, StaticMode};
use engine::types::triggers::TriggerMode;
use engine::types::zones::Zone;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use super::chalice_avoidance::spell_can_be_countered;
use super::context::PolicyContext;
use super::effect_timing::{reactive_face_is_idle, CombatTrickWindow};
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use crate::ability_chain::{
    collect_chain_effects, collect_scoped_effects, collect_scoped_nodes, AbilityScope,
};
use crate::cast_facts::is_cast_family_action;
use crate::features::mana_ramp::{is_hand_exile_mana_ability, is_ritual_parts};
use crate::features::spellslinger_prowess::is_cast_payoff_parts;
use crate::features::DeckFeatures;
use crate::tactical_gate::object_pays_off_casts;
use crate::zone_eval::available_mana;

pub struct RitualSinkPolicy;

impl TacticalPolicy for RitualSinkPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::RitualSink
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
        // Any deck can hold a ritual, and the waste this vetoes is a property of
        // the window rather than of the deck's ramp commitment or the turn
        // number. `verdict` short-circuits on a card-local class check.
        // activation-constant: ritual-cast window check, deck-independent.
        Some(1.0)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        let neutral = |kind: &'static str| PolicyVerdict::neutral(PolicyReason::new(kind));
        match assess_ritual_cast(ctx) {
            RitualAssessment::NotRitual => neutral("ritual_sink_na"),
            RitualAssessment::OutputUnknown => neutral("ritual_sink_output_unknown"),
            RitualAssessment::Unassessed => neutral("ritual_sink_unassessed"),
            RitualAssessment::Needed(kind) => neutral(kind),
            // CR 106.4: the mana empties at the end of this step or phase, so a
            // ritual with nothing to spend it on burns a card for nothing.
            RitualAssessment::NoSink { reach } => PolicyVerdict::reject(
                PolicyReason::new("ritual_no_sink").with_fact("reach", reach as i64),
            ),
            // CR 106.4: every sink is already castable without it, so the
            // ritual's mana empties unspent just the same.
            RitualAssessment::Unneeded { reach } => PolicyVerdict::reject(
                PolicyReason::new("ritual_sink_unneeded").with_fact("reach", reach as i64),
            ),
        }
    }
}

/// What casting a ritual-class spell would buy in this window.
pub(super) enum RitualAssessment {
    /// Not a fixed-output ritual or temporary mana-ability grant.
    NotRitual,
    /// A ritual whose output is not knowable card-locally.
    OutputUnknown,
    /// Nothing in this window could spend the mana.
    NoSink { reach: u32 },
    /// Every sink in this window is already castable without the ritual.
    Unneeded { reach: u32 },
    /// A sink needs the ritual's mana, or the cast itself pays off; the reason
    /// kind of the first such sink.
    Needed(&'static str),
    /// Too much to weigh within the assessment's bounds, so the ritual is
    /// kept without a verdict.
    Unassessed,
}

/// Assess the ritual cast `ctx.candidate` proposes ([`RitualAssessment`]).
pub(super) fn assess_ritual_cast(ctx: &PolicyContext<'_>) -> RitualAssessment {
    // Only the plain hard-cast path. The alternative-cost family
    // (`CastSpellForFree`, `CastSpellAsMadness`, `CastSpellAsMiracle`, …)
    // is left neutral: those windows are not the reported one and each
    // carries its own reason to cast now that this policy does not model.
    let GameAction::CastSpell { object_id, .. } = &ctx.candidate.action else {
        return RitualAssessment::NotRitual;
    };
    let Some(ritual) = ctx.state.objects.get(object_id) else {
        return RitualAssessment::NotRitual;
    };

    // 1–2. Card-local class check, before anything that reads the board. A
    //      ritual's output is its fixed colour list; a temporary mana-ability
    //      grant is recognised card-locally and counts the permanents it
    //      grants to only past the scan gate. A non-fixed producer is not
    //      knowable here.
    enum Class<'a> {
        Fixed(ManaSupply),
        Grant(Vec<TemporaryManaGrant<'a>>),
    }
    let class = if is_ritual_parts(&ritual.card_types.core_types, &ritual.abilities) {
        // A spell that also searches, draws or deals damage is cast for
        // that too, whatever its mana buys.
        if !spell_only_adds_mana(ritual) {
            return RitualAssessment::NotRitual;
        }
        match fixed_mana_output(&ritual.abilities) {
            Some(colors) if colors.total() > 0 => Class::Fixed(colors),
            _ => return RitualAssessment::OutputUnknown,
        }
    } else if let Some(grants) = temporary_mana_grant_parts(ritual) {
        Class::Grant(grants)
    } else {
        return RitualAssessment::NotRitual;
    };
    // Out of time, a state too large to scan, or more cast and activation
    // offers than one assessment weighs: the ritual is kept before anything
    // reads the board, its own effective keywords included, which sort the
    // continuous effects that may grant them (CR 613.8).
    if too_large_to_scan_per_offer(ctx) {
        return RitualAssessment::Unassessed;
    }
    // CR 702.85a: cascade casts another card for the ritual's cast.
    if object_has_effective_keyword_kind(ctx.state, ritual.id, KeywordKind::Cascade) {
        return RitualAssessment::NotRitual;
    }
    // CR 702.40a: storm copies it once for each spell cast before it this
    // turn, each copy adding its mana too.
    if ctx.state.spells_cast_this_turn > 0
        && effective_keyword_instances(ctx.state, ritual.id, KeywordKind::Unknown)
            .iter()
            .any(|keyword| matches!(keyword, Keyword::Storm))
    {
        return RitualAssessment::OutputUnknown;
    }
    // CR 114.4 + CR 603.7a: a cast payoff of the AI's off the battlefield
    // pays off the ritual's cast itself.
    let Some(off_board_payoffs) = off_battlefield_cast_payoffs(ctx, ritual) else {
        return RitualAssessment::Unassessed;
    };
    if off_board_payoffs.pays_off {
        return RitualAssessment::Needed("ritual_sink_cast_payoff");
    }
    let output = match class {
        Class::Fixed(colors) => colors,
        Class::Grant(grants) => granted_mana_output(ctx, ritual.id, &grants),
    };
    if output.total() == 0 {
        return RitualAssessment::OutputUnknown;
    }
    // CR 106.4 + CR 500.5: mana that outlasts this step may be spent in a
    // later one, which no sink in this window answers for.
    if ritual_mana_outlasts_the_step(ctx, ritual, &output) {
        return RitualAssessment::Unassessed;
    }

    // 3. What the pool can reach once the ritual has been paid for and has
    //    resolved, using the engine's cost-modification authority
    //    (`display_spell_cost`, CR 601.2f) so cost reductions set both
    //    remaining reach and whether payment exhausts every counted source.
    //    `saturating_sub` handles `available_mana` counting sources rather
    //    than solving payment, so it can read below the ritual's cost when
    //    the cast is nonetheless legal.
    let available = available_mana(ctx.state, ctx.ai_player);
    let ritual = RitualCast::new(ritual.id, spell_cost_now(ctx, ritual), output);

    // 3b. Colour. When paying for the ritual can use up every mana source
    //     the AI counts, the only mana left afterwards is what the ritual
    //     adds plus what was already floating, so a follow-up's coloured
    //     pips must come out of that (CR 106.4 + CR 601.2h): {B}{B}{B} does
    //     not cast a {U} spell. With a source to spare the
    //     check stays count-only, the stand-down direction. So does it when
    //     a source yields more than `available_mana`'s one per source
    //     (`mana_capacity` reads every source's real yield): a land that taps
    //     for {U}{B} pays the ritual's {B} and still leaves {U}. That sweep runs here
    //     only once the count alone leaves nothing spare, and its answer is
    //     kept (`RitualCast::capacity`) for the set check and step 7.
    let colors = only_bursts_left(ctx, &ritual, available);
    let by_count = assess_sinks(ctx, &ritual, available, colors.as_ref());
    if !by_count.vetoes() {
        return by_count;
    }
    // 7. A source that makes more than one mana (a land that taps for
    //    {C}{C}) leaves the count short. Before vetoing, ask again with what
    //    the sources really make (`mana_capacity`, the engine's
    //    affordability sweep). Only a veto is re-asked, so this pass can
    //    turn a veto into a keep and never a keep into a veto; a capacity
    //    that over-states can only stand the veto down. A `Needed` from this
    //    pass both lifts this policy's veto and lets `RampTimingPolicy` award
    //    its burst-mana bonus, which reads the same assessment. A source to
    //    spare beyond the count also leaves mana after the ritual's own
    //    cost, so colour stays count-only (step 3b).
    let capacity = ritual.capacity(ctx);
    let vetoed = if capacity <= available {
        by_count
    } else {
        let by_capacity = assess_sinks(ctx, &ritual, capacity, None);
        if !by_capacity.vetoes() {
            return by_capacity;
        }
        by_capacity
    };
    // 8. Another ritual, or a card exiled from hand for mana, may be cast
    //    beside this one and buy what neither buys alone, and so may the
    //    ritual and those rituals cast again once they have resolved: first
    //    with the sources by count, then, like step 7, with what they really
    //    make.
    let bursts = other_burst_mana(ctx, &ritual);
    let mut assessed = assess_chained_bursts(ctx, &ritual, &bursts, available, vetoed);
    if assessed.vetoes() && capacity > available {
        assessed = assess_chained_bursts(ctx, &ritual, &bursts, capacity, assessed);
    }
    if !assessed.vetoes() {
        return assessed;
    }
    // 9. CR 116.2: a special action whose mana cost the engine reads only as
    //    it is paid may spend the ritual's mana. CR 707.10: a delayed trigger
    //    that copies the ritual adds mana no pass counted, which may buy
    //    whatever else is live.
    if unpriced_special_action_may_be_taken(ctx)
        || (off_board_payoffs.copies && live_non_producer(ctx, &ritual))
    {
        return RitualAssessment::Unassessed;
    }
    // 10. CR 117.1a + CR 608.2g + CR 118.12a: a payment the stack may still
    //    ask the AI for as it resolves ("counter it unless its controller
    //    pays {3}", ward, a cost paid during resolution) can be paid with the
    //    ritual's mana, cast in response, before it empties.
    match stack_may_charge_mana(ctx) {
        Some(false) => assessed,
        Some(true) | None => RitualAssessment::Unassessed,
    }
}

impl RitualAssessment {
    /// Whether this assessment rejects the ritual.
    fn vetoes(&self) -> bool {
        matches!(self, Self::NoSink { .. } | Self::Unneeded { .. })
    }
}

/// Step 3b of [`assess_ritual_cast`]: when paying for `ritual` can use up
/// every mana source the AI counts in `available`, the mana left is only
/// what it adds plus what was already floating (CR 106.4 + CR 601.2h).
fn only_bursts_left(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    available: u32,
) -> Option<ManaSupply> {
    (available <= ritual.cost.mana_value() && ritual.capacity(ctx) <= available).then(|| {
        let mut supply = ritual.output;
        supply.add_pool(ctx.state, ctx.ai_player);
        supply
    })
}

/// The most instructions of one stack entry [`stack_may_charge_mana`] reads.
const MAX_STACK_ENTRY_NODES: usize = 64;

/// CR 118.12a + CR 608.2g: whether something on the stack may, as it
/// resolves, ask the AI to pay mana: an "unless [a player] pays" cost or a
/// cost paid during resolution whose payer may be the AI
/// ([`payer_may_be_the_ai`]). Each entry's instructions are read through its
/// sub-abilities and "otherwise" branches. `None` when there are more than
/// [`MAX_STACK_SCAN`] entries; an entry with more than
/// [`MAX_STACK_ENTRY_NODES`] instructions is taken to ask.
fn stack_may_charge_mana(ctx: &PolicyContext<'_>) -> Option<bool> {
    if ctx.state.stack.len() > MAX_STACK_SCAN {
        return None;
    }
    Some(
        ctx.state
            .stack
            .iter()
            .filter_map(|entry| entry.ability())
            .any(|ability| instructions_may_charge_mana(ctx, ability)),
    )
}

/// [`stack_may_charge_mana`] for one stack entry's `root` instruction and
/// those after it. A later instruction reads its parent's targets too.
fn instructions_may_charge_mana(ctx: &PolicyContext<'_>, root: &ResolvedAbility) -> bool {
    let mut pending: Vec<(&ResolvedAbility, &[TargetRef])> = vec![(root, &[])];
    let mut read = 0;
    while let Some((node, parent_targets)) = pending.pop() {
        read += 1;
        if read > MAX_STACK_ENTRY_NODES {
            return true;
        }
        let targets = [node.targets.as_slice(), parent_targets];
        // CR 118.12a: the unless-payer's `Controller` is the active player,
        // as the engine resolves it.
        let unless_asks = node.unless_pay.as_ref().is_some_and(|unless| {
            cost_spends_mana(&unless.cost)
                && payer_may_be_the_ai(
                    ctx,
                    &unless.payer,
                    ctx.state.active_player,
                    node.controller,
                    &targets,
                )
        });
        // CR 608.2c: a cost paid during resolution is its controller's
        // unless it names another payer.
        let pays_now = matches!(
            &node.effect,
            Effect::PayCost { cost, payer, .. }
                if cost_spends_mana(cost)
                    && payer_may_be_the_ai(ctx, payer, node.controller, node.controller, &targets)
        );
        if unless_asks || pays_now {
            return true;
        }
        let inherited = if node.targets.is_empty() {
            parent_targets
        } else {
            node.targets.as_slice()
        };
        for next in [&node.sub_ability, &node.else_ability]
            .into_iter()
            .flatten()
        {
            pending.push((next, inherited));
        }
    }
    false
}

/// Whether `payer` may name the AI: `controller` is the player `Controller`
/// names, `ability_controller` the instruction's controller, and `targets`
/// the instruction's own and its parent's targets. The controller or owner
/// of a target object, a target player, a fixed player, the player
/// `Controller` names, or an opponent of the instruction's controller is
/// read from the game; any other payer (the player whose spell or action
/// triggered it, a defending or chosen player, each player) may be the AI,
/// the stand-down direction.
fn payer_may_be_the_ai(
    ctx: &PolicyContext<'_>,
    payer: &TargetFilter,
    controller: PlayerId,
    ability_controller: PlayerId,
    targets: &[&[TargetRef]; 2],
) -> bool {
    let ai = ctx.ai_player;
    let target_refs = || targets.iter().flat_map(|refs| refs.iter());
    let object_player = |read: fn(&GameObject) -> PlayerId| {
        let mut objects = target_refs()
            .filter_map(|target| match target {
                TargetRef::Object(id) => Some(ctx.state.objects.get(id)),
                TargetRef::Player(_) => None,
            })
            .peekable();
        objects.peek().is_none() || objects.any(|obj| obj.is_none_or(|obj| read(obj) == ai))
    };
    match payer {
        TargetFilter::Controller => controller == ai,
        TargetFilter::SpecificPlayer { id } => *id == ai,
        TargetFilter::Opponent => ability_controller != ai,
        TargetFilter::ParentTargetController => object_player(|obj| obj.controller),
        TargetFilter::ParentTargetOwner => object_player(|obj| obj.owner),
        TargetFilter::Player | TargetFilter::DeclaredPlayer { .. } => {
            let mut players = target_refs()
                .filter_map(|target| match target {
                    TargetRef::Player(player) => Some(*player),
                    TargetRef::Object(_) => None,
                })
                .peekable();
            players.peek().is_none() || players.any(|player| player == ai)
        }
        _ => true,
    }
}

/// Whether paying `cost` may spend mana. Any arm of a choice counts, and so
/// does a cost the engine can't read, the stand-down direction.
fn cost_spends_mana(cost: &AbilityCost) -> bool {
    match cost {
        AbilityCost::Mana { .. } | AbilityCost::ManaDynamic { .. } => true,
        // CR 701.67a: waterbend's mana may be paid with mana, not only by
        // tapping artifacts and creatures.
        AbilityCost::Waterbend { cost } => !cost.is_without_paying_mana(),
        AbilityCost::NinjutsuFamily { mana_cost, .. } => !mana_cost.is_without_paying_mana(),
        AbilityCost::Composite { costs } | AbilityCost::OneOf { costs } => {
            costs.iter().any(cost_spends_mana)
        }
        AbilityCost::PerCounter { base, .. } => cost_spends_mana(base),
        AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::Unimplemented { .. } => true,
        AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::Discard { .. }
        | AbilityCost::Sacrifice(_)
        | AbilityCost::Exile { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::ReturnToHand { .. }
        | AbilityCost::Unattach
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::GetPlayerCounters { .. } => false,
    }
}

/// Burst mana the AI may make in this window besides the ritual: the card,
/// what it costs, what it adds when that is known card-locally, and how it
/// makes it ([`BurstKind`]).
struct OtherBurst {
    id: ObjectId,
    cost: ManaCost,
    output: Option<ManaSupply>,
    kind: BurstKind,
}

/// How an [`OtherBurst`] makes its mana.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BurstKind {
    /// A ritual cast from where it is.
    Spell,
    /// A ritual cast again once its cast has resolved ([`burst_recasts`]).
    Recast,
    /// A card exiled from hand for mana (CR 113.6m), which may be cast
    /// instead.
    HandExile,
}

/// The bursts [`other_burst_mana`] finds beside the ritual, and whether a
/// recast of one may add mana they leave out ([`burst_recasts`]).
struct Bursts {
    list: Vec<OtherBurst>,
    recasts_unknown: bool,
}

/// The most cards exiled from hand for mana [`assess_chained_bursts`] leaves
/// out of the bursts in turn.
const MAX_LEFT_OUT_BURSTS: usize = 4;

/// Step 8 of [`assess_ritual_cast`] on the board's own mana `board` (its
/// sources by count, or what they really make), after `vetoed`. CR 106.4:
/// mana the ritual adds stays in the pool for the rest of the step, so
/// another ritual cast with it, or a card exiled from hand for mana
/// (CR 605.3a), adds to what the AI can reach. The fixed bursts are chained
/// ([`chain_bursts`]) and the sinks weighed again with the same
/// [`RitualCast`], its caches and budgets, the chained cards no sinks. When
/// that still vetoes, each chained card exiled from hand for mana is left
/// out in turn, at most [`MAX_LEFT_OUT_BURSTS`], so it may be cast instead
/// while another burst still chains. A burst whose output is not known
/// card-locally and fits the chained reach, or a recast that may add mana
/// left out, keeps the ritual unassessed when something the AI may cast or
/// activate is live, since it may buy that.
fn assess_chained_bursts(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    found: &Bursts,
    board: u32,
    vetoed: RitualAssessment,
) -> RitualAssessment {
    let bursts = found.list.as_slice();
    if bursts.is_empty() && !found.recasts_unknown {
        return vetoed;
    }
    let chain = chain_bursts(ctx, ritual, bursts, board, None);
    let mut assessed = vetoed;
    if !chain.spent.is_empty() {
        assessed = assess_chain(ctx, ritual, board, &chain);
        if !assessed.vetoes() {
            return assessed;
        }
        let chained_hand_exiles = chain
            .spent
            .iter()
            .filter(|&&id| {
                bursts
                    .iter()
                    .any(|burst| burst.id == id && burst.kind == BurstKind::HandExile)
            })
            .take(MAX_LEFT_OUT_BURSTS);
        for &left_out in chained_hand_exiles {
            let without = chain_bursts(ctx, ritual, bursts, board, Some(left_out));
            if without.spent.is_empty() {
                continue;
            }
            let with_it_cast = assess_chain(ctx, ritual, board, &without);
            if !with_it_cast.vetoes() {
                return with_it_cast;
            }
        }
    }
    let unknown_fits = found.recasts_unknown
        || bursts
            .iter()
            .any(|burst| burst.output.is_none() && burst.cost.mana_value() <= chain.reach);
    if unknown_fits && live_non_producer(ctx, ritual) {
        return RitualAssessment::Unassessed;
    }
    assessed
}

/// The bursts chained beside the ritual ([`chain_bursts`]): what the AI
/// reaches once they have resolved, what they and the ritual cost and add
/// together, the mana left when it is all theirs (step 3b), the board's
/// sources not yet spent on their costs while colour may still be pinned,
/// and the cards spent.
struct BurstChain {
    reach: u32,
    cost: ManaCost,
    output: ManaSupply,
    colors: Option<ManaSupply>,
    board_left: Option<u32>,
    spent: Vec<ObjectId>,
}

/// CR 601.2h: the fixed bursts besides `left_out` chained beside the ritual
/// on `board`, cheapest first. Each is taken when it costs no more than the
/// reach before it and adds more than it costs, the reach moving by exactly
/// what it adds less its price. When the mana left is all the bursts'
/// (step 3b), each must also be payable from it by colour
/// ([`supply_covers_cost`]) and is paid out of it before its output joins
/// ([`ManaSupply::spend_exact`]). Otherwise the board's sources left after
/// the ritual pay for the bursts, by count, while they last; once a burst
/// spends exactly the last of them, colour is checked against the bursts'
/// mana and the colours those sources may make
/// ([`untapped_source_colors`]), since the floating mana may pay for it
/// instead. A payment that could come from one of several colours, or
/// partly from the board and partly from the bursts, leaves colour
/// unchecked from then on, the stand-down direction, and so do sources that
/// make more than the count. One that the colours left
/// can't pay may be paid once a later one adds its colour, so the walk
/// repeats until no more is chained, at most once per burst. A recast is
/// chained only after its card's own cast: the ritual's, or another burst
/// chained before it.
fn chain_bursts(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    bursts: &[OtherBurst],
    board: u32,
    left_out: Option<ObjectId>,
) -> BurstChain {
    let mut chain = BurstChain {
        reach: board
            .saturating_sub(ritual.cost.mana_value())
            .saturating_add(ritual.output.total()),
        cost: ritual.cost.clone(),
        output: ritual.output,
        colors: only_bursts_left(ctx, ritual, board),
        board_left: None,
        spent: Vec::new(),
    };
    if chain.colors.is_none() && ritual.capacity(ctx) <= board {
        chain.board_left = Some(board.saturating_sub(ritual.cost.mana_value()));
    }
    let mut taken = vec![false; bursts.len()];
    let mut chained = 0;
    loop {
        let chained_before = chained;
        for (burst, taken) in bursts.iter().zip(taken.iter_mut()) {
            let cast_before = burst.id == ritual.id || chain.spent.contains(&burst.id);
            if *taken
                || left_out == Some(burst.id)
                || (burst.kind == BurstKind::Recast && !cast_before)
            {
                continue;
            }
            let Some(adds) = burst.output else {
                continue;
            };
            let price = burst.cost.mana_value();
            if price > chain.reach || adds.total() <= price {
                continue;
            }
            if let Some(colors) = chain.colors.as_mut() {
                if !supply_covers_cost(ctx, colors, burst.id, &burst.cost) {
                    continue;
                }
                if colors.spend_exact(&burst.cost) {
                    colors.add_supply(&adds);
                } else {
                    chain.colors = None;
                }
            } else if let Some(left) = chain.board_left {
                chain.board_left = left.checked_sub(price).filter(|&rest| rest > 0);
                // The burst may as well be paid from the floating mana, the
                // board's sources left untapped to make their colours.
                if left == price {
                    chain.colors = untapped_source_colors(ctx).map(|mut colors| {
                        colors.add_supply(&chain.output);
                        colors.add_pool(ctx.state, ctx.ai_player);
                        colors.add_supply(&adds);
                        colors
                    });
                }
            }
            chain.reach = chain.reach - price + adds.total();
            chain.cost = add_surcharge(&chain.cost, &burst.cost);
            chain.output.add_supply(&adds);
            if !chain.spent.contains(&burst.id) {
                chain.spent.push(burst.id);
            }
            *taken = true;
            chained += 1;
        }
        if chained == chained_before {
            return chain;
        }
    }
}

/// CR 106.1 + CR 605.1a: the most of each colour the AI's untapped mana
/// sources make, each source counted once for every colour one of its mana
/// abilities adds. `None` when a source adds a colour it doesn't fix, any
/// colour, colourless or more than one mana, or the AI controls more than
/// [`MAX_SINK_SCAN_OBJECTS`] permanents.
fn untapped_source_colors(ctx: &PolicyContext<'_>) -> Option<ManaSupply> {
    let mut colors = ManaSupply::default();
    let mut looked = 0;
    for obj in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|obj| obj.controller == ctx.ai_player)
    {
        looked += 1;
        if looked > MAX_SINK_SCAN_OBJECTS {
            return None;
        }
        if obj.tapped {
            continue;
        }
        for ability in obj.abilities.iter().filter(|a| is_mana_ability(a)) {
            let adds = fixed_mana_output_of_chain(ability).filter(|adds| adds.total() == 1)?;
            colors.add_supply(&adds);
        }
    }
    Some(colors)
}

/// The sinks weighed against `chain` on `board`, the cards it spends no sinks.
fn assess_chain(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    board: u32,
    chain: &BurstChain,
) -> RitualAssessment {
    assess_sinks_in(
        ctx,
        ritual,
        &SinkPass {
            available: board,
            reach: chain.reach,
            colors: chain.colors.as_ref(),
            cost: &chain.cost,
            output: &chain.output,
            excluded: &chain.spent,
        },
    )
}

/// The burst mana besides `ritual` the AI may make in this window, once per
/// card, cheapest first: every other pure ritual-class spell it may cast now
/// (CR 601.3, [`is_mana_producer_spell`]), at the cost the engine charges,
/// in its timing window (CR 307.1), and every card in its hand with a mana
/// ability whose cost exiles it from there (CR 113.6m), at that ability's
/// mana cost. A card the seat holds for a combo is left alone, as it is as a
/// sink ([`sink_is_live`]). A temporary mana-ability grant, an additional
/// cost or an `{X}` may share or vary what the ritual's costs use, so its
/// output is not taken as known. The ritual's recasts, and those of the
/// other rituals, follow ([`burst_recasts`]).
fn other_burst_mana(ctx: &PolicyContext<'_>, ritual: &RitualCast) -> Bursts {
    let main_phase = own_main_phase(ctx);
    let held = |obj: &GameObject| {
        ctx.context
            .pursuit
            .holds(ctx.state, ctx.ai_player, &obj.name)
    };
    let mut seen = HashSet::from([ritual.id]);
    let mut bursts = Vec::new();
    for id in spell_objects_available_to_cast(ctx.state, ctx.ai_player) {
        let Some(obj) = ctx.state.objects.get(&id) else {
            continue;
        };
        if !is_mana_producer_spell(obj)
            || !castable_in_window(obj, main_phase)
            || held(obj)
            || !seen.insert(id)
        {
            continue;
        }
        let cost = spell_cost_now(ctx, obj);
        let output = (is_ritual_parts(&obj.card_types.core_types, &obj.abilities)
            && obj.additional_cost.is_none()
            && !cost.has_x())
        .then(|| fixed_mana_output(&obj.abilities))
        .flatten()
        .filter(|supply| supply.total() > 0);
        bursts.push(OtherBurst {
            id,
            cost,
            output,
            kind: BurstKind::Spell,
        });
    }
    let hand = ctx
        .state
        .players
        .get(ctx.ai_player.0 as usize)
        .into_iter()
        .flat_map(|player| player.hand.iter());
    for obj in hand.filter_map(|id| ctx.state.objects.get(id)) {
        let Some(ability) = obj.abilities.iter().find(|a| is_hand_exile_mana_ability(a)) else {
            continue;
        };
        if held(obj) || !seen.insert(obj.id) {
            continue;
        }
        bursts.push(OtherBurst {
            id: obj.id,
            cost: ability
                .cost
                .as_ref()
                .and_then(activation_mana_cost)
                .unwrap_or(NO_SURCHARGE),
            output: fixed_mana_output_of_chain(ability).filter(|supply| supply.total() > 0),
            kind: BurstKind::HandExile,
        });
    }
    bursts.sort_by_key(|burst| burst.cost.mana_value());
    let (recasts, recasts_unknown) = burst_recasts(ctx, ritual, &bursts);
    bursts.extend(recasts);
    bursts.sort_by_key(|burst| burst.cost.mana_value());
    Bursts {
        list: bursts,
        recasts_unknown,
    }
}

/// The most other rituals whose recasts [`burst_recasts`] reads: the
/// cheapest the AI may cast now, chosen before any is chained.
const MAX_RECAST_RITUALS: usize = 4;

/// How a card [`card_recasts`] reads may be cast again: its way that nets
/// the most besides a permission with no keyword of its own, as the mana it
/// nets, its casts and their price each, and that permission's one cast, as
/// the mana it nets and its price.
struct CardRecasts<'a> {
    obj: &'a GameObject,
    output: ManaSupply,
    best: Option<(u32, usize, ManaCost)>,
    permission: Option<(u32, ManaCost)>,
}

/// CR 608.2n: the casts again in this window of the ritual and of the
/// cheapest [`MAX_RECAST_RITUALS`] other rituals among `bursts`, the ones
/// the AI may cast now that add a known amount, chosen before any is
/// chained, once each has resolved ([`card_recasts`]), and whether a recast
/// may add mana they leave out. The ritual's are read on the state once it
/// has resolved ([`RitualCast::after_ritual`]), the others' on one more copy
/// of that state, made at the expense of the ritual's copies, with them in
/// their owners' graveyards too. A state not known leaves the recasts it is
/// read for out. A permission to cast a card from the graveyard that is no
/// keyword of the card's (CR 601.3) may allow one cast a turn, and which
/// cards it allows is read only one card at a time, so it recasts one card
/// at most: the one it nets the most for over that card's own best way.
fn burst_recasts(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    bursts: &[OtherBurst],
) -> (Vec<OtherBurst>, bool) {
    let Some(resolved) = ritual.after_ritual(ctx) else {
        return (Vec::new(), true);
    };
    let mut unknown = false;
    let mut cards = Vec::new();
    // A spell that grants mana abilities adds nothing more cast again once
    // the sources it grants to are tapped.
    if let Some(obj) = ctx
        .state
        .objects
        .get(&ritual.id)
        .filter(|obj| is_ritual_parts(&obj.card_types.core_types, &obj.abilities))
    {
        let card = (obj, &ritual.cost, ritual.output);
        cards.push(card_recasts(ctx, ritual, card, resolved, &mut unknown));
    }
    let others: Vec<(&GameObject, &ManaCost, ManaSupply)> = bursts
        .iter()
        .filter(|burst| burst.kind == BurstKind::Spell)
        .filter_map(|burst| {
            Some((
                ctx.state.objects.get(&burst.id)?,
                &burst.cost,
                burst.output?,
            ))
        })
        .take(MAX_RECAST_RITUALS)
        .collect();
    if !others.is_empty() {
        match ritual.clones.copy(resolved) {
            Some(mut copy) => {
                for &(obj, _, _) in &others {
                    if obj.zone != Zone::Graveyard
                        && move_scratch_card(
                            &mut copy,
                            obj.id,
                            obj.owner,
                            obj.zone,
                            Zone::Graveyard,
                        )
                        .is_none()
                    {
                        unknown = true;
                    }
                }
                for card in others {
                    cards.push(card_recasts(ctx, ritual, card, &copy, &mut unknown));
                }
            }
            None => unknown = true,
        }
    }
    let permitted = cards
        .iter()
        .enumerate()
        .filter_map(|(index, card)| {
            let (gain, _) = card.permission.as_ref()?;
            let best = card.best.as_ref().map_or(0, |(most, _, _)| *most);
            gain.checked_sub(best)
                .filter(|&more| more > 0)
                .map(|more| (more, index))
        })
        .max_by(|(more, index), (other, other_index)| more.cmp(other).then(other_index.cmp(index)))
        .map(|(_, index)| index);
    let mut recasts = Vec::new();
    for (index, card) in cards.into_iter().enumerate() {
        let (casts, price) = match (card.permission, card.best) {
            (Some((_, price)), _) if permitted == Some(index) => (1, price),
            (_, Some((_, casts, price))) => (casts, price),
            _ => continue,
        };
        recasts.extend((0..casts).map(|_| OtherBurst {
            id: card.obj.id,
            cost: price.clone(),
            output: Some(card.output),
            kind: BurstKind::Recast,
        }));
    }
    (recasts, unknown)
}

/// CR 608.2n: how `card`, a ritual of the AI's cast for a cost that adds a
/// known amount, may be cast again in this window once it has resolved into
/// its owner's graveyard ([`CardRecasts`]), read on `resolved`, a state with
/// it there. A replacement that may put it elsewhere
/// ([`may_skip_the_graveyard`]) leaves it no recast from there. From there
/// it is cast once more with flashback (CR 702.34a), harmonize
/// (CR 702.180a), jump-start (CR 702.133a: discarding another card), or a
/// permission to cast it from there that is no keyword of its own
/// (CR 601.3), and once for each payment of escape (CR 702.138a,
/// [`escape_payments`]) or each land card in hand to discard for retrace
/// (CR 702.81a). Cast with buyback, it returns to its owner's hand instead
/// (CR 702.27a), to be bought back again as often as the buyback cost is
/// paid. A card cast now from its graveyard is taken to be cast by escape
/// or retrace when either can pay for that cast, its cast now the first,
/// and to return there to be cast again any of these ways but a
/// permission; otherwise it is exiled and not cast again. The way that nets the most mana
/// is taken, at most [`MAX_FOLLOW_UP_CASTS`] recasts, each at the price of
/// the first ([`SurchargePricing`]). `unknown` is set when a way's price is
/// not known, or a way that adds more than it costs has recasts left past
/// that cap.
fn card_recasts<'a>(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    (obj, cost, output): (&'a GameObject, &ManaCost, ManaSupply),
    resolved: &GameState,
    unknown: &mut bool,
) -> CardRecasts<'a> {
    let pricing = SurchargePricing::for_card(ritual, obj);
    let in_graveyard = usize::from(obj.zone == Zone::Graveyard);
    let escape = effective_escape_data(resolved, obj.id).map(|(mana, exile)| {
        let payments = escape_payments(ctx, obj, &exile, ritual);
        (mana, usize::try_from(payments).unwrap_or(usize::MAX))
    });
    let retrace_lands = object_has_effective_keyword_kind(resolved, obj.id, KeywordKind::Retrace)
        .then(|| other_land_cards_in_hand(ctx, obj, ritual.id));
    // A card cast now from its graveyard returns there only when escape or
    // retrace can pay for this cast; any other way exiles it.
    let returns = in_graveyard == 0
        || escape.as_ref().is_some_and(|(_, payments)| *payments > 0)
        || retrace_lands.is_some_and(|lands| lands > 0);
    let mut ways: Vec<(usize, Option<ManaCost>)> = Vec::new();
    let mut permission = None;
    if returns && !may_skip_the_graveyard(ctx, obj, Zone::Stack) {
        let own_cast = spell_cast_record(obj, None, obj.zone);
        let from_graveyard = |printed: ManaCost| {
            let prior = std::slice::from_ref(&own_cast);
            pricing.cost_from(ctx, Zone::Graveyard, cost, printed, &NO_SURCHARGE, prior)
        };
        match effective_flashback_cost(resolved, obj.id) {
            Some(FlashbackCost::Mana(mana)) => ways.push((1, from_graveyard(mana))),
            Some(FlashbackCost::NonMana(other))
                if cost_payments(ctx, obj, None, &other, ritual.id) > 0 =>
            {
                let mana = activation_mana_cost(&other).unwrap_or(NO_SURCHARGE);
                ways.push((1, from_graveyard(mana)));
            }
            Some(FlashbackCost::NonMana(_)) | None => {}
        }
        if let Some(mana) = effective_harmonize_cost(resolved, obj.id) {
            ways.push((1, from_graveyard(mana)));
        }
        if object_has_effective_keyword_kind(resolved, obj.id, KeywordKind::JumpStart)
            && other_hand_cards(ctx, obj, ritual.id).next().is_some()
        {
            ways.push((1, from_graveyard(obj.mana_cost.clone())));
        }
        if let Some((mana, payments)) = escape {
            ways.push((payments.saturating_sub(in_graveyard), from_graveyard(mana)));
        }
        if let Some(lands) = retrace_lands {
            let printed = obj.mana_cost.clone();
            ways.push((lands.saturating_sub(in_graveyard), from_graveyard(printed)));
        }
        if ways.is_empty()
            && in_graveyard == 0
            && spell_objects_available_to_cast(resolved, ctx.ai_player).contains(&obj.id)
        {
            permission = Some(from_graveyard(obj.mana_cost.clone()));
        }
    }
    if returns {
        for keyword in effective_keyword_instances(ctx.state, obj.id, KeywordKind::Unknown) {
            let Keyword::Buyback(buyback) = keyword else {
                continue;
            };
            let (mana, payments) = match &buyback {
                BuybackCost::Mana(mana) => (mana.clone(), u32::MAX),
                BuybackCost::NonMana(other) => (
                    activation_mana_cost(other).unwrap_or(NO_SURCHARGE),
                    cost_payments(ctx, obj, None, other, ritual.id),
                ),
            };
            let payments = usize::try_from(payments).unwrap_or(usize::MAX);
            ways.push((payments, pricing.spell_cost(ctx, cost, &mana)));
        }
    }
    let adds = output.total();
    let net_of = |price: &ManaCost| adds.checked_sub(price.mana_value()).filter(|&net| net > 0);
    let mut best: Option<(u32, usize, ManaCost)> = None;
    for (casts, price) in ways {
        let Some(price) = price else {
            *unknown = true;
            continue;
        };
        let Some(net) = net_of(&price) else {
            continue;
        };
        *unknown |= casts > MAX_FOLLOW_UP_CASTS;
        let casts = casts.min(MAX_FOLLOW_UP_CASTS);
        let gain = net.saturating_mul(u32::try_from(casts).unwrap_or(u32::MAX));
        if best.as_ref().is_none_or(|(most, _, _)| gain > *most) {
            best = Some((gain, casts, price));
        }
    }
    let permission = match permission {
        Some(Some(price)) => net_of(&price).map(|net| (net, price)),
        Some(None) => {
            *unknown = true;
            None
        }
        None => None,
    };
    CardRecasts {
        obj,
        output,
        best,
        permission,
    }
}

/// CR 614.1a + CR 616.1: whether a replacement effect applies as `obj`
/// would be put into its owner's graveyard from `from`, as the engine finds
/// them ([`find_applicable_replacements`]): from the stack as it resolves
/// (CR 608.2n), from its hand discarded (CR 701.9a), from the
/// battlefield sacrificed (CR 701.21a), or from its library found by a
/// search (CR 701.23a). Most put it elsewhere ("exile it instead"), and
/// any that applies is taken to, the direction that leaves its uses from
/// there out.
fn may_skip_the_graveyard(ctx: &PolicyContext<'_>, obj: &GameObject, from: Zone) -> bool {
    let event = ProposedEvent::zone_change(obj.id, from, Zone::Graveyard, None);
    !find_applicable_replacements(ctx.state, &event, replacement_registry()).is_empty()
}

/// Whether the AI may now cast something other than `ritual` that is no pure
/// burst of mana, in this window, activate an ability that is not a mana
/// ability (CR 605.1a), on a permanent it controls or from a card off the
/// battlefield ([`off_battlefield_activation_sources`]), or take a special
/// action that costs mana ([`collect_special_action_sinks`],
/// [`unpriced_special_action_may_be_taken`]). Too many cards off the
/// battlefield to look at, a special-action cost that varies, or no time
/// left, counts as live.
fn live_non_producer(ctx: &PolicyContext<'_>, ritual: &RitualCast) -> bool {
    let main_phase = own_main_phase(ctx);
    let activates = |ability: &AbilityDefinition| {
        ability.kind == AbilityKind::Activated && !is_mana_ability(ability)
    };
    let castable = spell_objects_available_to_cast(ctx.state, ctx.ai_player)
        .into_iter()
        .filter(|&id| id != ritual.id)
        .filter_map(|id| ctx.state.objects.get(&id))
        .any(|obj| {
            !is_mana_producer_spell(obj)
                && !obj.card_types.core_types.contains(&CoreType::Land)
                && castable_in_window(obj, main_phase)
        });
    let on_board = || {
        ctx.state
            .battlefield
            .iter()
            .filter_map(|id| ctx.state.objects.get(id))
            .filter(|obj| obj.controller == ctx.ai_player)
            .any(|obj| obj.abilities.iter().any(activates))
    };
    // An activation that spends a card the seat holds for a combo from off
    // the battlefield is not live, as with its activation sinks
    // ([`sink_is_live`]).
    let off_board = || {
        off_battlefield_activation_sources(ctx, ritual.id).is_none_or(|sources| {
            sources.iter().any(|(obj, abilities)| {
                abilities.iter().any(|(index, ability)| {
                    activates(ability)
                        && activation_source_and_activator_are_structurally_eligible(
                            ctx.state,
                            ctx.ai_player,
                            obj.id,
                            ability,
                        )
                        && !activation_spends_a_held_card(ctx, obj, *index)
                })
            })
        })
    };
    let special_action = || {
        let mut sinks = Vec::new();
        collect_special_action_sinks(ctx, ritual, u32::MAX, None, &[], &mut sinks)
            .is_none_or(|()| !sinks.is_empty())
            || unpriced_special_action_may_be_taken(ctx)
    };
    castable || on_board() || off_board() || special_action()
}

/// The most offers in a decision [`assess_ritual_cast`] weighs.
const MAX_RITUAL_CANDIDATES: usize = 256;

/// The most castable cards and permanents the AI controls one pass of
/// [`assess_sinks`] scans, and the most hand, command-zone, castable and
/// battlefield objects another policy's follow-up scan weighs.
pub(super) const MAX_SINK_SCAN_OBJECTS: usize = 128;

/// The ritual being assessed: what it costs and adds, and, once asked for,
/// the window a combat trick bought with its mana answers in and what the
/// AI's sources really make.
struct RitualCast {
    id: ObjectId,
    /// CR 601.2f: its effective cost, else its printed cost.
    cost: ManaCost,
    output: ManaSupply,
    combat: OnceCell<CombatTrickWindow>,
    capacity: OnceCell<u32>,
    /// The state copies left for telling alternative casts apart and for
    /// pricing surcharges ([`SurchargePricing`]).
    clones: CloneBudget,
    /// The auto-pay probes left.
    probes: ProbeBudget,
    /// Whether a cost reduction or floor from off the card may apply
    /// ([`RitualCast::board_reduces_costs`]).
    board_reductions: OnceCell<bool>,
    /// A copy of the state once the ritual has resolved
    /// ([`RitualCast::after_ritual`]); `None` when none was left.
    after_ritual: OnceCell<Option<Box<GameState>>>,
    /// What the board lets a permanent's abilities do the turn it is cast
    /// ([`RitualCast::activation_board`]).
    activation_board: OnceCell<ActivationBoard>,
    /// The AI's cards the ritual's costs may put into its graveyard
    /// ([`RitualCast::cost_cards_into_graveyard`]).
    cost_cards: OnceCell<u32>,
    /// Which special actions' costs a static of the AI's changes
    /// ([`RitualCast::action_cost_changes`]).
    action_costs: OnceCell<ActionCostChanges>,
}

/// What statics on the board, or effects granting them, may let a permanent's
/// activated abilities do the turn it is cast, each taken to apply to it,
/// the stand-down direction.
#[derive(Debug, Clone, Default)]
struct ActivationBoard {
    /// CR 702.10c: haste, or "as though it had haste" (CR 602.5a).
    haste: bool,
    /// An "activate only as a sorcery" ability follows the timing for
    /// casting a sorcery (CR 602.5d); an `ActivateAsInstant` static lets its
    /// controller activate it any time they could cast an instant instead.
    as_instant: bool,
    /// CR 118.7: activation costs may be reduced or raised.
    modifies_abilities: bool,
    /// CR 601.3: a static lets a player cast spells from a graveyard.
    graveyard_casts: bool,
    /// CR 601.2f: a static raises spell costs, by a fixed amount or not.
    raises_spell_costs: bool,
    /// The AI controls a creature (CR 702.6a: something to equip).
    controls_creature: bool,
    /// The creature cards in the AI's hand.
    creature_cards_in_hand: usize,
    /// CR 115.1 + CR 603.2: the triggers of the AI's permanents on something
    /// becoming a target, which an equip activated again sets off again even
    /// naming the creature it equips (CR 702.6a), but for those that only
    /// sacrifice their source ([`only_sacrifices_its_source`]).
    targeting_triggers: Vec<BoardTrigger>,
    /// CR 701.3a + CR 603.2: the triggers of the AI's permanents on something
    /// becoming attached, which each move of an attachment to another object
    /// sets off, but for those that only sacrifice their source.
    attaching_triggers: Vec<BoardTrigger>,
    /// The AI's untappers ([`ActivationBoard::untappers`]).
    untappers: OnceCell<Vec<Untapper>>,
}

/// A trigger of a permanent of the AI's ([`ActivationBoard`]): the permanent,
/// the trigger, and the key its turn limit is spent under ([`trigger_turn_cap`]).
#[derive(Debug, Clone)]
struct BoardTrigger {
    source: ObjectId,
    trigger: TriggerDefinition,
    ledger: TriggerDefinitionRef,
}

impl BoardTrigger {
    /// CR 603.2: whether the trigger's subject (`valid_card`, read from its
    /// source) may be `object`; `None` when it names no object.
    fn names(&self, state: &GameState, object: ObjectId) -> Option<bool> {
        let filter = self.trigger.valid_card.as_ref()?;
        let context = FilterContext::from_source(state, self.source);
        Some(matches_target_filter(state, object, filter, &context))
    }
}

impl ActivationBoard {
    /// The AI's untappers in this window ([`collect_untappers`]), read the
    /// first time a sink that taps its own permanent asks, then kept for
    /// the assessment.
    fn untappers(&self, ctx: &PolicyContext<'_>, ritual: ObjectId) -> &[Untapper] {
        self.untappers
            .get_or_init(|| collect_untappers(ctx, self, ritual))
    }

    fn read(&mut self, definition: &StaticDefinition) {
        self.haste |= grants_haste(definition);
        self.as_instant |= matches!(definition.mode, StaticMode::ActivateAsInstant { .. });
        self.modifies_abilities |= modifies_ability_costs(definition);
        self.graveyard_casts |= permits_graveyard_casts(definition);
        self.raises_spell_costs |= raises_spell_costs(definition);
    }
}

/// CR 106.4 + CR 500.5: whether the mana `ritual` adds, `output`, may
/// outlast the step it is cast in. Its own mana may last past the step
/// ([`mana_expiry_outlasts_the_step`]), or a static of a permanent or
/// emblem, or one an effect adds for the AI (CR 611.2a), may keep a player's
/// unspent mana as steps and phases end or change it instead (CR 614.1a +
/// CR 614.17), of every colour or of one the ritual adds. A static that
/// names a player other than its controller or the AI by its own player
/// filter is taken to apply to the AI, the stand-down direction.
fn ritual_mana_outlasts_the_step(
    ctx: &PolicyContext<'_>,
    ritual: &GameObject,
    output: &ManaSupply,
) -> bool {
    let phase = ctx.state.phase;
    let own_mana_lasts = ritual
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .flat_map(collect_chain_effects)
        .any(|effect| match effect {
            Effect::Mana {
                expiry: Some(expiry),
                ..
            } => mana_expiry_outlasts_the_step(*expiry, phase),
            _ => false,
        });
    let keeps = |filter: &Option<ManaColor>| {
        filter.is_none_or(|color| output.0[ManaType::from(color) as usize] > 0)
    };
    let kept_by_a_static = game_active_statics(ctx.state).any(|(source, definition)| {
        let StaticMode::StepEndUnspentMana { filter, .. } = &definition.mode else {
            return false;
        };
        let affects_the_ai = match &definition.affected {
            Some(TargetFilter::Controller) => source.controller == ctx.ai_player,
            Some(TargetFilter::SpecificPlayer { id }) => *id == ctx.ai_player,
            _ => true,
        };
        affects_the_ai && keeps(filter)
    });
    let kept_by_an_effect = ctx
        .state
        .transient_continuous_effects
        .iter()
        .filter(|effect| effect.affected == TargetFilter::SpecificPlayer { id: ctx.ai_player })
        .flat_map(|effect| &effect.modifications)
        .any(|modification| match modification {
            ContinuousModification::AddStaticMode {
                mode: StaticMode::StepEndUnspentMana { filter, .. },
            } => keeps(filter),
            _ => false,
        });
    own_mana_lasts || kept_by_a_static || kept_by_an_effect
}

/// Whether mana that lasts until `expiry` survives the end of the current
/// step, `phase`: until end of turn, until the cleanup step's "until end of
/// turn" effects end (CR 514.2); until end of combat, through a combat step
/// before the last (CR 506.1); until the end of its phase, through a step
/// before its phase's last (CR 500.1).
fn mana_expiry_outlasts_the_step(expiry: ManaExpiry, phase: Phase) -> bool {
    match expiry {
        ManaExpiry::EndOfTurn => phase != Phase::Cleanup,
        ManaExpiry::EndOfCombat => phase.is_combat() && phase != Phase::EndCombat,
        ManaExpiry::EndOfPhaseGroup => phase != phase.group().last_step(),
    }
}

/// CR 611.2a: the statics effects with a duration grant: whole definitions,
/// and bare modes, each read as a definition of its own.
fn transient_statics(state: &GameState) -> impl Iterator<Item = Cow<'_, StaticDefinition>> {
    state
        .transient_continuous_effects
        .iter()
        .flat_map(|effect| &effect.modifications)
        .filter_map(|modification| match modification {
            ContinuousModification::GrantStaticAbility { definition } => {
                Some(Cow::Borrowed(&**definition))
            }
            ContinuousModification::AddStaticMode { mode } => {
                Some(Cow::Owned(StaticDefinition::new(mode.clone())))
            }
            _ => None,
        })
}

/// CR 702.10c + CR 602.5a: whether `definition` gives haste, or lets
/// creatures' abilities be activated as though they had it.
fn grants_haste(definition: &StaticDefinition) -> bool {
    matches!(
        definition.mode,
        StaticMode::CanActivateAbilitiesAsThoughHaste
    ) || definition.modifications.iter().any(|modification| {
        matches!(
            modification,
            ContinuousModification::AddKeyword {
                keyword: Keyword::Haste
            }
        )
    })
}

/// CR 601.3: whether `definition` lets a player cast spells from a
/// graveyard.
fn permits_graveyard_casts(definition: &StaticDefinition) -> bool {
    matches!(definition.mode, StaticMode::GraveyardCastPermission { .. })
}

/// CR 601.2f: whether `definition` raises spell costs, by a fixed amount or
/// one that counts something.
fn raises_spell_costs(definition: &StaticDefinition) -> bool {
    matches!(
        definition.mode,
        StaticMode::ModifyCost {
            mode: CostModifyMode::Raise,
            ..
        }
    )
}

/// CR 118.7: whether `definition` changes the cost of activated abilities,
/// reducing or raising it.
fn modifies_ability_costs(definition: &StaticDefinition) -> bool {
    matches!(definition.mode, StaticMode::ReduceAbilityCost { .. })
}

impl RitualCast {
    fn new(id: ObjectId, cost: ManaCost, output: ManaSupply) -> Self {
        Self {
            id,
            cost,
            output,
            combat: OnceCell::new(),
            capacity: OnceCell::new(),
            clones: CloneBudget::new(MAX_STATE_CLONES),
            probes: ProbeBudget::new(MAX_AUTO_PAY_PROBES),
            board_reductions: OnceCell::new(),
            after_ritual: OnceCell::new(),
            activation_board: OnceCell::new(),
            cost_cards: OnceCell::new(),
            action_costs: OnceCell::new(),
        }
    }

    /// Which special actions' costs a static of the AI's changes, read once
    /// per assessment ([`ActionCostChanges::read`]).
    fn action_cost_changes(&self, ctx: &PolicyContext<'_>) -> ActionCostChanges {
        *self
            .action_costs
            .get_or_init(|| ActionCostChanges::read(ctx))
    }

    /// The window a combat trick bought with the ritual's mana answers in
    /// ([`combat_trick_window`]), worked out once, when first asked for;
    /// `None` when the verdict is out of time, and an assessment out of
    /// time is never a veto ([`assess_sinks`]).
    fn combat(&self, ctx: &PolicyContext<'_>) -> Option<&CombatTrickWindow> {
        if let Some(window) = self.combat.get() {
            return Some(window);
        }
        if ctx.deadline_expired() {
            return None;
        }
        let ritual = ctx.state.objects.get(&self.id)?;
        Some(self.combat.get_or_init(|| combat_trick_window(ctx, ritual)))
    }

    /// CR 601.2i + CR 608.2n: the state once the ritual has been cast and has
    /// resolved, for pricing what its resolution changes: it is one more
    /// spell the AI cast this turn and lies in its owner's graveyard. Its
    /// cost and mana are not modelled; nor are the one-shot reductions it
    /// may use up, which can only under-price. Made once, when first asked
    /// for, at the expense of one of the ritual's copies; `None` when none
    /// is left or the verdict is out of time.
    fn after_ritual(&self, ctx: &PolicyContext<'_>) -> Option<&GameState> {
        if ctx.deadline_expired() {
            return None;
        }
        self.after_ritual
            .get_or_init(|| {
                let ritual = ctx.state.objects.get(&self.id)?;
                let mut copy = self.clones.copy(ctx.state)?;
                if ritual.zone != Zone::Graveyard {
                    move_scratch_card(
                        &mut copy,
                        self.id,
                        ritual.owner,
                        ritual.zone,
                        Zone::Graveyard,
                    )?;
                }
                copy.spells_cast_this_turn = copy.spells_cast_this_turn.saturating_add(1);
                copy.spells_cast_this_turn_by_player
                    .entry(ctx.ai_player)
                    .or_default()
                    .push_back(spell_cast_record(ritual, None, ritual.zone));
                Some(Box::new(copy))
            })
            .as_deref()
    }

    /// What every static on the battlefield or in the command zone, and every
    /// effect granting one or haste (CR 611.2a, [`transient_statics`]), lets
    /// a permanent's activated abilities do, whether the AI has a creature to
    /// equip, and what its permanents' triggers pay off a move of an
    /// attachment for ([`ActivationBoard`]), read once per assessment.
    fn activation_board(&self, ctx: &PolicyContext<'_>) -> &ActivationBoard {
        self.activation_board.get_or_init(|| {
            let mut board = ActivationBoard::default();
            for obj in ctx
                .state
                .battlefield
                .iter()
                .chain(&ctx.state.command_zone)
                .filter_map(|id| ctx.state.objects.get(id))
            {
                for definition in obj.static_definitions.iter_all() {
                    board.read(definition);
                }
            }
            for definition in transient_statics(ctx.state) {
                board.read(&definition);
            }
            board.haste |= ctx
                .state
                .transient_continuous_effects
                .iter()
                .flat_map(|effect| &effect.modifications)
                .any(|modification| {
                    matches!(
                        modification,
                        ContinuousModification::AddKeyword {
                            keyword: Keyword::Haste
                        }
                    )
                });
            let is_creature =
                |card: &&GameObject| card.card_types.core_types.contains(&CoreType::Creature);
            board.controls_creature = ctx
                .state
                .battlefield
                .iter()
                .filter_map(|id| ctx.state.objects.get(id))
                .any(|card| card.controller == ctx.ai_player && is_creature(&card));
            board.creature_cards_in_hand =
                ctx.state
                    .players
                    .get(ctx.ai_player.0 as usize)
                    .map_or(0, |player| {
                        player
                            .hand
                            .iter()
                            .filter_map(|id| ctx.state.objects.get(id))
                            .filter(is_creature)
                            .count()
                    });
            for card in ctx
                .state
                .battlefield
                .iter()
                .filter_map(|id| ctx.state.objects.get(id))
                .filter(|card| card.controller == ctx.ai_player)
            {
                for entry in card.trigger_definitions.iter_unchecked() {
                    let trigger = &entry.definition;
                    let triggers = match trigger.mode {
                        TriggerMode::BecomesTarget | TriggerMode::BecomesTargetOnce => {
                            &mut board.targeting_triggers
                        }
                        TriggerMode::Attached => &mut board.attaching_triggers,
                        _ => continue,
                    };
                    if !only_sacrifices_its_source(trigger) {
                        triggers.push(BoardTrigger {
                            source: card.id,
                            trigger: trigger.clone(),
                            ledger: card
                                .trigger_definition_ref(entry)
                                .limit_ledger_ref(trigger)
                                .into_owned(),
                        });
                    }
                }
            }
            board
        })
    }

    /// How many of the AI's cards the ritual's required costs may put into
    /// its graveyard, at most: its own nontoken permanents a sacrifice takes
    /// (CR 701.21a + CR 111.7), every one matching a cost or as many as a
    /// counted cost takes, and the cards a discard takes from its hand
    /// (CR 701.9a, [`discarded_cards`]). An upper bound on the graveyard's
    /// cards after it, the stand-down direction ([`graveyard_fuel`]).
    fn cost_cards_into_graveyard(&self, ctx: &PolicyContext<'_>) -> u32 {
        *self.cost_cards.get_or_init(|| {
            let Some(ritual) = ctx.state.objects.get(&self.id) else {
                return 0;
            };
            let Some(AdditionalCost::Required(cost)) = &ritual.additional_cost else {
                return 0;
            };
            let mut sacrifices = Vec::new();
            collect_sacrifice_costs(cost, &mut sacrifices);
            let other_hand_cards = ctx
                .state
                .players
                .get(ctx.ai_player.0 as usize)
                .map_or(0, |player| {
                    player.hand.iter().filter(|&&id| id != self.id).count()
                });
            let discarded =
                discarded_cards(cost, u32::try_from(other_hand_cards).unwrap_or(u32::MAX));
            let filter_context = FilterContext::from_source(ctx.state, self.id);
            let into_graveyard = |sacrifice: &SacrificeCost| {
                let eligible = ctx
                    .state
                    .battlefield
                    .iter()
                    .filter(|&&id| {
                        ctx.state.objects.get(&id).is_some_and(|obj| {
                            obj.controller == ctx.ai_player
                                && obj.owner == ctx.ai_player
                                && !obj.is_token
                        }) && matches_target_filter(
                            ctx.state,
                            id,
                            &sacrifice.target,
                            &filter_context,
                        )
                    })
                    .count();
                let taken = match &sacrifice.requirement {
                    SacrificeRequirement::ObjectCount { bounds } => {
                        bounds.max_count(eligible).min(eligible)
                    }
                    SacrificeRequirement::All
                    | SacrificeRequirement::Variable
                    | SacrificeRequirement::Aggregate { .. } => eligible,
                };
                u32::try_from(taken).unwrap_or(u32::MAX)
            };
            sacrifices
                .into_iter()
                .map(into_graveyard)
                .fold(discarded, u32::saturating_add)
        })
    }

    /// What the AI's sources make (`reach::mana_capacity`, the engine's
    /// affordability sweep of every source's real yield), swept at most once
    /// per assessment.
    fn capacity(&self, ctx: &PolicyContext<'_>) -> u32 {
        *self
            .capacity
            .get_or_init(|| crate::reach::mana_capacity(ctx.state, ctx.ai_player))
    }

    /// CR 601.2f: whether a cost reduction, floor or counting increase from
    /// off a card may apply to the AI's spells now: a static of a permanent
    /// or of an object in the command zone that does ([`varies_spell_costs`])
    /// or has spells cast with affinity (CR 702.41a) or undaunted
    /// (CR 702.125a), one an
    /// effect grants for a duration (CR 611.2a), or a one-shot reduction
    /// waiting for a spell. A card's own reductions are read off the card
    /// ([`SurchargePricing::reduced`]). Read once per assessment.
    fn board_reduces_costs(&self, ctx: &PolicyContext<'_>) -> bool {
        *self.board_reductions.get_or_init(|| {
            let reduces = |definition: &StaticDefinition| {
                varies_spell_costs(definition)
                    || matches!(
                        &definition.mode,
                        StaticMode::CastWithKeyword {
                            keyword: Keyword::Affinity(_) | Keyword::Undaunted,
                        }
                    )
            };
            let granted = transient_statics(ctx.state).any(|definition| reduces(&definition));
            !ctx.state.pending_spell_cost_reductions.is_empty()
                || granted
                || ctx
                    .state
                    .battlefield
                    .iter()
                    .chain(&ctx.state.command_zone)
                    .filter_map(|id| ctx.state.objects.get(id))
                    .any(|obj| obj.static_definitions.iter_all().any(reduces))
        })
    }
}

/// Whether `definition` reduces or floors spell costs (CR 601.2f).
fn reduces_or_floors_costs(definition: &StaticDefinition) -> bool {
    matches!(
        definition.mode,
        StaticMode::ModifyCost {
            mode: CostModifyMode::Reduce | CostModifyMode::Minimum,
            ..
        }
    )
}

/// CR 601.2f: whether `definition` reduces or floors spell costs, or raises
/// them by an amount that counts something, such as the spells cast this
/// turn, so a spell's cost after another cast may differ from its cost now.
fn varies_spell_costs(definition: &StaticDefinition) -> bool {
    reduces_or_floors_costs(definition)
        || matches!(
            definition.mode,
            StaticMode::ModifyCost {
                mode: CostModifyMode::Raise,
                dynamic_count: Some(_),
                ..
            }
        )
}

/// CR 106.4 + CR 307.1 + CR 508.1a: the window a combat trick bought with the
/// ritual's mana answers in. A ritual cast at sorcery speed in the AI's own
/// precombat main phase makes mana that empties when that phase ends, so a
/// trick it buys is cast before combat: it has an attack to come when a
/// creature the AI controls can attack and survives paying the ritual's
/// sacrifice costs (CR 601.2h), and those creatures are what the trick can
/// target. Any other ritual can wait for the attack itself, so a trick needs
/// one under way.
fn combat_trick_window(ctx: &PolicyContext<'_>, ritual: &GameObject) -> CombatTrickWindow {
    let sorcery_speed =
        !ritual.card_types.core_types.contains(&CoreType::Instant) && !has_flash(ritual);
    if !sorcery_speed
        || ctx.state.phase != Phase::PreCombatMain
        || turn_decision_maker(ctx.state) != ctx.ai_player
    {
        return CombatTrickWindow::AttackUnderWay;
    }
    let mut sacrifices = Vec::new();
    if let Some(AdditionalCost::Required(cost)) = &ritual.additional_cost {
        collect_sacrifice_costs(cost, &mut sacrifices);
    }
    #[cfg(test)]
    BOARD_WALKS.with(|walks| walks.set(walks.get() + 1));
    let attackers: Vec<ObjectId> = get_valid_attacker_ids(ctx.state)
        .into_iter()
        .filter(|&attacker| {
            ctx.state
                .objects
                .get(&attacker)
                .is_some_and(|obj| obj.controller == ctx.ai_player)
                && sacrifices
                    .iter()
                    .all(|sacrifice| sacrifice_spares(ctx, ritual.id, sacrifice, attacker))
        })
        .collect();
    if attackers.is_empty() {
        CombatTrickWindow::AttackUnderWay
    } else {
        CombatTrickWindow::AttackToCome { attackers }
    }
}

/// Whether a face of `source` with `card_types`, `flash` and `abilities` is
/// a reactive spell with nothing to answer in the ritual's combat window
/// ([`reactive_face_is_idle`]). Only a face cast at instant speed is judged
/// (CR 304.1 + CR 702.8a), so only one asks for the window. `None` when the
/// verdict is out of time.
fn face_is_idle(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    source: ObjectId,
    card_types: &CardType,
    flash: bool,
    abilities: &[AbilityDefinition],
) -> Option<bool> {
    if !card_types.core_types.contains(&CoreType::Instant) && !flash {
        return Some(false);
    }
    let window = ritual.combat(ctx)?;
    Some(reactive_face_is_idle(
        ctx.state,
        ctx.ai_player,
        source,
        card_types,
        flash,
        abilities,
        window,
    ))
}

/// [`face_is_idle`] for `obj`'s own face ([`super::effect_timing::reactive_spell_is_idle_in`]).
fn spell_is_idle(ctx: &PolicyContext<'_>, ritual: &RitualCast, obj: &GameObject) -> Option<bool> {
    face_is_idle(
        ctx,
        ritual,
        obj.id,
        &obj.card_types,
        has_flash(obj),
        &obj.abilities,
    )
}

#[cfg(test)]
thread_local! {
    /// Test witness: how many times [`combat_trick_window`] and
    /// [`granted_mana_output`] walked the battlefield on this thread.
    static BOARD_WALKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Every sacrifice `cost` requires. A sacrifice that is one arm of a choice
/// (`OneOf`) can be avoided, so it is not collected: the attacker is taken to
/// survive, the stand-down direction.
fn collect_sacrifice_costs<'a>(cost: &'a AbilityCost, sacrifices: &mut Vec<&'a SacrificeCost>) {
    match cost {
        AbilityCost::Sacrifice(sacrifice) => sacrifices.push(sacrifice),
        AbilityCost::Composite { costs } => {
            for part in costs {
                collect_sacrifice_costs(part, sacrifices);
            }
        }
        AbilityCost::PerCounter { base, .. } => collect_sacrifice_costs(base, sacrifices),
        AbilityCost::OneOf { .. }
        | AbilityCost::Mana { .. }
        | AbilityCost::ManaDynamic { .. }
        | AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::Discard { .. }
        | AbilityCost::Exile { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::ReturnToHand { .. }
        | AbilityCost::Unattach
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::NinjutsuFamily { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => {}
    }
}

/// CR 701.9a: at most how many cards from hand paying `cost` discards, of
/// the `hand` cards the AI may discard. A count that isn't a fixed number
/// takes them all, and a choice takes its dearest arm, the upper bound.
fn discarded_cards(cost: &AbilityCost, hand: u32) -> u32 {
    match cost {
        AbilityCost::Discard {
            count, self_scope, ..
        } if !self_scope.is_source_card() => match count {
            QuantityExpr::Fixed { value } => u32::try_from(*value).unwrap_or(0).min(hand),
            _ => hand,
        },
        AbilityCost::Composite { costs } => costs
            .iter()
            .map(|part| discarded_cards(part, hand))
            .fold(0, u32::saturating_add)
            .min(hand),
        AbilityCost::OneOf { costs } => costs
            .iter()
            .map(|arm| discarded_cards(arm, hand))
            .max()
            .unwrap_or(0),
        AbilityCost::PerCounter { base, .. } => discarded_cards(base, hand),
        AbilityCost::Discard { .. }
        | AbilityCost::Sacrifice(_)
        | AbilityCost::Mana { .. }
        | AbilityCost::ManaDynamic { .. }
        | AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::Exile { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::ReturnToHand { .. }
        | AbilityCost::Unattach
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::NinjutsuFamily { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => 0,
    }
}

/// CR 701.21a: whether `sacrifice` can be paid without `kept`: "sacrifice all"
/// takes it only when it matches, and a counted sacrifice needs enough other
/// matching permanents the AI controls. A sacrifice bounded by a total
/// (power, mana value) is taken as one permanent.
fn sacrifice_spares(
    ctx: &PolicyContext<'_>,
    ritual: ObjectId,
    sacrifice: &SacrificeCost,
    kept: ObjectId,
) -> bool {
    let filter_context = FilterContext::from_source(ctx.state, ritual);
    let matches =
        |id: ObjectId| matches_target_filter(ctx.state, id, &sacrifice.target, &filter_context);
    let needed = match &sacrifice.requirement {
        SacrificeRequirement::All => return !matches(kept),
        SacrificeRequirement::ObjectCount { bounds } => bounds.min_count(),
        SacrificeRequirement::Variable => 0,
        SacrificeRequirement::Aggregate { .. } => 1,
    };
    ctx.state
        .battlefield
        .iter()
        .filter(|&&id| id != kept)
        .filter(|&&id| {
            ctx.state
                .objects
                .get(&id)
                .is_some_and(|obj| obj.controller == ctx.ai_player)
                && matches(id)
        })
        .take(needed)
        .count()
        >= needed
}

/// Steps 4–6 of [`assess_ritual_cast`] with `available` mana before the ritual:
/// whether something in this window needs what the ritual adds. A board or
/// state too large to scan ([`too_large_to_scan`]), more than
/// [`MAX_SINK_SCAN_OBJECTS`] castable cards, permanents the AI controls, and
/// cards off the battlefield whose abilities it may activate, or more cards
/// off the battlefield than [`off_battlefield_activation_sources`] looks at,
/// leave it unassessed.
fn assess_sinks(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    available: u32,
    colors: Option<&ManaSupply>,
) -> RitualAssessment {
    let pass = SinkPass {
        available,
        reach: available
            .saturating_sub(ritual.cost.mana_value())
            .saturating_add(ritual.output.total()),
        colors,
        cost: &ritual.cost,
        output: &ritual.output,
        excluded: &[],
    };
    assess_sinks_in(ctx, ritual, &pass)
}

/// One pass of [`assess_sinks_in`]: the mana the sinks are weighed against,
/// and what is cast for it beside the ritual's sources.
struct SinkPass<'a> {
    /// The board's own mana before the ritual: its sources by count, or what
    /// they really make.
    available: u32,
    /// What the AI reaches once the ritual, and any burst chained beside it
    /// ([`assess_chained_bursts`]), has resolved.
    reach: u32,
    /// The mana left when it is all the bursts' (step 3b of
    /// [`assess_ritual_cast`]).
    colors: Option<&'a ManaSupply>,
    /// What the ritual and the bursts chained beside it cost and add
    /// together, paid and pooled beside a set a probe weighs
    /// ([`payable_with_the_bursts`]).
    cost: &'a ManaCost,
    output: &'a ManaSupply,
    /// Cards spent for mana beside the ritual, which are no sinks.
    excluded: &'a [ObjectId],
}

/// [`assess_sinks`] for one `pass`. The ritual's caches and budgets are its
/// own, whatever the pass.
fn assess_sinks_in(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    pass: &SinkPass<'_>,
) -> RitualAssessment {
    if too_large_to_scan(ctx) {
        return RitualAssessment::Unassessed;
    }
    let SinkPass {
        reach,
        colors,
        excluded,
        ..
    } = *pass;

    // 4–6. Everything the mana could buy in this window: cards the AI may
    //      cast from its hand, graveyard, exile or library top, a commander
    //      in the command zone (CR 903.8), mana-costed activations of the
    //      permanents the AI may activate (CR 602.2) or from a card off the
    //      battlefield (cycling, a graveyard return),
    //      and mana-costed special actions (CR 116.2).
    let mut seen = HashSet::new();
    let mut castable: Vec<ObjectId> = spell_objects_available_to_cast(ctx.state, ctx.ai_player)
        .into_iter()
        .filter(|&id| id != ritual.id && !excluded.contains(&id) && seen.insert(id))
        .collect();
    match castable_once_the_ritual_resolves(ctx, ritual, &seen) {
        Some(opened) => castable.extend(
            opened
                .into_iter()
                .filter(|&id| !excluded.contains(&id) && seen.insert(id)),
        ),
        None => return RitualAssessment::Unassessed,
    }
    let permanents = activatable_permanents(ctx).count();
    if castable.len().saturating_add(permanents) > MAX_SINK_SCAN_OBJECTS {
        return RitualAssessment::Unassessed;
    }
    let Some(mut activation_sources) = off_battlefield_activation_sources(ctx, ritual.id) else {
        return RitualAssessment::Unassessed;
    };
    activation_sources.retain(|(obj, _)| !excluded.contains(&obj.id));
    let scan_left = MAX_SINK_SCAN_OBJECTS - castable.len() - permanents;
    let unseen_sources = activation_sources
        .iter()
        .filter(|(obj, _)| !seen.contains(&obj.id))
        .count();
    if unseen_sources > scan_left {
        return RitualAssessment::Unassessed;
    }
    let mut sinks = Vec::new();
    collect_castable_spell_sinks(ctx, ritual, &castable, reach, colors, &mut sinks);
    collect_commander_sinks(ctx, ritual, reach, colors, &mut sinks);
    collect_activation_sinks(ctx, ritual, pass, &activation_sources, &mut sinks);
    if collect_special_action_sinks(ctx, ritual, reach, colors, excluded, &mut sinks).is_none() {
        return RitualAssessment::Unassessed;
    }

    let pays_off_casts = || {
        ctx.state
            .battlefield
            .iter()
            .filter_map(|id| ctx.state.objects.get(id))
            .any(|obj| obj.controller == ctx.ai_player && object_pays_off_casts(obj))
    };
    // A sink weighed out of time may be missing or misjudged, so no veto
    // stands then.
    if sinks.is_empty() {
        return if pays_off_casts() {
            RitualAssessment::Needed("ritual_sink_cast_payoff")
        } else if untaps_need_the_ritual(ctx, ritual, pass, &[]) {
            RitualAssessment::Needed("ritual_sink_untap_repeat")
        } else if ctx.deadline_expired() {
            RitualAssessment::Unassessed
        } else {
            RitualAssessment::NoSink { reach }
        };
    }
    if let Some(assessment) = sink_needing_the_ritual(ctx, ritual, &sinks, pass) {
        return assessment;
    }
    // A storm or prowess payoff makes the cast itself the value, whatever the
    // mana buys.
    if pays_off_casts() {
        return RitualAssessment::Needed("ritual_sink_cast_payoff");
    }
    if ctx.deadline_expired() {
        return RitualAssessment::Unassessed;
    }
    RitualAssessment::Unneeded { reach }
}

/// CR 608.2n + CR 702.138a: the cards the AI may cast only once the ritual
/// has resolved into its owner's graveyard, other than the ritual itself:
/// an escape card there that needs one more other card to exile. Looked for
/// on the state after the ritual ([`RitualCast::after_ritual`]) only while a
/// card in the AI's graveyard that is not in `castable` has escape. `None`
/// when that state is needed and not known, or time runs out while the
/// graveyard is looked through.
fn castable_once_the_ritual_resolves(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    castable: &HashSet<ObjectId>,
) -> Option<Vec<ObjectId>> {
    let mut escape_waits = false;
    for &id in ctx.state.graveyard_of(ctx.ai_player) {
        if ctx.deadline_expired() {
            return None;
        }
        if id != ritual.id
            && !castable.contains(&id)
            && object_has_effective_keyword_kind(ctx.state, id, KeywordKind::Escape)
        {
            escape_waits = true;
            break;
        }
    }
    if !escape_waits {
        return Some(Vec::new());
    }
    let resolved = ritual.after_ritual(ctx)?;
    Some(
        spell_objects_available_to_cast(resolved, ctx.ai_player)
            .into_iter()
            .filter(|&id| id != ritual.id && !castable.contains(&id))
            .collect(),
    )
}

/// One thing in this window the ritual's mana could pay for.
struct Sink {
    /// The reason kind reported when this sink keeps the ritual.
    kind: &'static str,
    object: ObjectId,
    source: SinkSource,
    /// What it costs, by mana value (CR 202.3), after cost modification.
    mana_value: u32,
    demand: SinkDemand,
    /// Other prices an offered spell can be had for: its alternative casts
    /// (CR 601.2b) and its own face with other surcharges paid (kicker, CR
    /// 702.33a; another mode choice, CR 700.2), each fitting reach and colours
    /// and payable now on its own,
    /// none equal to its own cost or to another, cheapest first. A set may
    /// take this sink at any one of them. Empty for anything else.
    extra_prices: Vec<ManaCost>,
    /// A spell's own price before and after the ritual resolves, when either
    /// differs from its cost now ([`ritual_resolution`]); `None` otherwise.
    own_prices: Option<SinkPrice>,
    /// How it uses the AI's graveyard ([`GraveyardUse`]).
    graveyard: GraveyardUse,
}

/// How a sink uses the AI's graveyard, which a set of sinks shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GraveyardUse {
    Untouched,
    /// Its cost may change with what is there; any cost that varies is taken
    /// to ([`SurchargePricing::reduced`]).
    Counted,
    /// Delve and nothing else (CR 702.66a): its graveyard cards pay generic
    /// mana, which a set's delve prices share exactly ([`set_price`]).
    Delve,
    /// It exiles cards from there some other way: escape (CR 702.138a), a
    /// flashback or activation cost, or delve beside a cost that varies.
    Exiles,
}

impl GraveyardUse {
    /// One card's use, from its spell and activation sinks.
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Untouched, use_) | (use_, Self::Untouched) => use_,
            (left, right) if left == right => left,
            _ => Self::Exiles,
        }
    }

    fn exiles(self) -> bool {
        matches!(self, Self::Delve | Self::Exiles)
    }
}

/// A price a set may take a sink at: what it costs without the ritual, and
/// once the ritual has resolved (CR 601.2i + CR 608.2n), which can cost less
/// or more. A set needs the ritual when it fits the ritual's reach after it,
/// but the sources cannot pay it before it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SinkPrice {
    before: ManaCost,
    after: ManaCost,
    /// For a delve price, both costs before any graveyard card pays for them
    /// ([`set_price`]); `before` and `after` are the card's own, with every
    /// card there it may exile.
    undelved: Option<Box<SinkPrice>>,
}

impl SinkPrice {
    /// A price the ritual's resolution does not change.
    fn unchanged(price: ManaCost) -> Self {
        Self {
            before: price.clone(),
            after: price,
            undelved: None,
        }
    }
}

/// CR 608.2n: how many cards in the AI's graveyard a delve price may exile,
/// before the ritual and once it has joined them.
#[derive(Debug, Clone, Copy)]
struct GraveyardFuel {
    before: u32,
    after: u32,
}

/// Where a sink's cost comes from.
enum SinkSource {
    /// A spell cast for its own cost from where it is (hand, command zone,
    /// graveyard, exile, library top), read back from the engine when needed.
    /// `offered` is whether the engine's offer for the card is this cast: it
    /// offers one cast per card, whichever way it would be cast (CR 601.2b).
    Spell { offered: bool },
    /// The card's own face cast with surcharges that add mana paid too
    /// (kicker, CR 702.33a; the chosen modes' costs, CR 702.172a), at that
    /// total cost ([`Surcharges`]).
    Kicked { mana: ManaCost },
    /// A spell cast through an alternative method or face (CR 601.2b), at the
    /// cost the engine displays for it.
    AlternativeCast { mana: ManaCost },
    /// An activated ability, with the mana part of its effective cost.
    Activation { index: usize, mana: ManaCost },
    /// An activated ability, then a use of its card from the AI's graveyard
    /// once its cost has put it there, or of a card its library search
    /// finds, at their total mana, which the AI's sources can't pay now
    /// ([`follow_up_demand`]).
    ActivationThenFollowUp { index: usize, mana: ManaCost },
    /// An action the engine offers apart from casts and activations, at the
    /// mana it costs ([`collect_special_action_sinks`]).
    SpecialAction {
        action: SpecialActionSink,
        mana: ManaCost,
    },
}

/// A mana-costed action the engine offers on its own, apart from casts and
/// activations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecialActionSink {
    /// CR 116.2b + CR 702.37e + CR 702.168d + CR 701.40b: turning a
    /// face-down permanent face up.
    TurnFaceUp,
    /// CR 116.2h + CR 702.143a: exiling a card with foretell from hand.
    Foretell,
    /// CR 702.49a: ninjutsu, an activated ability of a card in hand the
    /// engine offers as its own action.
    Ninjutsu,
}

impl SpecialActionSink {
    /// Whether the engine's offer `action` takes this action with `object`.
    fn offered_by(self, action: &GameAction, object: ObjectId) -> bool {
        match (self, action) {
            (Self::TurnFaceUp, GameAction::TurnFaceUp { object_id, .. })
            | (Self::Foretell, GameAction::Foretell { object_id, .. }) => *object_id == object,
            (
                Self::Ninjutsu,
                GameAction::ActivateNinjutsu {
                    ninjutsu_object_id, ..
                },
            ) => *ninjutsu_object_id == object,
            _ => false,
        }
    }
}

/// How much of the ritual's mana a sink can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkDemand {
    /// Its cost, once.
    Fixed,
    /// Any amount: an {X} cost (CR 107.3a).
    OpenEnded,
    /// An activation repeated for more of an effect that adds up, at most
    /// `limit` times now ([`repeat_limit`]).
    Repeatable { limit: u32 },
    /// A storm spell (CR 702.40a): the ritual's own cast is one more copy,
    /// whatever its mana buys.
    CastCount,
}

/// The reason kind of a live sink the ritual buys something for, or `None`
/// when every live sink is castable as it is and the ritual's mana is spare.
///
/// A live sink needs the ritual when it is a storm spell, when it is
/// open-ended, when it is an activation the ritual buys one more of
/// ([`ritual_buys_another_activation`]), or when it is not offered as a legal
/// action right now (the engine could not pay for it without the ritual — the
/// stand-down direction when it was withheld for another reason). Two or more
/// live sinks need it as a set, each taken at one of its prices: its effective
/// cost ([`effective_sink_cost`]), one of its extra prices
/// ([`Sink::extra_prices`]: an alternative or surcharged cast, each payable
/// now on its own), or, for a repeatable activation, that activation taken
/// more than once ([`repeated_activation_prices`]). A set
/// needs the ritual when it costs more than the AI's sources make and no more
/// than `reach`, or when the sources make enough by count but cannot pay it
/// and the ritual's output can ([`some_set_only_the_ritual_pays`]). Delve
/// prices in a set share the graveyard ([`set_price`]); a sink that exiles
/// cards from it beside another that exiles or counts them, other than two
/// delve cards, keeps the ritual ([`GraveyardUse`]).
///
/// An offered sink that can target an opponent's permanent with mana ward is
/// also priced with that ward paid ([`ward_prices`]): such a price the AI
/// cannot pay now needs the ritual on its own, and one it can pay is one more
/// price a set may take.
///
/// When none of that needs it, a `{T}` ability an untapper lets the AI
/// activate more often only with the ritual does, alone or beside the
/// offered sinks it doesn't spend ([`untaps_need_the_ritual`]), weighed last
/// since its probes share the budget.
///
/// A sink is live unless it is a spell with nothing to answer now
/// ([`super::effect_timing::reactive_spell_is_idle_in`], in the ritual's combat window), or a card
/// the seat holds for a combo it is putting together
/// ([`crate::combo::plan::PursuitView::holds`]): neither is cast for what the
/// ritual makes now. An activation is live unless it spends such a held card
/// from off the battlefield ([`sink_is_live`]). An idle own face with a live
/// alternative face gives way to that face ([`spell_sink`]).
///
/// `Unassessed` when it runs out of time, or a ward scan is cut short
/// ([`ward_prices`]): the ritual is kept.
fn sink_needing_the_ritual(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    sinks: &[Sink],
    pass: &SinkPass<'_>,
) -> Option<RitualAssessment> {
    let SinkPass {
        available,
        reach,
        colors,
        ..
    } = *pass;
    let needed = |sink: &Sink| Some(RitualAssessment::Needed(sink.kind));
    let live: Vec<&Sink> = sinks
        .iter()
        .filter(|sink| sink_is_live(ctx, ritual, sink))
        .collect();
    if let Some(storm) = live
        .iter()
        .find(|sink| sink.demand == SinkDemand::CastCount)
    {
        return needed(storm);
    }
    if let Some(open) = live
        .iter()
        .find(|sink| sink.demand == SinkDemand::OpenEnded)
    {
        return needed(open);
    }
    if let Some(repeated) = live
        .iter()
        .find(|sink| ritual_buys_another_activation(ctx, ritual, sink, available, reach, colors))
    {
        return needed(repeated);
    }
    if let Some(unoffered) = live
        .iter()
        .find(|sink| !sink_offered_now(ctx, ritual, sink))
    {
        return needed(unoffered);
    }
    let priced = match priced_sets_need_the_ritual(ctx, ritual, &live, pass) {
        ControlFlow::Break(assessment) => return Some(assessment),
        ControlFlow::Continue(priced) => priced,
    };
    untaps_need_the_ritual(ctx, ritual, pass, &priced)
        .then_some(RitualAssessment::Needed("ritual_sink_untap_repeat"))
}

/// The priced half of [`sink_needing_the_ritual`]: the `live` sinks' ward
/// prices and the sets they make. Breaks with the assessment when they
/// settle it; else continues with the priced sinks.
fn priced_sets_need_the_ritual(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    live: &[&Sink],
    pass: &SinkPass<'_>,
) -> ControlFlow<RitualAssessment, Vec<PricedSink>> {
    let SinkPass {
        available,
        reach,
        colors,
        ..
    } = *pass;
    let needed = |sink: &Sink| ControlFlow::Break(RitualAssessment::Needed(sink.kind));
    let Some(warded) = warded_opposing_permanents(ctx) else {
        return ControlFlow::Break(RitualAssessment::Unassessed);
    };
    let mut priced: Vec<PricedSink> = Vec::with_capacity(live.len());
    for sink in live {
        if ctx.deadline_expired() {
            return ControlFlow::Break(RitualAssessment::Unassessed);
        }
        let own = effective_sink_cost(ctx, sink);
        let Some(warded_prices) = ward_prices(ctx, sink, &own, &warded, reach, colors) else {
            return ControlFlow::Break(RitualAssessment::Unassessed);
        };
        if warded_prices
            .iter()
            .any(|price| !sink_price_payable_now(ctx, ritual, sink, price))
        {
            return needed(sink);
        }
        let own = sink
            .own_prices
            .clone()
            .unwrap_or_else(|| SinkPrice::unchanged(own));
        let mut costs = vec![own];
        for price in sink
            .extra_prices
            .iter()
            .cloned()
            .chain(repeated_activation_prices(sink, reach, colors))
            .chain(warded_prices)
            .map(SinkPrice::unchanged)
        {
            if !costs.contains(&price) {
                costs.push(price);
            }
        }
        let feeds_graveyard = sink_feeds_the_graveyard(ctx, sink);
        // CR 601.2a + CR 702.29a: a card off the battlefield is used once,
        // cast (it moves to the stack) or activated from where it is (cycling
        // discards it), so its casts and activations are one sink's prices.
        let same_card = priced.iter_mut().find(|other| {
            other.object == sink.object
                && ctx
                    .state
                    .objects
                    .get(&sink.object)
                    .is_some_and(|obj| obj.zone != Zone::Battlefield)
        });
        match same_card {
            Some(other) => {
                other.graveyard = other.graveyard.merge(sink.graveyard);
                other.feeds_graveyard |= feeds_graveyard;
                for price in costs {
                    if !other.costs.contains(&price) {
                        other.costs.push(price);
                    }
                }
            }
            None => priced.push(PricedSink {
                object: sink.object,
                costs,
                graveyard: sink.graveyard,
                feeds_graveyard,
            }),
        }
    }
    // One offered sink is castable as it is, at any of its prices; only a set
    // can need the ritual.
    if priced.len() < 2 {
        return ControlFlow::Continue(priced);
    }
    // CR 702.66a + CR 702.138a: sinks share the AI's graveyard. Delve prices
    // alone share it exactly ([`set_price`]); another sink that exiles from
    // it, or whose cost may change with what is there, beside one that
    // exiles, may not have the cards it is priced with, so the ritual is
    // kept.
    let users: Vec<&PricedSink> = priced
        .iter()
        .filter(|priced| priced.graveyard != GraveyardUse::Untouched)
        .collect();
    if users.len() >= 2
        && users.iter().any(|priced| priced.graveyard.exiles())
        && users
            .iter()
            .any(|priced| priced.graveyard != GraveyardUse::Delve)
    {
        let competing = live
            .iter()
            .copied()
            .find(|sink| sink.graveyard != GraveyardUse::Untouched)
            .unwrap_or(live[0]);
        return needed(competing);
    }
    let most = max_set_total(&priced, reach);
    // `available_mana` counts sources; a source that makes more than one mana
    // can pay a set above that count, so a set costing more is taken as
    // beyond the sources only above what they really make.
    let sources_make = if most > available {
        ritual.capacity(ctx).max(available)
    } else {
        available
    };
    let beyond_the_sources = most > sources_make;
    if beyond_the_sources
        || some_set_only_the_ritual_pays(ctx, ritual, &priced, sources_make, None, pass)
    {
        return ControlFlow::Break(RitualAssessment::Needed(live[0].kind));
    }
    ControlFlow::Continue(priced)
}

/// Something the AI may use to untap a permanent in this window
/// (CR 701.26b): an activated ability of a permanent it may activate, or a
/// spell it may cast ([`collect_untappers`]).
#[derive(Debug, Clone)]
struct Untapper {
    source: ObjectId,
    /// The mana part of what it costs.
    cost: ManaCost,
    /// What it untaps, read from `source`.
    filter: TargetFilter,
    /// How many times it may untap this turn: a spell once (CR 608.2n), and
    /// an ability as often as its non-mana costs are paid ([`cost_payments`]:
    /// once when they tap, untap or otherwise spend its source) and its turn
    /// limit allows ([`activation_uses_left`]).
    uses: u32,
    /// Whether paying for it spends its source ([`cost_spends_source`]), so it
    /// can't untap that source for another activation.
    spends_source: bool,
}

/// The AI's untappers in this window, read once per assessment
/// ([`ActivationBoard::untappers`]): each activated ability the AI may
/// activate of a permanent ([`activatable_permanents`], [`ai_may_activate`])
/// that untaps a permanent, isn't a mana ability, may be
/// activated in this window ([`activation_timing_allows`]) and whose source
/// can pay its `{T}` or `{Q}` ([`pays_its_own_tap_symbols`]), at its
/// effective cost; and each spell the AI may cast now that untaps one, adds
/// no mana, has a mana cost (CR 118.6) and an additional cost [`cost_payments`]
/// counts paid, and isn't a card it holds for a combo, at what it costs now.
fn collect_untappers(
    ctx: &PolicyContext<'_>,
    board: &ActivationBoard,
    ritual: ObjectId,
) -> Vec<Untapper> {
    let untaps = |ability: &AbilityDefinition| {
        collect_chain_effects(ability)
            .into_iter()
            .find_map(|effect| match effect {
                Effect::SetTapState {
                    target,
                    state: TapStateChange::Untap,
                    ..
                } => Some(target.clone()),
                _ => None,
            })
    };
    let main_phase = own_main_phase(ctx);
    let mut untappers = Vec::new();
    for obj in activatable_permanents(ctx) {
        for (index, ability) in obj.abilities.iter().enumerate() {
            if ability.kind != AbilityKind::Activated
                || is_mana_ability(ability)
                || !ai_may_activate(ctx, obj, ability)
                || !activation_timing_allows(ctx, board, obj, index, ability, main_phase)
            {
                continue;
            }
            let Some(filter) = untaps(ability) else {
                continue;
            };
            let Some(cost) =
                activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index)
            else {
                continue;
            };
            let categories = cost.categories();
            if !pays_its_own_tap_symbols(ctx, board, obj, &categories) {
                continue;
            }
            let uses = cost_payments(ctx, obj, Some(ability), &cost, ritual)
                .min(activation_uses_left(ctx, obj, index, ability));
            if uses == 0 {
                continue;
            }
            untappers.push(Untapper {
                source: obj.id,
                cost: activation_mana_cost(&cost).unwrap_or_else(ManaCost::zero),
                filter,
                uses,
                spends_source: cost_spends_source(&cost),
            });
        }
    }
    for obj in spell_objects_available_to_cast(ctx.state, ctx.ai_player)
        .into_iter()
        .filter(|&id| id != ritual)
        .filter_map(|id| ctx.state.objects.get(&id))
    {
        if is_mana_producer_spell(obj)
            || !castable_in_window(obj, main_phase)
            || ctx
                .context
                .pursuit
                .holds(ctx.state, ctx.ai_player, &obj.name)
        {
            continue;
        }
        let Some(filter) = obj
            .abilities
            .iter()
            .filter(|ability| ability.kind == AbilityKind::Spell)
            .find_map(untaps)
        else {
            continue;
        };
        let cost = spell_cost_now(ctx, obj);
        // CR 118.6: no mana cost is an unpayable cost.
        let unpayable = matches!(cost, ManaCost::NoCost)
            || matches!(
                &obj.additional_cost,
                Some(AdditionalCost::Required(required))
                    if cost_payments(ctx, obj, None, required, ritual) == 0
            );
        if unpayable {
            continue;
        }
        untappers.push(Untapper {
            source: obj.id,
            cost,
            filter,
            uses: 1,
            spends_source: true,
        });
    }
    untappers
}

/// CR 602.2: the permanents whose activated abilities the AI may activate:
/// its own, and another player's whose text lets the AI activate one of
/// them ([`object_permits_non_controller_activation`]). Each ability is
/// checked for its activator with [`ai_may_activate`].
fn activatable_permanents<'a>(
    ctx: &'a PolicyContext<'_>,
) -> impl Iterator<Item = &'a GameObject> + 'a {
    ctx.state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|obj| {
            obj.controller == ctx.ai_player
                || object_permits_non_controller_activation(ctx.state, ctx.ai_player, obj)
        })
}

/// CR 602.2: whether the AI may begin to activate `obj`'s `ability`: the
/// engine's check of who may activate it and from which zone.
fn ai_may_activate(ctx: &PolicyContext<'_>, obj: &GameObject, ability: &AbilityDefinition) -> bool {
    activation_source_and_activator_are_structurally_eligible(
        ctx.state,
        ctx.ai_player,
        obj.id,
        ability,
    )
}

/// CR 602.5d: whether `obj`'s `ability`, its ability `index`, may be
/// activated in this window: one activated only as a sorcery in the AI's own
/// main phase, unless a static lets it be activated as an instant: for the
/// AI's own object, any on the board ([`ActivationBoard::as_instant`], taken
/// to apply to it); for another player's, one the engine finds lets the AI
/// ([`ability_confined_to_sorcery_timing`]).
fn activation_timing_allows(
    ctx: &PolicyContext<'_>,
    board: &ActivationBoard,
    obj: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
    main_phase: bool,
) -> bool {
    let as_sorcery = ability
        .activation_restrictions
        .iter()
        .any(|restriction| matches!(restriction, ActivationRestriction::AsSorcery));
    if main_phase || !as_sorcery {
        return true;
    }
    if obj.controller == ctx.ai_player {
        board.as_instant
    } else {
        !ability_confined_to_sorcery_timing(ctx.state, ctx.ai_player, obj.id, index)
    }
}

/// Whether `obj` can pay the `{T}` or `{Q}` among a cost's `categories` now:
/// `{T}` only untapped (CR 107.5), `{Q}` only tapped (CR 107.6), and neither
/// while it is summoning sick ([`summoning_sick`]).
fn pays_its_own_tap_symbols(
    ctx: &PolicyContext<'_>,
    board: &ActivationBoard,
    obj: &GameObject,
    categories: &[CostCategory],
) -> bool {
    let taps = categories.contains(&CostCategory::TapsSelf);
    let untaps = categories.contains(&CostCategory::UntapsSelf);
    !(taps && obj.tapped)
        && !(untaps && !obj.tapped)
        && !((taps || untaps) && summoning_sick(ctx, board, obj))
}

/// CR 302.6 + CR 702.10c: whether `obj` is a creature whose `{T}` and `{Q}`
/// abilities can't be activated this turn: one the engine finds summoning
/// sick, its own haste read ([`has_summoning_sickness`]), unless a static
/// lets its abilities be activated as though it had haste. For the AI's own
/// creature the board's haste grants count too ([`ActivationBoard::haste`],
/// each taken to apply to it); another player's is read as the engine reads
/// it, its haste and the statics that name it.
fn summoning_sick(ctx: &PolicyContext<'_>, board: &ActivationBoard, obj: &GameObject) -> bool {
    if !has_summoning_sickness(obj) {
        return false;
    }
    if obj.controller == ctx.ai_player {
        return !board.haste;
    }
    !check_static_ability(
        ctx.state,
        StaticMode::CanActivateAbilitiesAsThoughHaste,
        &StaticCheckContext {
            target_id: Some(obj.id),
            ..Default::default()
        },
    )
}

/// CR 602.5b: how many more times `obj`'s ability `index` may be activated
/// this turn, read from the engine's counts: what an "activate only once
/// each turn", "activate only once" or "activate only N times each turn"
/// limit leaves; `u32::MAX` with none. A static raising such a limit isn't
/// read.
fn activation_uses_left(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
) -> u32 {
    let key = ability_usage_key(ctx.state, obj.id, index);
    let used_this_turn = key
        .as_ref()
        .and_then(|key| ctx.state.activated_abilities_this_turn.get(key).copied())
        .unwrap_or(0);
    let used_this_game = key
        .as_ref()
        .and_then(|key| ctx.state.activated_abilities_this_game.get(key).copied())
        .unwrap_or(0);
    ability
        .activation_restrictions
        .iter()
        .filter_map(|restriction| match restriction {
            ActivationRestriction::OnlyOnceEachTurn => Some(1u32.saturating_sub(used_this_turn)),
            ActivationRestriction::OnlyOnce => Some(1u32.saturating_sub(used_this_game)),
            ActivationRestriction::MaxTimesEachTurn { count } => {
                Some(u32::from(*count).saturating_sub(used_this_turn))
            }
            _ => None,
        })
        .min()
        .unwrap_or(u32::MAX)
}

/// A `{T}` ability the AI may activate that an untapper may let it activate
/// again ([`tap_sink`]).
struct TapSink<'a> {
    obj: &'a GameObject,
    index: usize,
    /// The mana part of its effective cost, any {X} at 0.
    mana: ManaCost,
    /// Whether its cost has an {X} (CR 107.3a), so it takes any amount.
    open_ended: bool,
    /// How many times it may be activated this turn, the `{T}` aside
    /// ([`payments_besides_tapping`], [`activation_uses_left`]).
    activations: u32,
    /// Whether another activation adds to the first ([`repeat_adds_to`]).
    adds_up: bool,
}

/// `obj`'s ability `index` as a [`TapSink`]: a non-mana activated ability
/// the AI may activate ([`ai_may_activate`]) whose cost taps `obj`, checked
/// as [`activation_sink`] checks a sink, but for `obj` being tapped: it may
/// be activated in this window ([`activation_timing_allows`]), `obj` isn't
/// summoning sick ([`summoning_sick`]), and its turn limit and costs other
/// than `{T}` allow at least one more activation
/// ([`payments_besides_tapping`], [`activation_uses_left`]). Its other
/// restrictions aren't read, which can only keep the ritual.
fn tap_sink<'a>(
    ctx: &PolicyContext<'_>,
    board: &ActivationBoard,
    obj: &'a GameObject,
    index: usize,
    ritual: ObjectId,
    main_phase: bool,
) -> Option<TapSink<'a>> {
    let ability = obj.abilities.get(index)?;
    if ability.kind != AbilityKind::Activated
        || is_mana_ability(ability)
        || !ai_may_activate(ctx, obj, ability)
        || !activation_timing_allows(ctx, board, obj, index, ability, main_phase)
    {
        return None;
    }
    let cost = activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index)?;
    if !cost.categories().contains(&CostCategory::TapsSelf) || summoning_sick(ctx, board, obj) {
        return None;
    }
    let mut mana = activation_mana_cost(&cost).unwrap_or_else(ManaCost::zero);
    let open_ended = activation_has_x(ability) || mana.has_x();
    mana.concretize_x(0);
    let activations = payments_besides_tapping(ctx, obj, ability, &cost, ritual)
        .min(activation_uses_left(ctx, obj, index, ability));
    (activations > 0).then(|| TapSink {
        obj,
        index,
        mana,
        open_ended,
        activations,
        adds_up: collect_chain_effects(ability)
            .into_iter()
            .any(repeat_adds_to),
    })
}

/// How many times the AI can pay the non-mana part of `cost` for `obj`'s
/// `ability`, its `{T}` aside, which an untap lets it pay again
/// ([`cost_payments`]).
fn payments_besides_tapping(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    ability: &AbilityDefinition,
    cost: &AbilityCost,
    ritual: ObjectId,
) -> u32 {
    match cost {
        AbilityCost::Tap => u32::MAX,
        AbilityCost::Composite { costs } => costs
            .iter()
            .filter(|part| !matches!(part, AbilityCost::Tap))
            .map(|part| cost_payments(ctx, obj, Some(ability), part, ritual))
            .min()
            .unwrap_or(u32::MAX),
        other => cost_payments(ctx, obj, Some(ability), other, ritual),
    }
}

/// CR 701.26b + CR 107.5: whether untapping a permanent lets the AI
/// activate one of its `{T}` abilities ([`tap_sink`]) more often only with
/// the ritual ([`untap_sequence_needs_the_ritual`]), or, a tapped one with
/// an {X}, at all ([`open_ended_untap_needs_the_ritual`]), through its
/// untappers but for cards spent for mana beside the ritual. `priced` are
/// the offered live sinks a sequence may be paid for beside.
fn untaps_need_the_ritual(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    pass: &SinkPass<'_>,
    priced: &[PricedSink],
) -> bool {
    let board = ritual.activation_board(ctx);
    let untappers: Vec<&Untapper> = board
        .untappers(ctx, ritual.id)
        .iter()
        .filter(|untapper| !pass.excluded.contains(&untapper.source))
        .collect();
    if untappers.is_empty() {
        return false;
    }
    let main_phase = own_main_phase(ctx);
    for obj in activatable_permanents(ctx).filter(|obj| !pass.excluded.contains(&obj.id)) {
        for index in 0..obj.abilities.len() {
            if ctx.deadline_expired() {
                return false;
            }
            let Some(sink) = tap_sink(ctx, board, obj, index, ritual.id, main_phase) else {
                continue;
            };
            let needs = if sink.open_ended {
                open_ended_untap_needs_the_ritual(ctx, ritual, &sink, &untappers, pass)
            } else {
                untap_sequence_needs_the_ritual(ctx, ritual, &sink, &untappers, priced, pass)
            };
            if needs {
                return true;
            }
        }
    }
    false
}

/// The `untappers` that may untap `obj` for another activation of its
/// `{T}` ability: not one paid for by spending `obj` itself, and one whose
/// filter admits `obj` tapped, as it is or will be once activated
/// ([`as_if_tapped`]).
fn untappers_of<'u>(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    untappers: &[&'u Untapper],
) -> Vec<&'u Untapper> {
    untappers
        .iter()
        .copied()
        .filter(|untapper| !(untapper.spends_source && untapper.source == obj.id))
        .filter(|untapper| {
            // CR 113.8 + CR 109.5: the AI activates the untapper, so its
            // "you" is the AI, even on another player's permanent.
            let context =
                FilterContext::from_source_with_controller(untapper.source, ctx.ai_player);
            let filter = if obj.tapped {
                Cow::Borrowed(&untapper.filter)
            } else {
                Cow::Owned(as_if_tapped(&untapper.filter))
            };
            matches_target_filter(ctx.state, obj.id, &filter, &context)
        })
        .collect()
}

/// Whether `total` fits what the ritual reaches in `pass` and, when its
/// output is all the mana left, its colours.
fn fits_the_pass(
    ctx: &PolicyContext<'_>,
    pass: &SinkPass<'_>,
    object: ObjectId,
    total: &ManaCost,
) -> bool {
    total.mana_value() <= pass.reach
        && pass
            .colors
            .is_none_or(|supply| supply_covers_cost(ctx, supply, object, total))
}

/// CR 107.3a + CR 701.26b: whether an untapper lets the AI activate a
/// tapped `{X}, {T}` `sink`, which then takes any amount of the ritual's
/// mana: the cheapest untapper that may untap it, beside the activation at
/// X = 0, fits the pass ([`fits_the_pass`]), and the sources can't pay the
/// two with X as large as `reach` allows ([`sources_cannot_pay`]).
fn open_ended_untap_needs_the_ritual(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    sink: &TapSink<'_>,
    untappers: &[&Untapper],
    pass: &SinkPass<'_>,
) -> bool {
    let obj = sink.obj;
    if !obj.tapped {
        return false;
    }
    let least = untappers_of(ctx, obj, untappers)
        .into_iter()
        .map(|untapper| sum_mana_costs([&untapper.cost, &sink.mana]))
        .filter(|total| fits_the_pass(ctx, pass, obj.id, total))
        .min_by_key(ManaCost::mana_value);
    least.is_some_and(|least| {
        let x = ManaCost::generic(pass.reach.saturating_sub(least.mana_value()));
        let most = sum_mana_costs([&least, &x]);
        sources_cannot_pay(ctx, ritual, obj.id, sink.index, &most, pass.available)
    })
}

/// Whether `untappers` let `sink` be activated more often only with the
/// ritual ([`untappers_of`]). Each untapper gives as many untaps as its
/// uses, taken cheapest first, at most [`MAX_FOLLOW_UP_CASTS`] of them. An
/// untapped permanent is activated, then untapped and activated again for
/// each activation it has left, when another activation adds to the first.
/// A tapped one is untapped and activated, and again for each one left when
/// another adds up. Each sequence taken stops at `reach`; when the ritual's
/// output is all the mana left, an untapper whose cost `colors` can't pay
/// beside it is passed over for a dearer one. The longest sequence needs the
/// ritual when the sources can't pay it ([`sources_cannot_pay`]); else each
/// one, longest first, does when it and other `priced` sinks do as a set
/// ([`untaps_and_sinks_need_the_ritual`]).
fn untap_sequence_needs_the_ritual(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    sink: &TapSink<'_>,
    untappers: &[&Untapper],
    priced: &[PricedSink],
    pass: &SinkPass<'_>,
) -> bool {
    let obj = sink.obj;
    let leading = !obj.tapped;
    let more = sink.activations.saturating_sub(u32::from(leading));
    let pairs = match (leading, sink.adds_up) {
        (_, true) => more,
        (true, false) => 0,
        (false, false) => more.min(1),
    };
    let pairs = usize::try_from(pairs)
        .unwrap_or(usize::MAX)
        .min(MAX_FOLLOW_UP_CASTS);
    if pairs == 0 {
        return false;
    }
    let most_uses = u32::try_from(MAX_FOLLOW_UP_CASTS).unwrap_or(u32::MAX);
    let mut untaps: Vec<&Untapper> = untappers_of(ctx, obj, untappers)
        .into_iter()
        .flat_map(|untapper| {
            std::iter::repeat_n(
                untapper,
                usize::try_from(untapper.uses.min(most_uses)).unwrap_or(MAX_FOLLOW_UP_CASTS),
            )
        })
        .collect();
    untaps.sort_by_key(|untapper| untapper.cost.mana_value());
    let mut total = if leading {
        sink.mana.clone()
    } else {
        ManaCost::zero()
    };
    let mut used = vec![obj.id];
    let mut sequences: Vec<(ManaCost, Vec<ObjectId>)> = Vec::new();
    for untapper in untaps {
        if sequences.len() == pairs {
            break;
        }
        let next = sum_mana_costs([&total, &untapper.cost, &sink.mana]);
        if next.mana_value() > pass.reach {
            break;
        }
        if !fits_the_pass(ctx, pass, obj.id, &next) {
            continue;
        }
        total = next;
        if !used.contains(&untapper.source) {
            used.push(untapper.source);
        }
        sequences.push((total.clone(), used.clone()));
    }
    let Some((longest, _)) = sequences.last() else {
        return false;
    };
    sources_cannot_pay(ctx, ritual, obj.id, sink.index, longest, pass.available)
        || sequences.iter().rev().any(|(sequence, used)| {
            untaps_and_sinks_need_the_ritual(ctx, ritual, obj.id, sequence, used, priced, pass)
        })
}

/// Whether an untap `sequence` the sources pay alone needs the ritual
/// beside other `priced` sinks, taken as one more sink at that price: the
/// sinks that are none of the objects it `used`, the `{T}` permanent and its
/// untappers, which it spends. As for any set ([`priced_sets_need_the_ritual`]),
/// one with the sequence that costs more than the sources make and no more
/// than `reach` needs it ([`max_set_total`]), and so does one only the
/// ritual pays ([`some_set_only_the_ritual_pays`]).
fn untaps_and_sinks_need_the_ritual(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    object: ObjectId,
    sequence: &ManaCost,
    used: &[ObjectId],
    priced: &[PricedSink],
    pass: &SinkPass<'_>,
) -> bool {
    let mut set: Vec<PricedSink> = priced
        .iter()
        .filter(|sink| !used.contains(&sink.object))
        .cloned()
        .collect();
    if set.is_empty() {
        return false;
    }
    let room = pass.reach.saturating_sub(sequence.mana_value());
    let most = sequence
        .mana_value()
        .saturating_add(max_set_total(&set, room));
    let sources_make = if most > pass.available {
        ritual.capacity(ctx).max(pass.available)
    } else {
        pass.available
    };
    if most > sources_make {
        return true;
    }
    set.push(PricedSink {
        object,
        costs: vec![SinkPrice::unchanged(sequence.clone())],
        graveyard: GraveyardUse::Untouched,
        feeds_graveyard: false,
    });
    let required = set.len() - 1;
    some_set_only_the_ritual_pays(ctx, ritual, &set, sources_make, Some(required), pass)
}

/// Whether the AI's sources can't pay `total` for `object`'s ability
/// `index`: it is more than they make, or, within that, an auto-pay probe
/// fails or none is left in the budget, which keeps the ritual.
fn sources_cannot_pay(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    object: ObjectId,
    index: usize,
    total: &ManaCost,
    available: u32,
) -> bool {
    if total.mana_value() > ritual.capacity(ctx).max(available) {
        return true;
    }
    !ritual.probes.take(ctx)
        || !activation_mana_payable_now(ctx.state, ctx.ai_player, object, index, total)
}

/// CR 701.26b: `filter` read for a permanent that is untapped now and will
/// be tapped when an untapper names it, its first activation having tapped
/// it: a tapped property holds, and a filter that needs it untapped admits
/// nothing ([`tapped_reading`]).
fn as_if_tapped(filter: &TargetFilter) -> TargetFilter {
    match filter {
        TargetFilter::Typed(typed) => {
            let mut properties = Vec::with_capacity(typed.properties.len());
            for property in &typed.properties {
                match tapped_reading(property) {
                    TappedReading::Holds => {}
                    TappedReading::Fails => return TargetFilter::None,
                    TappedReading::Reads(property) => properties.push(property),
                }
            }
            let mut typed = typed.clone();
            typed.properties = properties;
            TargetFilter::Typed(typed)
        }
        TargetFilter::Not { filter } => TargetFilter::Not {
            filter: Box::new(as_if_tapped(filter)),
        },
        TargetFilter::And { filters } => TargetFilter::And {
            filters: filters.iter().map(as_if_tapped).collect(),
        },
        TargetFilter::Or { filters } => TargetFilter::Or {
            filters: filters.iter().map(as_if_tapped).collect(),
        },
        other => other.clone(),
    }
}

/// What a property of a filter says of a permanent that will be tapped
/// ([`as_if_tapped`]).
enum TappedReading {
    /// It holds whatever else is true of the permanent.
    Holds,
    /// It can't hold.
    Fails,
    /// It reads something else of the permanent: this property, any tapped
    /// status in it settled.
    Reads(FilterProp),
}

/// [`TappedReading`] of `property`: `Tapped` holds and `Untapped` fails;
/// `Not` turns its property's reading around; `AnyOf` holds when one of its
/// properties does, fails when every one does, and otherwise reads the
/// properties that don't fail. Tapped status inside a property that names
/// another object is that object's, so it is left as it is.
fn tapped_reading(property: &FilterProp) -> TappedReading {
    match property {
        FilterProp::Tapped => TappedReading::Holds,
        FilterProp::Untapped => TappedReading::Fails,
        FilterProp::Not { prop } => match tapped_reading(prop) {
            TappedReading::Holds => TappedReading::Fails,
            TappedReading::Fails => TappedReading::Holds,
            TappedReading::Reads(prop) => TappedReading::Reads(FilterProp::Not {
                prop: Box::new(prop),
            }),
        },
        FilterProp::AnyOf { props } => {
            let mut open = Vec::with_capacity(props.len());
            for prop in props {
                match tapped_reading(prop) {
                    TappedReading::Holds => return TappedReading::Holds,
                    TappedReading::Fails => {}
                    TappedReading::Reads(prop) => open.push(prop),
                }
            }
            if open.is_empty() {
                TappedReading::Fails
            } else {
                TappedReading::Reads(FilterProp::AnyOf { props: open })
            }
        }
        other => TappedReading::Reads(other.clone()),
    }
}

/// Whether a repeatable activation ([`SinkDemand::Repeatable`]) can be had
/// more times with the ritual than without it. With it: as often as `reach`,
/// its limit, and, when the ritual's output is all the mana left, `colors`
/// allow. Without it: as often as the sources pay. When they make enough by
/// count, an auto-pay probe of that many activations together settles it, so
/// a colour the sources lack still counts.
fn ritual_buys_another_activation(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    sink: &Sink,
    available: u32,
    reach: u32,
    colors: Option<&ManaSupply>,
) -> bool {
    let (SinkDemand::Repeatable { limit }, SinkSource::Activation { index, mana }) =
        (sink.demand, &sink.source)
    else {
        return false;
    };
    let each = mana.mana_value().max(1);
    let without_ritual = (available / each).min(limit);
    let with_ritual = colors.map_or(u32::MAX, |supply| supply.copies_covered(mana, None));
    let with_ritual = with_ritual.min(reach / each).min(limit);
    if with_ritual == 0 {
        return false;
    }
    if with_ritual > without_ritual {
        return true;
    }
    // The sources pay this many by count; the probe settles colour. It
    // builds at most `MAX_REPEATED_PROBE_TIMES` activations, so a count past
    // that, or a probe the assessment has no budget for, keeps the ritual.
    if with_ritual > MAX_REPEATED_PROBE_TIMES || !ritual.probes.take(ctx) {
        return true;
    }
    !activation_mana_payable_now(
        ctx.state,
        ctx.ai_player,
        sink.object,
        *index,
        &sum_mana_costs(std::iter::repeat_n(mana, with_ritual as usize)),
    )
}

/// The most activations [`ritual_buys_another_activation`] builds into one
/// cost for an auto-pay probe.
const MAX_REPEATED_PROBE_TIMES: u32 = 64;

/// The most repetitions [`repeated_activation_prices`] prices.
const MAX_REPEATED_ACTIVATION_PRICES: u32 = 32;

/// CR 602.5b: a repeatable activation ([`SinkDemand::Repeatable`]) taken two
/// up to `limit` times, as one price each, cheapest first: each fits `reach`
/// and, when the ritual's output is all the mana left, `colors`. At most
/// [`MAX_REPEATED_ACTIVATION_PRICES`] repetitions are priced. A set takes one
/// of them, or the activation once, beside its other sinks. Empty for any
/// other sink.
fn repeated_activation_prices(
    sink: &Sink,
    reach: u32,
    colors: Option<&ManaSupply>,
) -> Vec<ManaCost> {
    let (SinkDemand::Repeatable { limit }, SinkSource::Activation { mana, .. }) =
        (sink.demand, &sink.source)
    else {
        return Vec::new();
    };
    let each = mana.mana_value().max(1);
    let covered = colors.map_or(u32::MAX, |supply| supply.copies_covered(mana, None));
    let most = limit
        .min(reach / each)
        .min(covered)
        .min(MAX_REPEATED_ACTIVATION_PRICES);
    (2..=most)
        .map(|times| sum_mana_costs(std::iter::repeat_n(mana, times as usize)))
        .collect()
}

/// CR 702.21a: each opponent's permanent on the battlefield with ward that
/// asks for mana, with that mana. Every ward instance triggers on its own, so
/// a permanent's mana ward costs add up. Ward costs that are not mana (life,
/// a discard) are left to the targeting gate.
///
/// `None` when the assessment runs out of time.
fn warded_opposing_permanents(ctx: &PolicyContext<'_>) -> Option<HashMap<ObjectId, ManaCost>> {
    let mut warded = HashMap::new();
    for obj in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|obj| players::is_opponent(ctx.state, obj.controller, ctx.ai_player))
    {
        if ctx.deadline_expired() {
            return None;
        }
        let parts: Vec<&ManaCost> = obj
            .keywords
            .iter()
            .filter_map(|keyword| match keyword {
                Keyword::Ward(ward) => Some(ward),
                _ => None,
            })
            .flat_map(ward_mana_parts)
            .collect();
        let ward = sum_mana_costs(parts);
        if ward.mana_value() > 0 {
            warded.insert(obj.id, ward);
        }
    }
    Some(warded)
}

/// The mana parts of a ward cost. Waterbend may also tap artifacts and
/// creatures for its generic mana, so counting it as mana can over-state the
/// payment: the stand-down direction.
fn ward_mana_parts(ward: &WardCost) -> Vec<&ManaCost> {
    match ward {
        WardCost::Mana(mana) | WardCost::Waterbend(mana) => vec![mana],
        WardCost::Compound(parts) => parts.iter().flat_map(ward_mana_parts).collect(),
        WardCost::Blight(_)
        | WardCost::PayLife(_)
        | WardCost::PayLifeEqualToPower
        | WardCost::Discard { .. }
        | WardCost::Sacrifice { .. }
        | WardCost::GetPlayerCounters { .. } => Vec::new(),
    }
}

/// CR 702.21a: `base`, the sink's own price, with the mana ward of each
/// permanent in `warded` the sink can target paid too, for the distinct
/// totals that fit `reach` and `colors`. None for a spell that can't be
/// countered. The targets come from the
/// activation, or the card's spell abilities; an alternative cast reads both
/// faces, since the engine does not say which one it casts, an over-statement
/// that only keeps the ritual.
///
/// `None` when the assessment runs out of time, or past [`MAX_WARD_PRICES`]
/// distinct totals: the ritual is kept.
fn ward_prices(
    ctx: &PolicyContext<'_>,
    sink: &Sink,
    base: &ManaCost,
    warded: &HashMap<ObjectId, ManaCost>,
    reach: u32,
    colors: Option<&ManaSupply>,
) -> Option<Vec<ManaCost>> {
    if warded.is_empty() {
        return Some(Vec::new());
    }
    let Some(obj) = ctx.state.objects.get(&sink.object) else {
        return Some(Vec::new());
    };
    // Ward counters the spell unless its price is paid; a spell that can't be
    // countered (CR 101.2) pays nothing.
    let is_spell = matches!(
        sink.source,
        SinkSource::Spell { .. } | SinkSource::Kicked { .. } | SinkSource::AlternativeCast { .. }
    );
    if is_spell && !spell_can_be_countered(ctx.state, obj.id) {
        return Some(Vec::new());
    }
    let abilities: Vec<&AbilityDefinition> = match &sink.source {
        SinkSource::Activation { index, .. } | SinkSource::ActivationThenFollowUp { index, .. } => {
            obj.abilities.get(*index).into_iter().collect()
        }
        SinkSource::Spell { .. } | SinkSource::Kicked { .. } => obj.abilities.iter().collect(),
        SinkSource::AlternativeCast { .. } => obj
            .abilities
            .iter()
            .chain(obj.back_face.iter().flat_map(|face| face.abilities.iter()))
            .collect(),
        // CR 116.2: a special action targets nothing.
        SinkSource::SpecialAction { .. } => Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut prices: Vec<ManaCost> = Vec::new();
    for ability in abilities {
        if !matches!(
            sink.source,
            SinkSource::Activation { .. } | SinkSource::ActivationThenFollowUp { .. }
        ) && ability.kind != AbilityKind::Spell
        {
            continue;
        }
        for effect in collect_chain_effects(ability) {
            let Some(filter) = extract_target_filter_from_effect(effect) else {
                continue;
            };
            for target in find_legal_targets(ctx.state, filter, ctx.ai_player, obj.id) {
                if ctx.deadline_expired() {
                    return None;
                }
                let TargetRef::Object(id) = target else {
                    continue;
                };
                let Some(ward) = warded.get(&id).filter(|_| seen.insert(id)) else {
                    continue;
                };
                let total = sum_mana_costs([base, ward]);
                let fits = total.mana_value() <= reach
                    && colors.is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, &total));
                if fits && !prices.contains(&total) {
                    if prices.len() == MAX_WARD_PRICES {
                        return None;
                    }
                    prices.push(total);
                }
            }
        }
    }
    Some(prices)
}

/// The most distinct ward totals [`ward_prices`] collects for one sink.
const MAX_WARD_PRICES: usize = 16;

/// Whether the AI can pay `price` for `sink` now: an activation through the
/// engine's activation-cost authority, a spell through its cast-cost one. A
/// probe the assessment has no budget for reads as unpayable, which keeps
/// the ritual.
fn sink_price_payable_now(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    sink: &Sink,
    price: &ManaCost,
) -> bool {
    if !ritual.probes.take(ctx) {
        return false;
    }
    match &sink.source {
        SinkSource::Activation { index, .. } | SinkSource::ActivationThenFollowUp { index, .. } => {
            activation_mana_payable_now(ctx.state, ctx.ai_player, sink.object, *index, price)
        }
        SinkSource::Spell { .. }
        | SinkSource::Kicked { .. }
        | SinkSource::AlternativeCast { .. }
        | SinkSource::SpecialAction { .. } => {
            can_pay_cost_after_auto_tap(ctx.state, ctx.ai_player, sink.object, price)
        }
    }
}

/// Whether `player` can pay `mana` for `source`'s activated ability `index`
/// now. CR 602.2b + CR 601.2g: mana abilities are activated before costs are
/// paid, so a source whose activation cost taps it cannot also tap for that
/// mana; one that only sacrifices itself can.
pub(super) fn activation_mana_payable_now(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    index: usize,
    mana: &ManaCost,
) -> bool {
    let taps_itself = activation_cost_before_target_selection(state, player, source, index)
        .is_some_and(|cost| cost.categories().contains(&CostCategory::TapsSelf));
    let excluded = if taps_itself {
        HashSet::from([source])
    } else {
        HashSet::new()
    };
    can_pay_ability_mana_cost_after_auto_tap_excluding(
        state,
        player,
        source,
        Some(index),
        mana,
        &excluded,
    )
}

/// A live sink the engine offers now, with the prices it can be had for now:
/// its effective cost, then its extra prices ([`Sink::extra_prices`]), its
/// repeated activations ([`repeated_activation_prices`]) and its ward
/// prices ([`ward_prices`]). A card off the battlefield is one priced sink
/// however it is cast or activated. A set takes at most one price per sink.
#[derive(Clone)]
struct PricedSink {
    object: ObjectId,
    costs: Vec<SinkPrice>,
    graveyard: GraveyardUse,
    /// Whether one of the card's uses can put it into the AI's graveyard
    /// ([`sink_feeds_the_graveyard`]), whichever price a set takes it at.
    feeds_graveyard: bool,
}

/// CR 601.2f: what a sink costs now, after cost increases and reductions: an
/// activation's or alternative cast's own cost, or the engine's displayed
/// cost of a spell, which a cost reducer can bring below its printed cost.
fn effective_sink_cost(ctx: &PolicyContext<'_>, sink: &Sink) -> ManaCost {
    let cost = match &sink.source {
        SinkSource::Activation { mana, .. }
        | SinkSource::ActivationThenFollowUp { mana, .. }
        | SinkSource::Kicked { mana }
        | SinkSource::AlternativeCast { mana }
        | SinkSource::SpecialAction { mana, .. } => Some(mana.clone()),
        SinkSource::Spell { .. } => ctx
            .state
            .objects
            .get(&sink.object)
            .map(|obj| spell_cost_now(ctx, obj)),
    };
    match cost {
        Some(cost @ ManaCost::Cost { .. }) => cost,
        _ => ManaCost::generic(sink.mana_value),
    }
}

/// How many prices [`some_set_only_the_ritual_pays`] combines, and how many
/// auto-pay probes it may spend.
const SUBSET_PROBE_PRICES: usize = 8;
const SUBSET_PROBE_LIMIT: usize = 16;

/// Whether some set of two or more of `live`, each at one of its prices and
/// with the `required` one among them when given, costs no more than
/// `reach` by mana value once the ritual has resolved
/// ([`set_price`]), is not payable now (it costs more than `sources_make`,
/// or the sources cannot pay it), and is payable at its price after the
/// ritual once the ritual has been cast and its output added (CR 601.2h).
/// Two cases. By colour: with three {R}{R} spells on two untapped red
/// sources and two untapped blue sources, any two of them need
/// {R}{R}{R}{R}, which a ritual adding {R}{R}{R} pays and the sources do
/// not, while one adding {B}{B}{B} pays neither. By count:
/// `sources_make` can be [`RitualCast::capacity`], which over-states what a
/// sacrifice source or restricted mana pays, so a set it covers is probed
/// rather than taken as payable.
///
/// The probe with the ritual adds its output, and that of any burst chained
/// beside it ([`SinkPass`]), to the pool and pays their costs beside the set,
/// so the output may pay the ritual's own cost: an over-statement of what it
/// unlocks, the stand-down direction. Checks every
/// sink's own cost before any extra price and smallest sets first. A search
/// that can't finish keeps the ritual: more than [`SUBSET_PROBE_PRICES`]
/// prices, more than [`SUBSET_PROBE_LIMIT`] probes, or the assessment's probe
/// budget or time ([`ProbeBudget`]) running out.
fn some_set_only_the_ritual_pays(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    live: &[PricedSink],
    sources_make: u32,
    required: Option<usize>,
    pass: &SinkPass<'_>,
) -> bool {
    let reach = pass.reach;
    let fuel = graveyard_fuel(ctx, ritual);
    let mut prices: Vec<(usize, usize, &SinkPrice)> = live
        .iter()
        .enumerate()
        .flat_map(|(sink, priced)| {
            priced
                .costs
                .iter()
                .enumerate()
                .map(move |(option, cost)| (sink, option, cost))
        })
        .collect();
    if prices.len() > SUBSET_PROBE_PRICES {
        return true;
    }
    // Stable: every sink's own cost (option 0) ahead of its extra prices.
    prices.sort_by_key(|(_, option, _)| *option);
    let prices: Vec<(usize, &SinkPrice)> = prices
        .into_iter()
        .map(|(sink, _, cost)| (sink, cost))
        .collect();
    let chosen = |mask: u32| {
        prices
            .iter()
            .enumerate()
            .filter(move |(index, _)| mask & (1 << index) != 0)
            .map(|(_, price)| *price)
    };
    let mut sets: Vec<(u32, SinkPrice)> = (1u32..(1 << prices.len()))
        .filter_map(|mask| {
            let sinks: Vec<usize> = chosen(mask).map(|(sink, _)| sink).collect();
            let distinct = sinks
                .iter()
                .enumerate()
                .all(|(index, sink)| !sinks[..index].contains(sink));
            let lacks_required = required.is_some_and(|required| !sinks.contains(&required));
            if sinks.len() < 2 || !distinct || lacks_required {
                return None;
            }
            let set: Vec<(&PricedSink, &SinkPrice)> = chosen(mask)
                .map(|(sink, price)| (&live[sink], price))
                .collect();
            let price = set_price(ctx, &set, fuel);
            (price.after.mana_value() <= reach).then_some((mask, price))
        })
        .collect();
    sets.sort_by_key(|(mask, _)| mask.count_ones());
    let mut probes = SUBSET_PROBE_LIMIT;
    for (mask, SinkPrice { before, after, .. }) in sets {
        let (first, _) = chosen(mask).next().expect("a set of two or more");
        let source = live[first].object;
        if before.mana_value() <= sources_make {
            let Some(left) = probes.checked_sub(1) else {
                return true;
            };
            probes = left;
            if !ritual.probes.take(ctx) {
                return true;
            }
            if can_pay_cost_after_auto_tap(ctx.state, ctx.ai_player, source, &before) {
                continue;
            }
        }
        let Some(left) = probes.checked_sub(1) else {
            return true;
        };
        probes = left;
        if payable_with_the_bursts(ctx, ritual, pass, source, &after) {
            return true;
        }
    }
    false
}

/// What a set of prices costs before and after the ritual. CR 702.66a: its
/// delve prices share one graveyard, so their cards pay at most the delve
/// prices' generic mana together, and at most as many as are there: `fuel`,
/// less every card of the set that is there itself and the AI's, since
/// casting or activating it moves it. Before the ritual that is what is
/// there now. After it, `fuel` counts what the ritual adds
/// ([`ritual_graveyard_cards`]), and each card of the set that its use can
/// put there ([`PricedSink::feeds_graveyard`]) is one more, since it can go
/// there before a delve spell is cast; a delve instant or sorcery can't
/// feed itself, so when every delve card of the set is one, one of them is
/// not counted. That is an upper bound, the stand-down direction.
fn set_price(
    ctx: &PolicyContext<'_>,
    set: &[(&PricedSink, &SinkPrice)],
    fuel: GraveyardFuel,
) -> SinkPrice {
    let delving: Vec<(&PricedSink, &SinkPrice)> = set
        .iter()
        .filter_map(|(sink, price)| price.undelved.as_deref().map(|undelved| (*sink, undelved)))
        .collect();
    if delving.is_empty() {
        return SinkPrice {
            before: sum_mana_costs(set.iter().map(|(_, price)| &price.before)),
            after: sum_mana_costs(set.iter().map(|(_, price)| &price.after)),
            undelved: None,
        };
    }
    let card = |sink: &PricedSink| ctx.state.objects.get(&sink.object);
    let count = |cards: usize| u32::try_from(cards).unwrap_or(u32::MAX);
    let in_graveyard = count(
        set.iter()
            .filter(|(sink, _)| {
                card(sink)
                    .is_some_and(|card| card.zone == Zone::Graveyard && card.owner == ctx.ai_player)
            })
            .count(),
    );
    let delve_resolving = delving
        .iter()
        .filter(|(sink, _)| sink.feeds_graveyard)
        .count();
    let other_resolving = set
        .iter()
        .filter(|(sink, price)| price.undelved.is_none() && sink.feeds_graveyard)
        .count();
    let delve_resolving = if delve_resolving == delving.len() {
        delve_resolving.saturating_sub(1)
    } else {
        delve_resolving
    };
    let entering = count(other_resolving.saturating_add(delve_resolving));
    let side = |pick: fn(&SinkPrice) -> &ManaCost, cards: u32| {
        let total = sum_mana_costs(
            set.iter()
                .filter(|(_, price)| price.undelved.is_none())
                .map(|(_, price)| pick(price))
                .chain(delving.iter().map(|(_, undelved)| pick(undelved))),
        );
        let delvable = delving
            .iter()
            .map(|(_, undelved)| generic_mana(pick(undelved)))
            .fold(0u32, u32::saturating_add);
        less_generic(&total, delvable.min(cards.saturating_sub(in_graveyard)))
    };
    SinkPrice {
        before: side(|price| &price.before, fuel.before),
        after: side(|price| &price.after, fuel.after.saturating_add(entering)),
        undelved: None,
    }
}

/// The cards in the AI's graveyard now, and once the ritual has resolved
/// ([`ritual_graveyard_cards`]).
fn graveyard_fuel(ctx: &PolicyContext<'_>, ritual: &RitualCast) -> GraveyardFuel {
    let before = u32::try_from(ctx.state.graveyard_of(ctx.ai_player).len()).unwrap_or(u32::MAX);
    GraveyardFuel {
        before,
        after: before.saturating_add(ritual_graveyard_cards(ctx, ritual)),
    }
}

/// The cards casting the ritual adds to the AI's graveyard, at most: the
/// ritual itself when it is the AI's card going there (CR 608.2n), and the
/// AI's cards its costs sacrifice or discard
/// ([`RitualCast::cost_cards_into_graveyard`]).
fn ritual_graveyard_cards(ctx: &PolicyContext<'_>, ritual: &RitualCast) -> u32 {
    u32::from(ritual_joins_the_graveyard(ctx, ritual))
        .saturating_add(ritual.cost_cards_into_graveyard(ctx))
}

/// Whether the ritual, resolving, is one more card in the AI's graveyard
/// (CR 608.2n): it is the AI's, and not there already.
fn ritual_joins_the_graveyard(ctx: &PolicyContext<'_>, ritual: &RitualCast) -> bool {
    ctx.state
        .objects
        .get(&ritual.id)
        .is_some_and(|card| card.owner == ctx.ai_player && card.zone != Zone::Graveyard)
}

/// Whether using `sink` can put its card into the AI's graveyard from
/// elsewhere: an instant or sorcery of the AI's cast from off the
/// battlefield resolves into it (CR 608.2n), and an activation of an AI
/// card that discards it (CR 701.9a: cycling, CR 702.29a) or sacrifices it
/// (CR 701.21a) puts it there, unless it is a token (CR 111.7).
fn sink_feeds_the_graveyard(ctx: &PolicyContext<'_>, sink: &Sink) -> bool {
    let Some(card) = ctx.state.objects.get(&sink.object) else {
        return false;
    };
    if card.owner != ctx.ai_player || card.zone == Zone::Graveyard || card.is_token {
        return false;
    }
    match &sink.source {
        SinkSource::Activation { index, .. } | SinkSource::ActivationThenFollowUp { index, .. } => {
            activation_cost_before_target_selection(ctx.state, ctx.ai_player, card.id, *index)
                .is_some_and(|cost| cost_puts_source_into_graveyard(&cost))
        }
        SinkSource::Spell { .. }
        | SinkSource::Kicked { .. }
        | SinkSource::AlternativeCast { .. } => {
            card.zone != Zone::Battlefield
                && (card.card_types.core_types.contains(&CoreType::Instant)
                    || card.card_types.core_types.contains(&CoreType::Sorcery))
        }
        // Turned face up, foretold into exile, or put onto the battlefield.
        SinkSource::SpecialAction { .. } => false,
    }
}

/// Whether paying `cost` may put its source into its owner's graveyard:
/// discarding it (CR 701.9a) or sacrificing it (CR 701.21a). Any arm of a
/// choice counts, the stand-down direction.
fn cost_puts_source_into_graveyard(cost: &AbilityCost) -> bool {
    match cost {
        AbilityCost::Discard { self_scope, .. } => self_scope.is_source_card(),
        AbilityCost::Sacrifice(sacrifice) => matches!(sacrifice.target, TargetFilter::SelfRef),
        AbilityCost::Composite { costs } | AbilityCost::OneOf { costs } => {
            costs.iter().any(cost_puts_source_into_graveyard)
        }
        AbilityCost::PerCounter { base, .. } => cost_puts_source_into_graveyard(base),
        AbilityCost::Mana { .. }
        | AbilityCost::ManaDynamic { .. }
        | AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::Exile { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::ReturnToHand { .. }
        | AbilityCost::Unattach
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::NinjutsuFamily { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => false,
    }
}

/// CR 106.4 + CR 601.2h: whether `cost` and what the ritual and the bursts
/// chained beside it cost ([`SinkPass`]) are payable together once their
/// output is in the AI's pool. No more of each type goes in than the costs
/// could spend, nor more than [`MAX_RITUAL_POOL_UNITS`].
fn payable_with_the_bursts(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    pass: &SinkPass<'_>,
    source: ObjectId,
    cost: &ManaCost,
) -> bool {
    let both = sum_mana_costs([cost, pass.cost]);
    let spendable = both.mana_value().min(MAX_RITUAL_POOL_UNITS);
    // A probe the assessment has no budget for, or a state too large to
    // copy, is taken to need the ritual.
    if !ritual.probes.take(ctx) {
        return true;
    }
    let Some(mut with_output) = bounded_state_copy(ctx.state) else {
        return true;
    };
    let Some(player) = with_output.players.get_mut(ctx.ai_player.0 as usize) else {
        return false;
    };
    for mana_type in ManaType::ALL {
        for _ in 0..pass.output.0[mana_type as usize].min(spendable) {
            player
                .mana_pool
                .add(ManaUnit::new(mana_type, ritual.id, false, Vec::new()));
        }
    }
    can_pay_cost_after_auto_tap(&with_output, ctx.ai_player, source, &both)
}

/// The most mana of one type [`payable_with_the_bursts`] puts in the pool.
const MAX_RITUAL_POOL_UNITS: u32 = 256;

/// The most distinct totals [`max_set_total`] tracks before it stops.
const SUBSET_TOTAL_LIMIT: usize = 4096;

/// The largest total without the ritual that some set of `sinks` costs by
/// mana value, each at one of its prices, among the sets that cost no more
/// than `reach` once the ritual has resolved ([`SinkPrice`]): a subset-sum.
/// When every sink's dearest price that fits adds up within `reach`, that
/// sum is it. Otherwise the totals after the ritual are tracked, each with
/// the largest total before it; past [`SUBSET_TOTAL_LIMIT`] of them the
/// answer is taken as `u32::MAX`, beyond any sources, which keeps the
/// ritual.
fn max_set_total(sinks: &[PricedSink], reach: u32) -> u32 {
    let value = |cost: &ManaCost| cost.mana_value();
    let dearest_fitting = |priced: &PricedSink| {
        priced
            .costs
            .iter()
            .filter(|price| value(&price.after) <= reach)
            .max_by_key(|price| (value(&price.before), std::cmp::Reverse(value(&price.after))))
            .map_or((0, 0), |price| (value(&price.before), value(&price.after)))
    };
    let all_dearest = sinks.iter().map(dearest_fitting).try_fold(
        (0u32, 0u32),
        |(before, after), (cost_before, cost_after)| {
            Some((
                before.saturating_add(cost_before),
                after.checked_add(cost_after)?,
            ))
        },
    );
    if let Some((before, _)) = all_dearest.filter(|&(_, after)| after <= reach) {
        return before;
    }
    // Each total after the ritual, with the largest total before it.
    let mut totals: Vec<(u32, u32)> = vec![(0, 0)];
    for priced in sinks {
        let mut next = totals.clone();
        for price in &priced.costs {
            next.extend(totals.iter().filter_map(|&(after, before)| {
                let after = after
                    .checked_add(value(&price.after))
                    .filter(|&total| total <= reach)?;
                Some((after, before.saturating_add(value(&price.before))))
            }));
        }
        // A total that costs more after the ritual and no more before it
        // adds nothing.
        next.sort_unstable_by_key(|&(after, before)| (after, std::cmp::Reverse(before)));
        let mut most_before = None;
        next.retain(|&(_, before)| {
            let larger = most_before.is_none_or(|most| before > most);
            if larger {
                most_before = Some(before);
            }
            larger
        });
        if next.len() > SUBSET_TOTAL_LIMIT {
            return u32::MAX;
        }
        totals = next;
    }
    totals.iter().map(|&(_, before)| before).max().unwrap_or(0)
}

/// Whether activating `obj`'s ability `index` spends the card from off the
/// battlefield (cycling it, discarding or exiling it) while the seat holds
/// it for a combo, so it is not activated for what the ritual makes.
fn activation_spends_a_held_card(ctx: &PolicyContext<'_>, obj: &GameObject, index: usize) -> bool {
    obj.zone != Zone::Battlefield
        && ctx
            .context
            .pursuit
            .holds(ctx.state, ctx.ai_player, &obj.name)
        && activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index)
            .is_some_and(|cost| cost_spends_source(&cost))
}

/// See [`sink_needing_the_ritual`]: a spell is live unless it is reactive
/// with nothing to answer in `combat`, or held for a combo. An activation is
/// live unless it spends a card held for a combo from off the battlefield
/// ([`cost_spends_source`]: cycling it, discarding or exiling it): that uses
/// the card up as a cast would.
fn sink_is_live(ctx: &PolicyContext<'_>, ritual: &RitualCast, sink: &Sink) -> bool {
    let Some(obj) = ctx.state.objects.get(&sink.object) else {
        return false;
    };
    if let SinkSource::Activation { index, .. } | SinkSource::ActivationThenFollowUp { index, .. } =
        &sink.source
    {
        return !activation_spends_a_held_card(ctx, obj, *index);
    }
    // An alternative cast was judged on the face it casts
    // ([`drop_idle_alternative_casts`]). Out of time, the spell is taken to
    // be live; no veto follows ([`assess_sinks`]).
    if matches!(
        sink.source,
        SinkSource::Spell { .. } | SinkSource::Kicked { .. }
    ) && spell_is_idle(ctx, ritual, obj) == Some(true)
    {
        return false;
    }
    !ctx.context
        .pursuit
        .holds(ctx.state, ctx.ai_player, &obj.name)
}

/// Whether the engine offers this sink as a legal action in the current
/// decision — i.e. it can be cast or activated now, without the ritual. A
/// probe the assessment has no budget for reads as not offered.
fn sink_offered_now(ctx: &PolicyContext<'_>, ritual: &RitualCast, sink: &Sink) -> bool {
    match &sink.source {
        SinkSource::Activation { index, .. } => ctx.decision.candidates.iter().any(|candidate| {
            matches!(
                &candidate.action,
                GameAction::ActivateAbility { source_id, ability_index, .. }
                    if *source_id == sink.object && ability_index == index
            )
        }),
        // Its total is one the sources can't pay now.
        SinkSource::ActivationThenFollowUp { .. } => false,
        SinkSource::Spell { offered } => *offered,
        // CR 601.2b + CR 715.3: the engine offers one cast per card and the
        // face, method, and optional costs are chosen as it is cast, so the
        // offer alone does not say this cost is payable.
        SinkSource::Kicked { mana } | SinkSource::AlternativeCast { mana } => {
            cast_offered_now(ctx, sink.object)
                && ritual.probes.take(ctx)
                && can_pay_cost_after_auto_tap(ctx.state, ctx.ai_player, sink.object, mana)
        }
        // The engine offers a special action only when its cost is payable.
        SinkSource::SpecialAction { action, .. } => ctx
            .decision
            .candidates
            .iter()
            .any(|candidate| action.offered_by(&candidate.action, sink.object)),
    }
}

/// Whether the engine offers a cast of `object` right now.
fn cast_offered_now(ctx: &PolicyContext<'_>, object: ObjectId) -> bool {
    ctx.decision.candidates.iter().any(|candidate| {
        is_cast_family_action(&candidate.action) && candidate.action.source_object() == Some(object)
    })
}

/// The costs paid together as one: their coloured pips and generic summed.
pub(super) fn sum_mana_costs<'a>(costs: impl IntoIterator<Item = &'a ManaCost>) -> ManaCost {
    let mut shards = Vec::new();
    let mut generic = 0u32;
    for cost in costs {
        if let ManaCost::Cost {
            shards: pips,
            generic: amount,
        } = cost
        {
            shards.extend(pips.iter().cloned());
            generic = generic.saturating_add(*amount);
        }
    }
    ManaCost::Cost { shards, generic }
}

/// CR 601.2f: what a spell's own cast costs now, after cost increases and
/// reductions (the engine's displayed cost), else its printed cost.
pub(super) fn spell_cost_now(ctx: &PolicyContext<'_>, obj: &GameObject) -> ManaCost {
    display_spell_cost(ctx.state, ctx.ai_player, obj.id).unwrap_or_else(|| obj.mana_cost.clone())
}

/// Mana a ritual leaves in the pool, by type (CR 106.1b order: W, U, B, R, G,
/// C). A supply, not a payment solve: it answers whether coloured pips can be
/// matched to it, never which source pays what.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ManaSupply([u32; 6]);

impl ManaSupply {
    fn add(&mut self, mana_type: ManaType, count: u32) {
        let slot = &mut self.0[mana_type as usize];
        *slot = slot.saturating_add(count);
    }

    fn add_supply(&mut self, other: &ManaSupply) {
        for mana_type in ManaType::ALL {
            self.add(mana_type, other.0[mana_type as usize]);
        }
    }

    fn total(&self) -> u32 {
        self.0
            .iter()
            .fold(0u32, |sum, count| sum.saturating_add(*count))
    }

    /// CR 601.2h: takes `cost` out of this supply when which mana pays it is
    /// forced: each pip of one type from that type, then the generic and
    /// hybrid pips from the one type left, or from everything left when they
    /// take it all. CR 107.4e: a hybrid pip is paid only with a type it
    /// names, so every type it would be paid from must be one. `false`, the
    /// supply unchanged, when a choice between types remains, the supply is
    /// short, a hybrid pip can't take the type left, or a pip is paid other
    /// than with one mana (Phyrexian, `{2/W}`, `{X}`).
    fn spend_exact(&mut self, cost: &ManaCost) -> bool {
        let ManaCost::Cost { shards, generic } = cost else {
            return matches!(cost, ManaCost::NoCost);
        };
        let mut left = *self;
        let mut flexible = *generic;
        let mut hybrids: Vec<ManaTypeSet> = Vec::new();
        for shard in shards {
            let Some(types) = shard.single_mana_payment_types() else {
                return false;
            };
            let mut accepted = types.iter();
            match (accepted.next(), accepted.next()) {
                (Some(mana_type), None) => {
                    let slot = &mut left.0[mana_type as usize];
                    let Some(rest) = slot.checked_sub(1) else {
                        return false;
                    };
                    *slot = rest;
                }
                _ => {
                    hybrids.push(types);
                    flexible = flexible.saturating_add(1);
                }
            }
        }
        if flexible > 0 {
            let kinds: ManaTypeSet = ManaType::ALL
                .into_iter()
                .filter(|&mana_type| left.0[mana_type as usize] > 0)
                .collect();
            if !hybrids.iter().all(|&types| kinds.is_subset_of(types)) {
                return false;
            }
            let mut kinds_left = kinds.iter();
            match (kinds_left.next(), kinds_left.next()) {
                _ if left.total() == flexible => left = ManaSupply::default(),
                (Some(only), None) => {
                    let slot = &mut left.0[only as usize];
                    let Some(rest) = slot.checked_sub(flexible) else {
                        return false;
                    };
                    *slot = rest;
                }
                _ => return false,
            }
        }
        *self = left;
        true
    }

    /// CR 106.4: mana already floating stays in the pool for the follow-up.
    /// Restricted floating mana is counted as unrestricted, the stand-down
    /// direction.
    fn add_pool(&mut self, state: &GameState, player: PlayerId) {
        let Some(pool) = state.players.get(player.0 as usize).map(|p| &p.mana_pool) else {
            return;
        };
        for mana_type in ManaType::ALL {
            self.add(mana_type, pool.count_color(mana_type) as u32);
        }
    }

    /// Whether the coloured and colourless pips of `cost` can each take a
    /// distinct mana of this supply (CR 601.2h; generic mana is the reach
    /// check's job). Hall's condition over the six mana types: for every set
    /// of types, the pips that accept only types in that set must not
    /// outnumber the supply of those types. Exact for this bipartite shape and
    /// a fixed 64-subset walk per card.
    ///
    /// When `permission` applies (CR 609.4b), each single-mana pip allowed by
    /// the concession may be paid with any mana type: `AnyColor` relaxes
    /// coloured pips but not `{C}` (CR 106.1a), while `AnyTypeOrColor` also
    /// relaxes `{C}` (CR 118.14).
    ///
    /// A pip whose payment is not one mana of a named type (Phyrexian life,
    /// {2/W}'s two generic, {S}, {Z}, {X}) is left out: it may be paid another
    /// way, so leaving it out over-states what is castable — the stand-down
    /// direction.
    fn covers_pips(&self, cost: &ManaCost, permission: Option<ManaSpendPermission>) -> bool {
        self.copies_covered(cost, permission) >= 1
    }

    /// How many copies of `cost` paid together the supply's types cover:
    /// for every set of types, the pips only those types can pay, times the
    /// copies, are no more than the supply of those types.
    fn copies_covered(&self, cost: &ManaCost, permission: Option<ManaSpendPermission>) -> u32 {
        let ManaCost::Cost { shards, .. } = cost else {
            return u32::MAX;
        };
        let all_types: ManaTypeSet = ManaType::ALL.into_iter().collect();
        let pips: Vec<ManaTypeSet> = shards
            .iter()
            .filter_map(|shard| {
                let types = shard.single_mana_payment_types()?;
                if permission.is_some_and(|perm| {
                    types
                        .iter()
                        .any(|required| perm.allows_payment_as(required))
                }) {
                    Some(all_types)
                } else {
                    Some(types)
                }
            })
            .collect();
        if pips.is_empty() {
            return u32::MAX;
        }
        (1u8..64)
            .map(|mask| {
                let types = ManaType::ALL
                    .into_iter()
                    .enumerate()
                    .filter(|(index, _)| mask & (1 << index) != 0)
                    .fold(ManaTypeSet::EMPTY, |set, (_, mana_type)| {
                        set.with(mana_type)
                    });
                let demand = pips.iter().filter(|pip| pip.is_subset_of(types)).count() as u32;
                let supply = types.iter().fold(0u32, |sum, mana_type| {
                    sum.saturating_add(self.0[mana_type as usize])
                });
                supply.checked_div(demand).unwrap_or(u32::MAX)
            })
            .min()
            .unwrap_or(u32::MAX)
    }
}

/// What a spell's unconditional chain adds, by type, or `None` when any
/// `Effect::Mana` in that chain is not a fixed colour list.
///
/// Only `AbilityKind::Spell` chains count — the same abilities `is_ritual_parts`
/// classified on. `ManaProduction::Fixed` is the one variant whose output is a
/// card-local constant; every other variant carries a `QuantityExpr` or a player
/// choice, so the fold stands down rather than guessing.
///
/// Multiple `Fixed` producers are summed. `collect_chain_effects` walks the
/// unconditional chain only (CR 601.2b: no mode is chosen yet at cast time), so
/// a conditional second half (a threshold "instead" parses as a
/// `sub_ability`) is double-counted — over-counting reach only makes a hand
/// card look reachable, which is the stand-down direction.
fn fixed_mana_output(abilities: &[AbilityDefinition]) -> Option<ManaSupply> {
    let mut supply = ManaSupply::default();
    for ability in abilities.iter().filter(|a| a.kind == AbilityKind::Spell) {
        for effect in collect_chain_effects(ability) {
            let Effect::Mana { produced, .. } = effect else {
                continue;
            };
            let ManaProduction::Fixed { colors, .. } = produced else {
                return None;
            };
            for color in colors {
                supply.add(ManaType::from(*color), 1);
            }
        }
    }
    Some(supply)
}

/// One "until end of turn, [permanents] gain '[cost]: Add [mana].'" grant:
/// which permanents gain the mana ability and what one activation adds.
struct TemporaryManaGrant<'a> {
    affected: &'a TargetFilter,
    per_activation: ManaSupply,
}

/// Card-local class check for a temporary mana-ability grant spell ("Until
/// end of turn, lands you control gain 'Sacrifice this land: Add {B}.'"):
/// an instant or sorcery whose every spell instruction, in each branch and
/// mode it may take (CR 608.2c + CR 700.2), is a `GenericEffect` lasting
/// until end of turn (CR 514.2 + CR 611.2a) whose
/// every static only grants mana abilities (CR 605.1a) with a fixed colour
/// list. Such a spell is a ritual whose output is the permanents it grants to,
/// so the same sink question applies. `None` for anything else, including a
/// grant with any other modification or a variable output.
fn temporary_mana_grant_parts(spell: &GameObject) -> Option<Vec<TemporaryManaGrant<'_>>> {
    if !spell
        .card_types
        .core_types
        .iter()
        .any(|core_type| matches!(core_type, CoreType::Instant | CoreType::Sorcery))
    {
        return None;
    }
    let mut grants = Vec::new();
    for ability in spell
        .abilities
        .iter()
        .filter(|a| a.kind == AbilityKind::Spell)
    {
        // Grants in branches that can't all happen are summed: an
        // over-count, the stand-down direction.
        for effect in collect_scoped_effects(ability, AbilityScope::Potential) {
            let Effect::GenericEffect {
                static_abilities,
                duration,
                ..
            } = effect
            else {
                return None;
            };
            let lasts_the_turn = matches!(duration, Some(Duration::UntilEndOfTurn))
                || duration.is_none() && matches!(ability.duration, Some(Duration::UntilEndOfTurn));
            if !lasts_the_turn {
                return None;
            }
            for definition in static_abilities {
                let affected = definition.affected.as_ref()?;
                let mut per_activation = ManaSupply::default();
                for modification in &definition.modifications {
                    let ContinuousModification::GrantAbility {
                        definition: granted,
                    } = modification
                    else {
                        return None;
                    };
                    if !is_mana_ability(granted) {
                        return None;
                    }
                    let output = fixed_mana_output_of_chain(granted)?;
                    for mana_type in ManaType::ALL {
                        per_activation.add(mana_type, output.0[mana_type as usize]);
                    }
                }
                grants.push(TemporaryManaGrant {
                    affected,
                    per_activation,
                });
            }
        }
    }
    (!grants.is_empty()).then_some(grants)
}

/// [`fixed_mana_output`] for one ability's chain of any kind.
fn fixed_mana_output_of_chain(ability: &AbilityDefinition) -> Option<ManaSupply> {
    let mut supply = ManaSupply::default();
    for effect in collect_chain_effects(ability) {
        let Effect::Mana { produced, .. } = effect else {
            continue;
        };
        let ManaProduction::Fixed { colors, .. } = produced else {
            return None;
        };
        for color in colors {
            supply.add(ManaType::from(*color), 1);
        }
    }
    Some(supply)
}

/// Total mana the grants make available this turn: one activation per
/// battlefield permanent the AI controls that the grant affects. Tapped
/// permanents count — a granted sacrifice ability needs no tap (CR 602.2) — so
/// this is the most the grant can add; over-counting only makes a sink look
/// reachable, the stand-down direction. One battlefield walk, run only after
/// the card-local class check.
fn granted_mana_output(
    ctx: &PolicyContext<'_>,
    spell_id: ObjectId,
    grants: &[TemporaryManaGrant<'_>],
) -> ManaSupply {
    let filter_context = FilterContext::from_source(ctx.state, spell_id);
    let mut supply = ManaSupply::default();
    #[cfg(test)]
    BOARD_WALKS.with(|walks| walks.set(walks.get() + 1));
    for &id in &ctx.state.battlefield {
        let Some(object) = ctx.state.objects.get(&id) else {
            continue;
        };
        if object.controller != ctx.ai_player {
            continue;
        }
        for grant in grants {
            if matches_target_filter(ctx.state, id, grant.affected, &filter_context) {
                for mana_type in ManaType::ALL {
                    supply.add(mana_type, grant.per_activation.0[mana_type as usize]);
                }
            }
        }
    }
    supply
}

/// A spell that is itself a ritual-class producer and nothing more: a ritual
/// whose every instruction adds mana ([`spell_only_adds_mana`]) or a temporary
/// mana-ability grant. Never a sink — chaining defers the question. A
/// spell that also does something else is a sink like any other.
fn is_mana_producer_spell(object: &GameObject) -> bool {
    is_ritual_parts(&object.card_types.core_types, &object.abilities)
        && spell_only_adds_mana(object)
        || temporary_mana_grant_parts(object).is_some()
}

/// CR 106.1 + CR 608.2c + CR 700.2: whether every instruction of `object`'s
/// spell, in each branch and mode it may take, adds mana.
fn spell_only_adds_mana(object: &GameObject) -> bool {
    object
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .all(|ability| {
            collect_scoped_effects(ability, AbilityScope::Potential)
                .into_iter()
                .all(|effect| matches!(effect, Effect::Mana { .. }))
        })
}

/// CR 609.4b + CR 106.1a + CR 118.14: whether `supply` covers `cost`'s
/// coloured and colourless pips, consulting the engine's spend-permission
/// authority only when raw pip matching fails.
fn supply_covers_cost(
    ctx: &PolicyContext<'_>,
    supply: &ManaSupply,
    object_id: ObjectId,
    cost: &ManaCost,
) -> bool {
    if supply.covers_pips(cost, None) {
        return true;
    }
    let Some(permission) =
        player_mana_spend_permission_for_spell_object(ctx.state, ctx.ai_player, object_id)
    else {
        return false;
    };
    supply.covers_pips(cost, Some(permission))
}

/// CR 601.2f + CR 601.2h + CR 609.4b + CR 118.14: the mana value the sink
/// costs when it fits `reach` and `colors` with the first of the surcharge
/// `ways` that does ([`Surcharges::ways`]), whether that cost has an {X}, and
/// which way it is, or `None` when no way fits. For a
/// card in hand or the command zone, a fast-path check against printed mana
/// value and raw pips, falling back to the engine's cost-reduction authority
/// (`display_spell_cost`) and spend permissions only when the raw check
/// fails. A card anywhere else is cast through what lets it be cast from
/// there (CR 601.3: flashback, escape, a permission), so only the engine's
/// price counts: printed `{2}{W}` with flashback `{1}{B}` costs `{1}{B}`, and
/// an {X} card cast there without paying its mana cost has X = 0 (CR
/// 107.3b), so the {X} is read from that price too. The engine's price with
/// a surcharge paid comes from `pricing`; when that is not known, the price
/// without it stands in and the cast is taken to need any amount of mana,
/// which keeps the ritual.
fn sink_spell_price(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    printed_total_mv: u32,
    reach: u32,
    colors: Option<&ManaSupply>,
    ways: &[ManaCost],
    pricing: &SurchargePricing<'_>,
) -> Option<(u32, bool, usize)> {
    let printed_applies = matches!(obj.zone, Zone::Hand | Zone::Command);
    let effective = display_spell_cost(ctx.state, ctx.ai_player, obj.id);
    ways.iter().enumerate().find_map(|(index, way)| {
        let fits = |mana_value: u32| {
            mana_value
                .checked_add(way.mana_value())
                .filter(|&total| total <= reach)
        };
        let printed = add_surcharge(&obj.mana_cost, way);
        let printed_has_x = printed.has_x();
        if printed_applies {
            if let Some(total) = fits(printed_total_mv)
                .filter(|_| colors.is_none_or(|supply| supply.covers_pips(&printed, None)))
            {
                return Some((total, printed_has_x, index));
            }
        }
        if let Some(effective) = &effective {
            let (total_cost, unknown) = match pricing.spell_cost(ctx, effective, way) {
                Some(total_cost) => (total_cost, false),
                None => (effective.clone(), true),
            };
            let has_x = unknown
                || if printed_applies {
                    printed_has_x
                } else {
                    total_cost.has_x()
                };
            let total = total_cost.mana_value();
            return (total <= reach)
                .then_some(total)
                .filter(|_| {
                    colors.is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, &total_cost))
                })
                .map(|total| (total, has_x, index));
        }
        fits(printed_total_mv)
            .filter(|_| {
                printed_applies
                    && colors.is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, &printed))
            })
            .map(|total| (total, printed_has_x, index))
    })
}

/// `cost` with the surcharge `way` paid too; `cost` itself when `way` adds
/// nothing.
fn add_surcharge(cost: &ManaCost, way: &ManaCost) -> ManaCost {
    if *way == NO_SURCHARGE {
        cost.clone()
    } else {
        sum_mana_costs([cost, way])
    }
}

/// CR 601.2b + CR 601.2f + CR 702.37c + CR 702.168b + CR 708.4: the costs of
/// the alternative casting methods and alternate spell faces (Morph/Disguise
/// face-down `{3}`, Prototype, Evoke, Adventure/Omen, Split/MDFC back face,
/// etc.) among the engine's `alternatives` that spend positive mana (or
/// `{X}`), fit `reach` and `colors`, and are legal in this timing window,
/// cheapest first, each with whether it takes any amount of mana. CR 118.9d:
/// an alternative that casts the card's own face face up
/// ([`own_face_up_alternative_casts`]) takes the spell's `surcharges` too, so
/// it is priced with each way of paying them; with no legal mode choice
/// (`None`) it cannot be cast. When `clones` cannot tell those casts apart,
/// every alternative is taken to need any amount of mana, which keeps the
/// ritual; so is one whose price with a surcharge `pricing` does not know.
#[allow(clippy::too_many_arguments)]
fn alternative_casts(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    mut alternatives: Vec<DisplayAlternativeSpellCast>,
    surcharges: Option<&Surcharges>,
    pricing: &SurchargePricing<'_>,
    clones: &CloneBudget,
    reach: u32,
    colors: Option<&ManaSupply>,
    main_phase: bool,
    ritual: &RitualCast,
) -> Vec<(ManaCost, bool)> {
    drop_idle_alternative_casts(ctx, obj, ritual, clones, &mut alternatives);
    let own_face_up = (!alternatives.is_empty() && surcharges.is_none_or(Surcharges::add_mana))
        .then(|| own_face_up_alternative_casts(ctx, obj, clones));
    let unknown = matches!(own_face_up, Some(None));
    let unsurcharged = [NO_SURCHARGE];
    let mut costs: Vec<(ManaCost, bool)> = Vec::new();
    for alt in alternatives.iter().filter(|alt| {
        (alt.instant_speed || main_phase) && matches!(alt.mana_cost, ManaCost::Cost { .. })
    }) {
        let surcharged = own_face_up
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|casts| casts.contains(alt));
        let ways = match surcharges {
            Some(own) if surcharged => own.ways.as_slice(),
            None if surcharged => continue,
            _ => unsurcharged.as_slice(),
        };
        let repeatable = surcharged && surcharges.is_some_and(|own| own.repeatable);
        for way in ways {
            let (mana, price_unknown) = match pricing.alternative_cost(ctx, alt, way) {
                Some(mana) => (mana, false),
                None => (alt.mana_cost.clone(), true),
            };
            let fits = (mana.mana_value() > 0 || mana.has_x())
                && mana.mana_value() <= reach
                && colors.is_none_or(|supply| {
                    supply.covers_pips(&mana, None)
                        || alt
                            .spend_permission
                            .is_some_and(|perm| supply.covers_pips(&mana, Some(perm)))
                });
            if fits {
                let open_ended = unknown || price_unknown || mana.has_x() || repeatable;
                costs.push((mana, open_ended));
            }
        }
    }
    costs.sort_by_key(|(mana, _)| mana.mana_value());
    costs
}

/// Drops the alternative casts with nothing to answer now in the ritual's
/// combat window ([`reactive_face_is_idle`]). CR 709.3b + CR 712.8f + CR 715.3b + CR
/// 720.3b: an Adventure, an Omen, or the back face of a split or modal
/// double-faced card is cast with that face's characteristics alone, so it is
/// judged on that face; any other alternative casts the card's own face and
/// is judged on it.
///
/// Telling the faces apart copies the state, at `clones`' expense.
fn drop_idle_alternative_casts(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    ritual: &RitualCast,
    clones: &CloneBudget,
    alternatives: &mut Vec<DisplayAlternativeSpellCast>,
) {
    // Out of time, every alternative stays; no veto follows
    // ([`assess_sinks`]).
    let Some(front_idle) = spell_is_idle(ctx, ritual, obj) else {
        return;
    };
    let Some(face) = &obj.back_face else {
        if front_idle {
            alternatives.clear();
        }
        return;
    };
    let face_flash = face.keywords.contains(&Keyword::Flash);
    let Some(face_idle) = face_is_idle(
        ctx,
        ritual,
        obj.id,
        &face.card_types,
        face_flash,
        &face.abilities,
    ) else {
        return;
    };
    if front_idle == face_idle {
        if front_idle {
            alternatives.clear();
        }
        return;
    }
    // With no state copy left to tell the faces apart, both stay live, which
    // can only keep the ritual.
    if let Some(own_face) = own_face_alternative_casts(ctx.state, ctx.ai_player, obj.id, clones) {
        alternatives.retain(|alt| own_face.contains(alt) == face_idle);
    }
}

/// The engine's alternative casts of `object_id` for `player` that do not
/// cast its back face. The engine does not say which face an alternative
/// casts; those it still offers once the back face is gone cast the card
/// itself — by its own face, or face down with no text (CR 708.2) — and the
/// rest cast the back face (CR 709.3b + CR 712.8f + CR 715.3b + CR 720.3b).
/// Asking copies the state; `None` when `clones` allows no copy.
pub(super) fn own_face_alternative_casts(
    state: &GameState,
    player: PlayerId,
    object_id: ObjectId,
    clones: &CloneBudget,
) -> Option<Vec<DisplayAlternativeSpellCast>> {
    let mut own_face_only = clones.copy(state)?;
    if let Some(card) = own_face_only.objects.get_mut(&object_id) {
        card.back_face = None;
    }
    Some(display_alternative_spell_casts(
        &own_face_only,
        player,
        object_id,
    ))
}

/// The most objects a state may hold for a policy to copy it.
pub(super) const MAX_CLONE_STATE_OBJECTS: usize = 1024;

/// How many state copies one ritual assessment may make to tell a card's
/// alternative casts apart ([`CloneBudget`]).
const MAX_STATE_CLONES: u32 = 8;

#[cfg(test)]
thread_local! {
    /// Test witness: how many states [`bounded_state_copy`] copied on this
    /// thread.
    pub(super) static STATE_COPIES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A copy of `state` to probe, or `None` when it holds more than
/// [`MAX_CLONE_STATE_OBJECTS`] objects.
fn bounded_state_copy(state: &GameState) -> Option<GameState> {
    if state.objects.len() > MAX_CLONE_STATE_OBJECTS {
        return None;
    }
    #[cfg(test)]
    STATE_COPIES.with(|copies| copies.set(copies.get() + 1));
    Some(state.clone())
}

/// The most permanents on the battlefield, anyone's, a policy scans for one
/// verdict ([`too_large_to_scan`]).
pub(super) const MAX_BATTLEFIELD_SCAN: usize = 256;

/// The most objects on the stack a policy walks for one verdict
/// ([`too_large_to_scan`]).
pub(super) const MAX_STACK_SCAN: usize = 256;

/// The most transient continuous effects in the game a policy reads for one
/// verdict ([`too_large_to_scan`]).
pub(super) const MAX_CONTINUOUS_EFFECT_SCAN: usize = 256;

/// Whether a policy stands down rather than scan this state: out of time,
/// more than [`MAX_BATTLEFIELD_SCAN`] permanents, more than
/// [`MAX_CONTINUOUS_EFFECT_SCAN`] transient continuous effects, more than
/// [`MAX_STACK_SCAN`] objects on the stack, or more than
/// [`MAX_CLONE_STATE_OBJECTS`] objects. Each check is a length, so it runs
/// before any read of an object's effective keywords, whose continuous
/// effects, the permanents' statics and the transient effects, are sorted
/// for dependencies on every read (CR 613.8).
pub(super) fn too_large_to_scan(ctx: &PolicyContext<'_>) -> bool {
    ctx.deadline_expired()
        || ctx.state.battlefield.len() > MAX_BATTLEFIELD_SCAN
        || ctx.state.transient_continuous_effects.len() > MAX_CONTINUOUS_EFFECT_SCAN
        || ctx.state.stack.len() > MAX_STACK_SCAN
        || ctx.state.objects.len() > MAX_CLONE_STATE_OBJECTS
}

/// [`too_large_to_scan`], or a decision with more than
/// [`MAX_RITUAL_CANDIDATES`] offers: a policy that scans the hand or board
/// once per offer stands down.
pub(super) fn too_large_to_scan_per_offer(ctx: &PolicyContext<'_>) -> bool {
    too_large_to_scan(ctx) || ctx.decision.candidates.len() > MAX_RITUAL_CANDIDATES
}

/// How many auto-pay probes one ritual assessment may make ([`ProbeBudget`]).
const MAX_AUTO_PAY_PROBES: u32 = 64;

/// How many more probes one verdict may make: auto-pay probes, each of which
/// copies the state to tap its sources, or objects a bounded scan weighs.
pub(super) struct ProbeBudget(Cell<u32>);

impl ProbeBudget {
    pub(super) fn new(probes: u32) -> Self {
        Self(Cell::new(probes))
    }

    /// Spends one probe: false when none is left or the verdict is out of
    /// time.
    pub(super) fn take(&self, ctx: &PolicyContext<'_>) -> bool {
        if ctx.deadline_expired() {
            return false;
        }
        let Some(left) = self.0.get().checked_sub(1) else {
            return false;
        };
        self.0.set(left);
        true
    }
}

/// How many more state copies one assessment may make
/// ([`bounded_state_copy`]).
pub(super) struct CloneBudget(std::cell::Cell<u32>);

impl CloneBudget {
    pub(super) fn new(copies: u32) -> Self {
        Self(std::cell::Cell::new(copies))
    }

    /// A copy of `state`, spending one, or `None` when none is left or the
    /// state is too large to copy.
    pub(super) fn copy(&self, state: &GameState) -> Option<GameState> {
        let left = self.0.get().checked_sub(1)?;
        let copy = bounded_state_copy(state)?;
        self.0.set(left);
        Some(copy)
    }
}

/// The alternative casts of `obj` that cast its own face face up, with its
/// text, so its modes and additional costs come with them (CR 118.9d). A back
/// face is another face (CR 709.3b + CR 712.8f + CR 715.3b + CR 720.3b), and a
/// face-down cast has no text (CR 708.2 + CR 702.37c: morph; CR 702.168b:
/// disguise), so neither does. A card whose own morph, megamorph or disguise
/// lists a face-down cast is asked again without that keyword, which drops
/// only that cast; when the keyword comes from another object, the face-down
/// cast cannot be told from the rest, so none of them counts. Each question
/// copies the state, at `clones`' expense; `None` when none is left.
fn own_face_up_alternative_casts(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    clones: &CloneBudget,
) -> Option<Vec<DisplayAlternativeSpellCast>> {
    let own_face = |state: &GameState| {
        if obj.back_face.is_some() {
            own_face_alternative_casts(state, ctx.ai_player, obj.id, clones)
        } else {
            Some(display_alternative_spell_casts(
                state,
                ctx.ai_player,
                obj.id,
            ))
        }
    };
    let cast_face_down = |state: &GameState| {
        FACE_DOWN_KINDS
            .into_iter()
            .any(|kind| object_has_effective_keyword_kind(state, obj.id, kind))
    };
    if !cast_face_down(ctx.state) {
        return own_face(ctx.state);
    }
    let mut face_up = clones.copy(ctx.state)?;
    if let Some(card) = face_up.objects.get_mut(&obj.id) {
        let face_down = |keyword: &Keyword| FACE_DOWN_KINDS.contains(&keyword.kind());
        card.keywords.retain(|keyword| !face_down(keyword));
        card.base_keywords.retain(|keyword| !face_down(keyword));
    }
    if cast_face_down(&face_up) {
        return Some(Vec::new());
    }
    own_face(&face_up)
}

/// The spell sink a castable card offers, wherever it is: its normal cast when it
/// is nonland, castable in this window, and fits ([`sink_spell_price`]), else
/// its live fitting alternative casts ([`alternative_face_sink`]). An own face
/// with nothing to answer now ([`super::effect_timing::reactive_spell_is_idle_in`]) gives way to a
/// live alternative face, taking its surcharged casts with it: a split card
/// whose idle counterspell half is offered beside a live back half is priced
/// at the back half alone. A card whose own face no legal mode choice lets
/// be cast ([`spell_surcharges`]) is a sink only through another face.
///
/// CR 601.2b + CR 715.3: a card is cast one way at a time, so it is one sink.
/// The engine offers one cast per card, so when the card has alternatives or
/// a surcharge every cast pays (Spree), the normal cast counts as offered
/// only when its own cost, with the cheapest fitting surcharge, is payable
/// now. When it is, a fitting alternative the AI cannot pay yet stands for
/// the card instead, then a cast with another way of paying its surcharges
/// ([`Surcharges::ways`]), a cast followed by another cast of the card
/// this phase ([`same_card_follow_ups`]), or a cast followed by a use of a
/// card its library search finds ([`search_follow_ups`]) or its draws
/// deliver ([`draw_follow_ups`]), priced by [`follow_up_totals`], it cannot
/// pay yet: that cast is the one the ritual buys. Draws count only when the
/// ritual must be cast first ([`Deliveries::draws_need_the_ritual_first`]):
/// the sources can't pay the card and the ritual together, or the card
/// moves the AI's hand away. When every fitting alternative, surcharged
/// cast and follow-up is payable on its own, they are the sink's extra prices
/// ([`Sink::extra_prices`]), since two of them may still not be payable
/// together. Each fitting alternative, surcharged cost and follow-up total
/// is probed once. A price that is not known takes any amount of mana,
/// which keeps the ritual.
fn spell_sink(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    printed_total_mv: u32,
    reach: u32,
    colors: Option<&ManaSupply>,
    ritual: &RitualCast,
    kind: &'static str,
) -> Option<Sink> {
    // A card whose own face has no legal mode choice is cast only by an
    // alternative face, if any.
    let surcharges = spell_surcharges(ctx, obj, ritual.id);
    let ways = surcharges
        .as_ref()
        .map_or(&[][..], |own| own.ways.as_slice());
    let pricing = SurchargePricing::for_card(ritual, obj);
    let repeatable = surcharges.as_ref().is_some_and(|own| own.repeatable);
    // A price that is not known takes any amount of mana.
    let unknown = Cell::new(false);
    // How the card's uses from the graveyard after its cast use it.
    let graveyard_after = Cell::new(GraveyardUse::Untouched);
    // Whether a card its draws deliver keeps the ritual.
    let draw_kept = Cell::new(false);
    let main_phase = own_main_phase(ctx);
    let own_window =
        !obj.card_types.core_types.contains(&CoreType::Land) && castable_in_window(obj, main_phase);
    let normal = own_window
        .then(|| sink_spell_price(ctx, obj, printed_total_mv, reach, colors, ways, &pricing))
        .flatten();
    // CR 601.2i + CR 608.2n: what the ritual's resolution changes about
    // casting the card. Not known, the card takes any amount of mana.
    let resolution = ritual_resolution(ctx, ritual, obj, &pricing);
    if resolution.is_none() {
        unknown.set(true);
    }
    let RitualResolution {
        own: own_prices,
        unlocked,
    } = resolution.unwrap_or_default();
    // An own cast out of reach now is a sink when its price once the ritual
    // has resolved fits, or is not known.
    let plain_way = ways.iter().position(|way| *way == NO_SURCHARGE);
    let normal = normal.or_else(|| {
        if !own_window {
            return None;
        }
        let Some(index) = plain_way else {
            // CR 601.2f: every cast adds a surcharge (each mode of a spree
            // card costs mana). Its price after the ritual is known for the
            // card's own cost only, so when that cost with some surcharge
            // fits, or is not known, the cheapest cast takes any amount of
            // mana. CR 702.66a: delve pays the surcharge's generic mana too,
            // so a dearer surcharge with more generic mana may cost less
            // once delved. A reduction that already took all of the own
            // cost's generic mana may take some of the surcharge's, so that
            // price is not known.
            if ways.is_empty() {
                return None;
            }
            let fits = unknown.get()
                || own_prices.as_ref().is_some_and(|own| {
                    let (own_after, delved) = match own.undelved.as_deref() {
                        Some(undelved) => (&undelved.after, delve_fuel(ctx, ritual, obj).after),
                        None => (&own.after, 0),
                    };
                    if pricing.reduced(ctx) && generic_mana(own_after) == 0 {
                        return true;
                    }
                    ways.iter().any(|way| {
                        less_generic(&add_surcharge(own_after, way), delved).mana_value() <= reach
                    })
                });
            return fits.then_some((printed_total_mv, true, 0));
        };
        if unknown.get() {
            return Some((printed_total_mv, false, index));
        }
        let own = own_prices.as_ref()?;
        let fits = own.after.mana_value() <= reach
            && colors.is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, &own.after));
        fits.then(|| (own.before.mana_value(), own.after.has_x(), index))
    });
    let surcharged_cost = |cost: &ManaCost, way: &ManaCost| {
        pricing.spell_cost(ctx, cost, way).unwrap_or_else(|| {
            unknown.set(true);
            cost.clone()
        })
    };
    // A probe the assessment has no budget for reads as unpayable, which
    // keeps the ritual.
    let payable_now = |mana: &ManaCost| {
        ritual.probes.take(ctx)
            && can_pay_cost_after_auto_tap(ctx.state, ctx.ai_player, obj.id, mana)
    };
    let fitting_alternatives = |alternatives| {
        alternative_casts(
            ctx,
            obj,
            alternatives,
            surcharges.as_ref(),
            &pricing,
            &ritual.clones,
            reach,
            colors,
            main_phase,
            ritual,
        )
    };
    let live_alternatives = || {
        let alternatives = display_alternative_spell_casts(ctx.state, ctx.ai_player, obj.id);
        alternative_face_sink(fitting_alternatives(alternatives), payable_now)
    };
    // An idle own face gives way to a live alternative face; with none, it
    // stays a sink that is not live ([`sink_is_live`]).
    let idle_face_alternatives = normal
        .filter(|_| spell_is_idle(ctx, ritual, obj) == Some(true))
        .and_then(|_| live_alternatives());
    let normal = normal.filter(|_| idle_face_alternatives.is_none());
    // Alternative casts the engine lists only once the ritual has resolved
    // (CR 702.117a: surge) need it.
    let unlocked = if unlocked.is_empty() {
        Vec::new()
    } else {
        fitting_alternatives(unlocked)
    };
    let alternative_sink = |(mana, open_ended): (ManaCost, bool)| {
        let mana_value = mana.mana_value();
        (SinkSource::AlternativeCast { mana }, mana_value, open_ended)
    };
    // The card's own face cast with the surcharge `way` paid: at its own
    // cost when that adds nothing, else at that total.
    let own_source = |cost: &ManaCost, way: &ManaCost, offered: bool| {
        if *way == NO_SURCHARGE {
            SinkSource::Spell { offered }
        } else {
            SinkSource::Kicked {
                mana: surcharged_cost(cost, way),
            }
        }
    };
    let mut extra_prices = Vec::new();
    let (source, mana_value, open_ended) = match normal {
        None => {
            let (cast, others) = match idle_face_alternatives.or_else(live_alternatives) {
                Some(found) => found,
                None => {
                    let (mana, _) = unlocked.first()?.clone();
                    ((mana, true), Vec::new())
                }
            };
            extra_prices = others;
            // An alternative cast is priced without the activations of the
            // permanent it puts onto the battlefield, and without the casts
            // of the card that may follow it from the graveyard.
            if permanent_face_activates(obj) || recast_from_graveyard_again(ctx, obj, ritual) {
                unknown.set(true);
            }
            alternative_sink(cast)
        }
        Some((mana_value, has_x, index)) => {
            let cost = spell_cost_now(ctx, obj);
            let way = &ways[index];
            let open_ended = has_x || repeatable;
            let alternatives = if cast_offered_now(ctx, obj.id) {
                Some(display_alternative_spell_casts(
                    ctx.state,
                    ctx.ai_player,
                    obj.id,
                ))
            } else {
                None
            };
            let own = surcharged_cost(&cost, way);
            match alternatives {
                None => (own_source(&cost, way, false), mana_value, open_ended),
                // CR 118.9: the engine lists every alternative whose non-mana
                // part it can pay now (life, a pitched card), so with none
                // listed and nothing every cast adds, the offer is for the
                // card's own cost.
                Some(alternatives)
                    if (!alternatives.is_empty() || *way != NO_SURCHARGE) && !payable_now(&own) =>
                {
                    (own_source(&cost, way, false), mana_value, open_ended)
                }
                Some(alternatives) => {
                    let listed = alternatives.clone();
                    let mut fitting = fitting_alternatives(alternatives);
                    // An {X} alternative takes whatever the ritual adds, however
                    // little X the AI could pay now.
                    if let Some(position) = fitting
                        .iter()
                        .position(|(mana, open_ended)| *open_ended || !payable_now(mana))
                    {
                        alternative_sink(fitting.swap_remove(position))
                    } else {
                        let (follow_ups, follow_up_unknown, follow_up_graveyard) =
                            same_card_follow_ups(ctx, obj, &cost, &listed, &pricing, reach);
                        graveyard_after.set(follow_up_graveyard);
                        // The cast before the activations is the card's own
                        // price, before the ritual and after it (delve's
                        // cards included).
                        let (cast_before, cast_after) = match own_prices.as_ref() {
                            Some(prices) if *way == NO_SURCHARGE => (&prices.before, &prices.after),
                            _ => (&own, &own),
                        };
                        let (activations, activation_unknown) = post_cast_activation_totals(
                            ctx,
                            ritual,
                            obj,
                            (cast_before, cast_after),
                            reach,
                            colors,
                        );
                        let deliveries = Deliveries::of(cast_resolutions(obj));
                        let found =
                            search_follow_ups(ctx, ritual, obj, &deliveries.searches, main_phase);
                        let (searched, search_unknown, search_graveyard) =
                            follow_up_totals(ctx, obj, &own, found, reach, colors);
                        let draws_first = deliveries.draws_need_the_ritual_first(|| {
                            let together = sum_mana_costs([&own, &ritual.cost]);
                            together.mana_value() > ritual.capacity(ctx) || !payable_now(&together)
                        });
                        let drawn = if draws_first {
                            draw_follow_ups(ctx, ritual, &deliveries.draws, main_phase)
                        } else {
                            FollowUps::default()
                        };
                        let (drawn, draw_unknown, draw_graveyard) =
                            follow_up_totals(ctx, obj, &own, drawn, reach, colors);
                        graveyard_after.set(
                            graveyard_after
                                .get()
                                .merge(search_graveyard)
                                .merge(draw_graveyard),
                        );
                        draw_kept.set(draw_unknown);
                        // An alternative cast is priced without the
                        // activations of the permanent it puts onto the
                        // battlefield.
                        let alternative_activates =
                            !fitting.is_empty() && permanent_face_activates(obj);
                        if follow_up_unknown
                            || activation_unknown
                            || search_unknown
                            || draw_unknown
                            || alternative_activates
                        {
                            unknown.set(true);
                        }
                        let mut surcharged: Vec<ManaCost> = ways
                            .iter()
                            .enumerate()
                            .filter(|&(other, _)| other != index)
                            .map(|(_, other)| surcharged_cost(&cost, other))
                            .chain(follow_ups)
                            .filter(|total| {
                                total.mana_value() <= reach
                                    && colors.is_none_or(|supply| {
                                        supply_covers_cost(ctx, supply, obj.id, total)
                                    })
                            })
                            .collect();
                        // Already fitted at the card's price after the ritual,
                        // and with what its searches find and its draws deliver.
                        surcharged.extend(activations);
                        surcharged.extend(searched);
                        let drawn_from = surcharged.len();
                        surcharged.extend(drawn);
                        if let Some(position) =
                            surcharged.iter().position(|total| !payable_now(total))
                        {
                            if position >= drawn_from {
                                draw_kept.set(true);
                            }
                            let mana = surcharged.swap_remove(position);
                            let total_value = mana.mana_value();
                            let open_ended = mana.has_x() || repeatable;
                            (SinkSource::Kicked { mana }, total_value, open_ended)
                        } else {
                            // Each fitting alternative and surcharged cast is
                            // payable on its own, but maybe not beside another
                            // sink: a set may price this one at any of them.
                            let prices = fitting.into_iter().map(|(mana, _)| mana);
                            for price in prices.chain(surcharged) {
                                if price != own && !extra_prices.contains(&price) {
                                    extra_prices.push(price);
                                }
                            }
                            extra_prices.sort_by_key(ManaCost::mana_value);
                            (own_source(&cost, way, true), mana_value, open_ended)
                        }
                    }
                }
            }
        }
    };
    // The card's other prices are priced before the ritual only, so when
    // the ritual's resolution changes its own price, or opens another cast,
    // a card with other prices takes any amount of mana.
    let plain_spell = matches!(source, SinkSource::Spell { .. });
    let own_changes = own_prices
        .as_ref()
        .is_some_and(|own| own.after.mana_value() != own.before.mana_value());
    let mispriced =
        (own_changes && (!plain_spell || !extra_prices.is_empty())) || !unlocked.is_empty();
    let open_ended = open_ended || unknown.get() || mispriced;
    let own_prices = own_prices.filter(|_| plain_spell);
    let kind = if draw_kept.get() {
        DRAW_FOLLOW_UP
    } else {
        kind
    };
    // CR 702.40a: a storm spell copies itself for each spell cast before it
    // this turn, the ritual included.
    let (kind, demand) = if obj.has_keyword(&Keyword::Storm) {
        ("ritual_sink_storm", SinkDemand::CastCount)
    } else if open_ended {
        (kind, SinkDemand::OpenEnded)
    } else {
        (kind, SinkDemand::Fixed)
    };
    let graveyard = spell_graveyard_use(ctx, obj, &pricing).merge(graveyard_after.get());
    Some(Sink {
        kind,
        object: obj.id,
        source,
        mana_value,
        demand,
        extra_prices,
        own_prices,
        graveyard,
    })
}

/// How a castable card uses the AI's graveyard ([`GraveyardUse`]): delve
/// (CR 702.66a), escape (CR 702.138a) or a flashback cost that exiles cards
/// from there (CR 702.34a), and a cost that may vary.
fn spell_graveyard_use(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    pricing: &SurchargePricing<'_>,
) -> GraveyardUse {
    let delve = object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::Delve);
    let exiles = object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::Escape)
        || matches!(
            effective_flashback_cost(ctx.state, obj.id),
            Some(FlashbackCost::NonMana(cost)) if cost_exiles_from_graveyard(&cost)
        );
    let varies = pricing.reduced(ctx);
    if exiles || (delve && varies) {
        GraveyardUse::Exiles
    } else if delve {
        GraveyardUse::Delve
    } else if varies {
        GraveyardUse::Counted
    } else {
        GraveyardUse::Untouched
    }
}

/// What resolving the ritual changes about casting a card
/// ([`ritual_resolution`]).
#[derive(Default)]
struct RitualResolution {
    /// Its own price before and after the ritual resolves, when either
    /// differs from its cost now.
    own: Option<SinkPrice>,
    /// The alternative casts the engine lists for it only once the ritual
    /// has resolved.
    unlocked: Vec<DisplayAlternativeSpellCast>,
}

/// CR 601.2i + CR 608.2n: what resolving the ritual, one more spell cast
/// this turn and one more card in its owner's graveyard, changes about
/// casting `obj`, read on the state after it ([`RitualCast::after_ritual`])
/// when a cost reduction, floor or counting increase may apply
/// ([`SurchargePricing::reduced`]) or the card has surge (CR 702.117a: cast
/// for its surge cost once another spell was cast this turn). With delve
/// (CR 702.66a), each card in the AI's graveyard pays for one generic mana,
/// the ritual too once it is there. `None` when the state after the ritual
/// is needed and not known.
fn ritual_resolution(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    obj: &GameObject,
    pricing: &SurchargePricing<'_>,
) -> Option<RitualResolution> {
    let delve = object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::Delve);
    let surge = effective_keyword_instances(ctx.state, obj.id, KeywordKind::Unknown)
        .iter()
        .any(|keyword| matches!(keyword, Keyword::Surge(_)));
    let reduced = pricing.reduced(ctx);
    if !delve && !surge && !reduced {
        return Some(RitualResolution::default());
    }
    let now = spell_cost_now(ctx, obj);
    let mut before = now.clone();
    let mut after = now.clone();
    let mut unlocked = Vec::new();
    if surge || reduced {
        let resolved = ritual.after_ritual(ctx)?;
        if reduced {
            if let Some(cost) = display_spell_cost(resolved, ctx.ai_player, obj.id) {
                after = cost;
            }
        }
        let mut listed_now = display_alternative_spell_casts(ctx.state, ctx.ai_player, obj.id);
        unlocked = display_alternative_spell_casts(resolved, ctx.ai_player, obj.id)
            .into_iter()
            .filter(|alt| match listed_now.iter().position(|now| now == alt) {
                Some(index) => {
                    listed_now.swap_remove(index);
                    false
                }
                None => true,
            })
            .collect();
    }
    let mut undelved = None;
    if delve {
        let fuel = delve_fuel(ctx, ritual, obj);
        undelved = Some(Box::new(SinkPrice {
            before: before.clone(),
            after: after.clone(),
            undelved: None,
        }));
        before = less_generic(&before, fuel.before);
        after = less_generic(&after, fuel.after);
    }
    let own = (before != now || after != now).then_some(SinkPrice {
        before,
        after,
        undelved,
    });
    Some(RitualResolution { own, unlocked })
}

/// CR 702.66a + CR 608.2n: the other cards in the AI's graveyard that `obj`
/// may exile for delve, before the ritual and once it has resolved
/// ([`ritual_graveyard_cards`]).
fn delve_fuel(ctx: &PolicyContext<'_>, ritual: &RitualCast, obj: &GameObject) -> GraveyardFuel {
    let others = ctx
        .state
        .graveyard_of(ctx.ai_player)
        .iter()
        .filter(|&&id| id != obj.id)
        .count();
    let before = u32::try_from(others).unwrap_or(u32::MAX);
    GraveyardFuel {
        before,
        after: before.saturating_add(ritual_graveyard_cards(ctx, ritual)),
    }
}

/// `cost` with up to `mana` less of its generic mana: CR 702.66a, as much as
/// that many cards exiled from the graveyard pay.
fn less_generic(cost: &ManaCost, mana: u32) -> ManaCost {
    match cost {
        ManaCost::Cost { shards, generic } => ManaCost::Cost {
            shards: shards.clone(),
            generic: generic.saturating_sub(mana),
        },
        ManaCost::NoCost
        | ManaCost::SelfManaCost
        | ManaCost::SelfManaValue
        | ManaCost::SelfManaCostReduced { .. } => cost.clone(),
    }
}

/// The generic mana in `cost`, which delve may pay (CR 702.66a).
fn generic_mana(cost: &ManaCost) -> u32 {
    match cost {
        ManaCost::Cost { generic, .. } => *generic,
        ManaCost::NoCost
        | ManaCost::SelfManaCost
        | ManaCost::SelfManaValue
        | ManaCost::SelfManaCostReduced { .. } => 0,
    }
}

/// With the card's own cast out (idle, not castable now, or beyond reach),
/// the alternative casts in `fitting` (live, cheapest first) are the sink: the
/// cheapest one the AI cannot pay yet, or one that takes any amount of mana,
/// needs the ritual on its own; otherwise the cheapest is its price and the
/// rest are its extra prices ([`Sink::extra_prices`]). `None` when nothing
/// fits.
fn alternative_face_sink(
    mut fitting: Vec<(ManaCost, bool)>,
    payable_now: impl Fn(&ManaCost) -> bool,
) -> Option<((ManaCost, bool), Vec<ManaCost>)> {
    if let Some(index) = fitting
        .iter()
        .position(|(mana, open_ended)| *open_ended || !payable_now(mana))
    {
        return Some((fitting.swap_remove(index), Vec::new()));
    }
    let mut prices = fitting.into_iter().map(|(mana, _)| mana);
    let cheapest = prices.next()?;
    let mut others: Vec<ManaCost> = Vec::new();
    for price in prices {
        if price != cheapest && !others.contains(&price) {
            others.push(price);
        }
    }
    Some(((cheapest, false), others))
}

/// The most casts of one card [`same_card_follow_ups`] chains.
const MAX_FOLLOW_UP_CASTS: usize = 8;

/// The totals of casting `obj` from where it is for `cost`, its cost now,
/// and casting it again in this phase, which the ritual's mana may have to
/// pay together, and whether a follow-up's price is not known. CR 608.2n:
/// an instant or sorcery is put into its owner's graveyard as it resolves,
/// and from there it is cast again with flashback (CR 702.34a), harmonize
/// (CR 702.180a), escape (CR 702.138a), jump-start (CR 702.133a:
/// discarding another card), or retrace (CR 702.81a: discarding a land
/// card, once for each land card in hand), and a split card's aftermath
/// half is cast from there (CR 702.127a). An escaped instant or sorcery
/// escapes again while its graveyard has cards to exile
/// ([`escape_payments`]), and a retraced one is retraced again for each
/// land card left ([`chain_graveyard_recasts`]). A spell cast with buyback
/// returns to its owner's hand (CR 702.27a) to be cast again, with or
/// without buyback, as often as the buyback cost is paid. A card cast from
/// its graveyard is followed only when it stays there to be cast again: by
/// retrace or escape, its first cast one of the chain. An Adventure is
/// exiled, and its creature is cast from exile (CR 715.3d): the Adventure
/// half `listed` among the card's alternative casts first, then the
/// creature ([`adventure_then_creature`]). A follow-up is counted when it
/// is castable in this phase and the non-mana part of its cost is payable
/// beside the ritual ([`cost_payments`]). An instant or sorcery cast from
/// off its graveyard may then be used there by an ability of its own
/// ([`graveyard_follow_ups`]), one more total after its cast, whose
/// graveyard use is returned; an {X} one's total spends the most X `reach`
/// leaves, and one whose cost a modifier may change is not known. A
/// follow-up's price comes from `pricing`, once the casts before it have
/// been made ([`SurchargePricing::after_casts`]). At most [`MAX_FOLLOW_UP_CASTS`]
/// casts are chained, and only totals within `reach` are kept; a chain cut
/// there while another cast fits `reach` makes the price not known.
fn same_card_follow_ups(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    cost: &ManaCost,
    listed: &[DisplayAlternativeSpellCast],
    pricing: &SurchargePricing<'_>,
    reach: u32,
) -> (Vec<ManaCost>, bool, GraveyardUse) {
    let mut totals: Vec<ManaCost> = Vec::new();
    let mut unknown = false;
    let mut graveyard = GraveyardUse::Untouched;
    // A chain cut at [`MAX_FOLLOW_UP_CASTS`] while another cast would fit.
    let mut cut_short = false;
    let ritual = pricing.ritual.id;
    let main_phase = own_main_phase(ctx);
    let payable = |cost: &AbilityCost| cost_payments(ctx, obj, None, cost, ritual) > 0;
    let mut push = |total: Option<ManaCost>| match total {
        Some(total) if total.mana_value() <= reach => {
            if !totals.contains(&total) {
                totals.push(total);
            }
        }
        Some(_) => {}
        None => unknown = true,
    };
    let after_the_first_cast =
        |price: Option<ManaCost>| price.map(|price| add_surcharge(cost, &price));
    let own_cast = spell_cast_record(obj, None, obj.zone);
    let from_graveyard = |printed: ManaCost| {
        let prior = std::slice::from_ref(&own_cast);
        pricing.cost_from(ctx, Zone::Graveyard, cost, printed, &NO_SURCHARGE, prior)
    };
    let in_graveyard = obj.zone == Zone::Graveyard;
    let types = &obj.card_types.core_types;
    if types.contains(&CoreType::Instant) || types.contains(&CoreType::Sorcery) {
        let escape = effective_escape_data(ctx.state, obj.id);
        let retrace = object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::Retrace);
        // Cast from the graveyard by flashback, harmonize, jump-start or
        // aftermath, the card is exiled as it resolves; by retrace or
        // escape it stays there.
        if in_graveyard && escape.is_none() && !retrace {
            return (totals, unknown, graveyard);
        }
        // CR 608.2n: resolved into its owner's graveyard, it may be used
        // from there by an ability of its own.
        if !in_graveyard {
            let used = graveyard_follow_ups(ctx, pricing.ritual, obj, Zone::Stack, main_phase);
            if used.unknown {
                push(None);
            }
            for (price, use_) in used.prices {
                graveyard = graveyard.merge(use_);
                // CR 107.3a: an {X} use takes the most X that `reach` leaves
                // beside the cast at X = 0, so the lands must pay that much
                // for it; one whose X = 0 total is out of reach isn't kept.
                let total = add_surcharge(cost, &without_x(&price));
                let spare = reach.saturating_sub(total.mana_value());
                push(Some(if price.has_x() {
                    add_surcharge(&total, &ManaCost::generic(spare))
                } else {
                    total
                }));
            }
        }
        // From the graveyard, the first cast is the first retrace or escape.
        let first_from_graveyard = usize::from(in_graveyard);
        match effective_flashback_cost(ctx.state, obj.id) {
            Some(FlashbackCost::Mana(mana)) => push(after_the_first_cast(from_graveyard(mana))),
            Some(FlashbackCost::NonMana(other)) if payable(&other) => {
                let mana = activation_mana_cost(&other).unwrap_or(NO_SURCHARGE);
                push(after_the_first_cast(from_graveyard(mana)));
            }
            Some(FlashbackCost::NonMana(_)) | None => {}
        }
        if let Some(mana) = effective_harmonize_cost(ctx.state, obj.id) {
            push(after_the_first_cast(from_graveyard(mana)));
        }
        if let Some((mana, exile)) = escape {
            let escapes = escape_payments(ctx, obj, &exile, pricing.ritual);
            let available = usize::try_from(escapes)
                .unwrap_or(usize::MAX)
                .saturating_sub(first_from_graveyard);
            cut_short |=
                chain_graveyard_recasts(ctx, pricing, cost, &mana, available, reach, &mut push);
        }
        if object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::JumpStart)
            && other_hand_cards(ctx, obj, ritual).next().is_some()
        {
            push(after_the_first_cast(from_graveyard(cost.clone())));
        }
        if retrace {
            let lands = other_land_cards_in_hand(ctx, obj, ritual);
            let available = lands.saturating_sub(first_from_graveyard);
            cut_short |= chain_graveyard_recasts(
                ctx,
                pricing,
                cost,
                &obj.mana_cost,
                available,
                reach,
                &mut push,
            );
        }
        for keyword in effective_keyword_instances(ctx.state, obj.id, KeywordKind::Unknown) {
            let Keyword::Buyback(buyback) = keyword else {
                continue;
            };
            let (mana, payments) = match &buyback {
                BuybackCost::Mana(mana) => (mana.clone(), u32::MAX),
                BuybackCost::NonMana(other) => (
                    activation_mana_cost(other).unwrap_or(NO_SURCHARGE),
                    cost_payments(ctx, obj, None, other, ritual),
                ),
            };
            // Each bought-back cast returns the card to hand for another,
            // with or without buyback paid again, as often as the buyback
            // cost is paid.
            let limit = usize::try_from(payments)
                .unwrap_or(usize::MAX)
                .min(MAX_FOLLOW_UP_CASTS);
            let mut prior: Vec<SpellCastRecord> = Vec::new();
            let mut bought = NO_SURCHARGE;
            let from_hand = |prior: &[SpellCastRecord], way: &ManaCost| {
                let printed = obj.mana_cost.clone();
                pricing.cost_from(ctx, Zone::Hand, cost, printed, way, prior)
            };
            for times in 1..=limit {
                let price = if prior.is_empty() {
                    pricing.spell_cost(ctx, cost, &mana)
                } else {
                    from_hand(&prior, &mana)
                };
                let Some(price) = price else {
                    push(None);
                    break;
                };
                bought = add_surcharge(&bought, &price);
                if bought.mana_value() > reach {
                    break;
                }
                push(Some(bought.clone()));
                prior.push(own_cast.clone());
                let Some(plain) = from_hand(&prior, &NO_SURCHARGE) else {
                    push(None);
                    break;
                };
                let again = add_surcharge(&bought, &plain);
                if times == MAX_FOLLOW_UP_CASTS {
                    cut_short |= again.mana_value() <= reach;
                } else {
                    push(Some(again));
                }
            }
        }
    }
    let Some(back) = obj.back_face.as_ref() else {
        return (totals, unknown || cut_short, graveyard);
    };
    let back_castable = back.card_types.core_types.contains(&CoreType::Instant) || main_phase;
    // The aftermath half is the one alternative cast the engine lists for
    // the card in its graveyard.
    if back.keywords.contains(&Keyword::Aftermath) && back_castable && !in_graveyard {
        let aftermath = if pricing.unmodified(ctx, cost) {
            Some(back.mana_cost.clone())
        } else {
            let prior = std::slice::from_ref(&own_cast);
            pricing.after_casts(ctx, Zone::Graveyard, &NO_SURCHARGE, prior, |copy, id| {
                match display_alternative_spell_casts(copy, ctx.ai_player, id).as_slice() {
                    [only] => Some(only.mana_cost.clone()),
                    _ => None,
                }
            })
        };
        push(after_the_first_cast(aftermath));
    }
    if back.layout_kind == Some(LayoutKind::Adventure) && back_castable && !listed.is_empty() {
        adventure_then_creature(ctx, obj, back, cost, listed, pricing, &mut push);
    }
    (totals, unknown || cut_short, graveyard)
}

/// The AI's cards in hand other than `obj` and the ritual.
fn other_hand_cards<'a>(
    ctx: &'a PolicyContext<'_>,
    obj: &'a GameObject,
    ritual: ObjectId,
) -> impl Iterator<Item = &'a GameObject> {
    ctx.state
        .players
        .get(ctx.ai_player.0 as usize)
        .into_iter()
        .flat_map(|player| player.hand.iter())
        .filter(move |&&id| id != obj.id && id != ritual)
        .filter_map(|id| ctx.state.objects.get(id))
}

/// CR 702.81a: the land cards in the AI's hand that `obj`'s retrace casts
/// may discard.
fn other_land_cards_in_hand(ctx: &PolicyContext<'_>, obj: &GameObject, ritual: ObjectId) -> usize {
    other_hand_cards(ctx, obj, ritual)
        .filter(|card| card.card_types.core_types.contains(&CoreType::Land))
        .count()
}

/// CR 702.81a + CR 702.138a: whether `obj`, an instant or sorcery in the
/// AI's graveyard, may be cast from there and stay there to be cast again
/// this phase: retrace with two land cards to discard, or escape paid
/// twice ([`escape_payments`]).
fn recast_from_graveyard_again(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    ritual: &RitualCast,
) -> bool {
    let types = &obj.card_types.core_types;
    if obj.zone != Zone::Graveyard
        || !(types.contains(&CoreType::Instant) || types.contains(&CoreType::Sorcery))
    {
        return false;
    }
    let retraced_twice = object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::Retrace)
        && other_land_cards_in_hand(ctx, obj, ritual.id) >= 2;
    retraced_twice
        || effective_escape_data(ctx.state, obj.id)
            .is_some_and(|(_, exile)| escape_payments(ctx, obj, &exile, ritual) >= 2)
}

/// CR 608.2n: the totals of casting the card `pricing` prices again from
/// its graveyard after its cast from where it is for `cost`, up to
/// `available` more times for `printed` each, pushed while within `reach`,
/// at most [`MAX_FOLLOW_UP_CASTS`] casts in all. Whether a cast past that
/// cap, with more available, still fits `reach`, or has a price not known.
fn chain_graveyard_recasts(
    ctx: &PolicyContext<'_>,
    pricing: &SurchargePricing<'_>,
    cost: &ManaCost,
    printed: &ManaCost,
    available: usize,
    reach: u32,
    push: &mut impl FnMut(Option<ManaCost>),
) -> bool {
    let obj = pricing.obj;
    let mut prior = vec![spell_cast_record(obj, None, obj.zone)];
    let recast = spell_cast_record(obj, None, Zone::Graveyard);
    let next_price = |prior: &[SpellCastRecord]| {
        pricing.cost_from(
            ctx,
            Zone::Graveyard,
            cost,
            printed.clone(),
            &NO_SURCHARGE,
            prior,
        )
    };
    let limit = available.min(MAX_FOLLOW_UP_CASTS.saturating_sub(prior.len()));
    let mut total = cost.clone();
    for _ in 0..limit {
        let Some(price) = next_price(&prior) else {
            push(None);
            return false;
        };
        total = add_surcharge(&total, &price);
        if total.mana_value() > reach {
            return false;
        }
        push(Some(total.clone()));
        prior.push(recast.clone());
    }
    available > limit
        && next_price(&prior)
            .is_none_or(|price| add_surcharge(&total, &price).mana_value() <= reach)
}

/// CR 110.4: whether a face of `types` is a permanent spell, which enters
/// the battlefield as it resolves.
fn enters_as_permanent(types: &CardType) -> bool {
    [
        CoreType::Creature,
        CoreType::Artifact,
        CoreType::Enchantment,
        CoreType::Planeswalker,
        CoreType::Battle,
    ]
    .iter()
    .any(|permanent| types.core_types.contains(permanent))
}

/// CR 113.6 + CR 602.2: the cost of `ability`, and its mana part, when it
/// is an activated ability that is not a mana ability, functions on the
/// battlefield, and spends mana or has an {X}.
fn battlefield_mana_activation(ability: &AbilityDefinition) -> Option<(&AbilityCost, ManaCost)> {
    if ability.kind != AbilityKind::Activated
        || is_mana_ability(ability)
        || ability
            .activation_zone
            .is_some_and(|zone| zone != Zone::Battlefield)
    {
        return None;
    }
    let cost = ability.cost.as_ref()?;
    let mana = activation_mana_cost(cost)?;
    (mana.mana_value() > 0 || mana.has_x()).then_some((cost, mana))
}

/// Whether a permanent face of `obj`, its own or its back face, has an
/// activated ability that spends mana on the battlefield
/// ([`battlefield_mana_activation`]).
fn permanent_face_activates(obj: &GameObject) -> bool {
    let activates = |types: &CardType, abilities: &[AbilityDefinition]| {
        enters_as_permanent(types)
            && abilities
                .iter()
                .any(|ability| battlefield_mana_activation(ability).is_some())
    };
    activates(&obj.card_types, &obj.abilities)
        || obj
            .back_face
            .as_ref()
            .is_some_and(|back| activates(&back.card_types, &back.abilities))
}

/// The prices of casting permanent spell `obj` for `cast`, its price before
/// the ritual and after it, and then paying, in this window, for what it
/// does once on the battlefield, which the ritual's mana may have to pay
/// together, and whether a price is not known. Each total is fitted to
/// `reach` and `colors` at the cast's price after the ritual, and the
/// price kept is the one before it. Each of its activated abilities that
/// functions there and spends mana ([`battlefield_mana_activation`]) is
/// priced one use after another, up to [`MAX_REPEATED_ACTIVATION_PRICES`]
/// uses when more add up ([`activation_scales_with_mana`]), once when its
/// cost spends the permanent ([`cost_spends_source`]), and no more often
/// than an "activate only N times each turn" limit allows (CR 602.5b). Its
/// other non-mana costs are not counted against: the permanent isn't on
/// the battlefield yet, so the counters it enters with (CR 614.1c), the
/// tokens, life or cards its entry brings, and the permanent itself aren't
/// there to count. An ability is passed over:
///
/// - when it is activated only as a sorcery outside the AI's own main
///   phase (CR 602.5d + CR 307.5), unless the board lets abilities be
///   activated as an instant;
/// - when it taps or untaps a creature that has no haste (CR 302.6 + CR
///   702.10c): a noncreature permanent has no summoning sickness;
/// - when it is equip (CR 702.6a) and there is no creature to attach to:
///   none the AI controls and no other creature card in its hand.
///
/// An enters trigger's mana payment (CR 603.6a + CR 118.12: "you may pay",
/// "unless you pay") is one more total. A price is not known when an
/// activation cost may be reduced or raised (CR 118.7), by the board or a
/// rider on the ability itself, when a cost with an {X} fits (CR 107.3a),
/// or past [`MAX_REPEATED_ACTIVATION_PRICES`] totals in all: each takes
/// any amount of mana. Every board grant is taken to apply to the card
/// ([`ActivationBoard`]), the stand-down direction.
fn post_cast_activation_totals(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    obj: &GameObject,
    (cast_before, cast_after): (&ManaCost, &ManaCost),
    reach: u32,
    colors: Option<&ManaSupply>,
) -> (Vec<ManaCost>, bool) {
    let mut totals: Vec<ManaCost> = Vec::new();
    let mut unknown = false;
    if !enters_as_permanent(&obj.card_types) {
        return (totals, unknown);
    }
    let board = ritual.activation_board(ctx);
    let creature = obj.card_types.core_types.contains(&CoreType::Creature);
    let hasty = !creature
        || board.haste
        || obj.has_keyword(&Keyword::Haste)
        || obj.static_definitions.iter_all().any(grants_haste);
    let modified = board.modifies_abilities
        || obj
            .static_definitions
            .iter_all()
            .any(modifies_ability_costs);
    let main_phase = own_main_phase(ctx);
    let fits = |total: &ManaCost| {
        total.mana_value() <= reach
            && colors.is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, total))
    };
    // Each mana payment and how many times it may be made.
    let mut payments: Vec<(ManaCost, u32)> = Vec::new();
    for ability in obj.abilities.iter() {
        let Some((cost, mana)) = battlefield_mana_activation(ability) else {
            continue;
        };
        let sorcery_speed = ability
            .activation_restrictions
            .iter()
            .any(|restriction| matches!(restriction, ActivationRestriction::AsSorcery));
        let categories = cost.categories();
        let taps = categories.contains(&CostCategory::TapsSelf)
            || categories.contains(&CostCategory::UntapsSelf);
        if (sorcery_speed && !main_phase && !board.as_instant)
            || (taps && !hasty)
            || (equips(ability) && !creature_to_equip(board, obj))
        {
            continue;
        }
        // CR 118.7: a rider changing the ability's own cost.
        let rider = ability.cost_reduction.is_some();
        if modified || rider || mana.has_x() || activation_has_x(ability) {
            unknown |= modified || rider || fits(&add_surcharge(cast_after, &mana));
            continue;
        }
        let turn_limit = ability
            .activation_restrictions
            .iter()
            .filter_map(|restriction| match restriction {
                ActivationRestriction::MaxTimesEachTurn { count } => Some(u32::from(*count)),
                _ => None,
            })
            .min()
            .unwrap_or(u32::MAX);
        let uses = if cost_spends_source(cost) || !activation_scales_with_mana(ability) {
            1
        } else {
            turn_limit.min(MAX_REPEATED_ACTIVATION_PRICES)
        };
        payments.push((mana, uses));
    }
    let entering_payments = obj
        .trigger_definitions
        .iter_unchecked()
        .map(|entry| &entry.definition)
        .filter(|trigger| {
            trigger.mode == TriggerMode::ChangesZone
                && trigger.destination == Some(Zone::Battlefield)
        })
        .filter_map(|trigger| trigger.execute.as_deref())
        .flat_map(|execute| collect_scoped_nodes(execute, AbilityScope::Potential))
        .flat_map(|node| {
            let paid = match &*node.effect {
                Effect::PayCost { cost, .. } => Some(cost),
                _ => None,
            };
            paid.into_iter()
                .chain(node.unless_pay.as_ref().map(|unless| &unless.cost))
        })
        .filter_map(activation_mana_cost);
    for mana in entering_payments {
        if mana.has_x() {
            unknown |= fits(&add_surcharge(cast_after, &mana));
        } else if mana.mana_value() > 0 {
            payments.push((mana, 1));
        }
    }
    let limit = MAX_REPEATED_ACTIVATION_PRICES as usize;
    for (mana, uses) in payments {
        let (mut before, mut after) = (cast_before.clone(), cast_after.clone());
        for _ in 0..uses {
            before = add_surcharge(&before, &mana);
            after = add_surcharge(&after, &mana);
            if !fits(&after) {
                break;
            }
            if totals.contains(&before) {
                continue;
            }
            if totals.len() == limit {
                return (totals, true);
            }
            totals.push(before.clone());
        }
    }
    (totals, unknown)
}

/// Whether `ability` is equip (CR 702.6a).
fn equips(ability: &AbilityDefinition) -> bool {
    ability.ability_tag == Some(AbilityTag::Equip)
}

/// CR 702.6a: whether an Equipment `obj` cast now would have a creature to
/// attach to: one the AI controls, or another creature card in its hand.
fn creature_to_equip(board: &ActivationBoard, obj: &GameObject) -> bool {
    let itself = obj.zone == Zone::Hand && obj.card_types.core_types.contains(&CoreType::Creature);
    board.controls_creature || board.creature_cards_in_hand > usize::from(itself)
}

/// CR 715.3d: casting `obj`'s Adventure `back` from hand and then its
/// creature from exile, which the ritual's mana may have to pay together;
/// its total goes to `push`, `None` when not known, unless the engine lists
/// no alternative cast `listed` that casts the back face rather than the
/// card itself ([`own_face_alternative_casts`]). The Adventure's price is
/// that cast's, or with several, its printed cost when no cost modification
/// applies. The creature is priced on the copy in exile with the permission
/// the Adventure leaves, once the Adventure has been cast
/// ([`SurchargePricing::after_casts`]).
fn adventure_then_creature(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    back: &BackFaceData,
    cost: &ManaCost,
    listed: &[DisplayAlternativeSpellCast],
    pricing: &SurchargePricing<'_>,
    push: &mut impl FnMut(Option<ManaCost>),
) {
    let clones = &pricing.ritual.clones;
    let Some(mut own_face) = own_face_alternative_casts(ctx.state, ctx.ai_player, obj.id, clones)
    else {
        return push(None);
    };
    // Each own-face cast accounts for one listed cast at most.
    let back_face_casts: Vec<_> = listed
        .iter()
        .filter(|alt| match own_face.iter().position(|own| own == *alt) {
            Some(index) => {
                own_face.swap_remove(index);
                false
            }
            None => true,
        })
        .collect();
    let unmodified = pricing.unmodified(ctx, cost);
    let adventure = match back_face_casts.as_slice() {
        [] => return,
        [only] => only.mana_cost.clone(),
        several if unmodified && several.iter().any(|alt| alt.mana_cost == back.mana_cost) => {
            back.mana_cost.clone()
        }
        _ => return push(None),
    };
    let creature = if unmodified {
        Some(cost.clone())
    } else {
        creature_after_adventure(ctx, obj, back, pricing)
    };
    push(creature.map(|creature| add_surcharge(&adventure, &creature)));
}

/// CR 715.3d: the price of casting `obj`'s creature from exile once its
/// Adventure `back` has been cast, on the copy; `None` when not known.
fn creature_after_adventure(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    back: &BackFaceData,
    pricing: &SurchargePricing<'_>,
) -> Option<ManaCost> {
    let permission = CastingPermission::AdventureCreature;
    pricing
        .copy(ctx)?
        .objects
        .get_mut(&obj.id)?
        .casting_permissions
        .push(permission);
    let prior = [spell_cast_record(obj, Some(back), obj.zone)];
    let price = pricing.after_casts(ctx, Zone::Exile, &NO_SURCHARGE, &prior, |copy, id| {
        display_spell_cost(copy, ctx.ai_player, id)
    });
    if let Some(Some(copy)) = pricing.copy.get() {
        if let Some(card) = copy.borrow_mut().objects.get_mut(&obj.id) {
            card.casting_permissions.pop();
        }
    }
    price
}

/// CR 702.138a: how many times the AI's graveyard pays `cost`, the non-mana
/// part of `obj`'s escape cost, one escape after another: each exile of a
/// fixed number of other cards there takes that many of them, with the
/// cards the ritual adds once it resolves ([`ritual_graveyard_cards`]), the
/// ritual itself not one of them for its own escape; any
/// other part is paid as often as [`cost_payments`] counts.
fn escape_payments(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    cost: &AbilityCost,
    ritual: &RitualCast,
) -> u32 {
    match cost {
        AbilityCost::Composite { costs } => costs
            .iter()
            .map(|cost| escape_payments(ctx, obj, cost, ritual))
            .min()
            .unwrap_or(u32::MAX),
        AbilityCost::Exile {
            count,
            zone: Some(Zone::Graveyard),
            ..
        } if *count != EXILE_COST_X && *count != EXILE_COST_ANY_NUMBER => {
            let others = ctx
                .state
                .graveyard_of(ctx.ai_player)
                .iter()
                .filter(|&&id| id != obj.id)
                .count();
            // The ritual's own escape exiles cards other than it.
            let own = obj.id == ritual.id && ritual_joins_the_graveyard(ctx, ritual);
            u32::try_from(others)
                .unwrap_or(u32::MAX)
                .saturating_add(ritual_graveyard_cards(ctx, ritual))
                .saturating_sub(u32::from(own))
                .checked_div(*count)
                .unwrap_or(u32::MAX)
        }
        other => cost_payments(ctx, obj, None, other, ritual.id),
    }
}

/// The surcharge that adds no mana.
const NO_SURCHARGE: ManaCost = ManaCost::Cost {
    shards: Vec::new(),
    generic: 0,
};

/// The mana a cast of a spell may add to the cost it is cast for (CR 601.2f).
struct Surcharges {
    /// The mana each way of paying the spell's surcharges adds, cheapest
    /// first, at most [`SURCHARGE_WAYS`] of them. The first is the least a
    /// cast adds: nothing, unless every mode choice costs mana (Spree, Tiered).
    ways: Vec<ManaCost>,
    /// Whether a surcharge may be paid any number of times, so a cast takes
    /// any amount of mana.
    repeatable: bool,
}

impl Surcharges {
    /// Whether some cast adds mana.
    fn add_mana(&self) -> bool {
        self.repeatable || self.ways.iter().any(|way| *way != NO_SURCHARGE)
    }
}

/// CR 601.2f: how a card's own face is priced with a surcharge paid, and how
/// a follow-up cast of the card from another zone is priced
/// ([`SurchargePricing::cost_from`]). Cost increases, the surcharge among
/// them, apply before cost reductions, and a cost floor applies last, so a
/// surcharge adds to the cost the engine displays only when no reduction or
/// floor may apply ([`SurchargePricing::reduced`]). Otherwise the engine
/// prices the cast on a copy of the state, made on first use at the expense
/// of the ritual's copies, in which the card raises its own cost by the
/// surcharge being priced; the card's mana cost is unchanged (CR 202.3). A
/// face-down cast has no text (CR 708.2), so it pays no surcharge: the
/// card's morph, megamorph and disguise are removed on the copy. A price is
/// not known (`None`) when no copy was left or the verdict is out of time.
struct SurchargePricing<'a> {
    obj: &'a GameObject,
    ritual: &'a RitualCast,
    reduced: OnceCell<bool>,
    /// The copy; `None` when none was left.
    copy: OnceCell<Option<RefCell<Box<GameState>>>>,
    /// The card's alternative casts on the copy with no surcharge.
    plain: OnceCell<Option<Vec<DisplayAlternativeSpellCast>>>,
    /// The card's alternative casts on the copy with each surcharge priced
    /// so far paid, listed once per surcharge.
    raised: RefCell<Vec<(ManaCost, Vec<DisplayAlternativeSpellCast>)>>,
}

impl<'a> SurchargePricing<'a> {
    fn for_card(ritual: &'a RitualCast, obj: &'a GameObject) -> Self {
        Self {
            obj,
            ritual,
            reduced: OnceCell::new(),
            copy: OnceCell::new(),
            plain: OnceCell::new(),
            raised: RefCell::new(Vec::new()),
        }
    }

    /// Whether a reduction, a floor or an increase that counts something may
    /// apply to the card's casts: it has affinity (CR 702.41a) or undaunted
    /// (CR 702.125a), a permission that changes its cost, or a static of its
    /// own, on either face, that does ([`varies_spell_costs`]), or one from
    /// off the card applies ([`RitualCast::board_reduces_costs`]).
    fn reduced(&self, ctx: &PolicyContext<'_>) -> bool {
        *self.reduced.get_or_init(|| {
            effective_keyword_instances(ctx.state, self.obj.id, KeywordKind::Unknown)
                .iter()
                .any(|keyword| matches!(keyword, Keyword::Affinity(_)))
                || object_has_effective_keyword_kind(ctx.state, self.obj.id, KeywordKind::Undaunted)
                || self
                    .obj
                    .casting_permissions
                    .iter()
                    .any(|permission| permission.cast_cost_modifier().is_some())
                || self
                    .obj
                    .static_definitions
                    .iter_all()
                    .chain(
                        self.obj
                            .back_face
                            .iter()
                            .flat_map(|back| back.static_definitions.iter_all()),
                    )
                    .any(varies_spell_costs)
                || self.ritual.board_reduces_costs(ctx)
        })
    }

    /// The copy, made on first use; `None` when none was left or the
    /// verdict is out of time.
    fn copy(&self, ctx: &PolicyContext<'_>) -> Option<std::cell::RefMut<'_, Box<GameState>>> {
        if ctx.deadline_expired() {
            return None;
        }
        self.copy
            .get_or_init(|| {
                let mut copy = self.ritual.clones.copy(ctx.state)?;
                if let Some(card) = copy.objects.get_mut(&self.obj.id) {
                    let face_down = |keyword: &Keyword| FACE_DOWN_KINDS.contains(&keyword.kind());
                    card.keywords.retain(|keyword| !face_down(keyword));
                    card.base_keywords.retain(|keyword| !face_down(keyword));
                    let mut raise = StaticDefinition::new(StaticMode::ModifyCost {
                        mode: CostModifyMode::Raise,
                        amount: NO_SURCHARGE,
                        spell_filter: None,
                        dynamic_count: None,
                        reach: CostReductionReach::SpillsToGeneric,
                    });
                    raise.affected = Some(TargetFilter::SelfRef);
                    raise.active_zones = vec![card.zone];
                    card.static_definitions.push(raise);
                }
                Some(RefCell::new(Box::new(copy)))
            })
            .as_ref()
            .map(RefCell::borrow_mut)
    }

    /// `base`, the own face's cost now, with `way` paid; `None` when not
    /// known.
    fn spell_cost(
        &self,
        ctx: &PolicyContext<'_>,
        base: &ManaCost,
        way: &ManaCost,
    ) -> Option<ManaCost> {
        if *way == NO_SURCHARGE {
            return Some(base.clone());
        }
        if !self.reduced(ctx) {
            return Some(add_surcharge(base, way));
        }
        let mut copy = self.copy(ctx)?;
        raise_own_cost(&mut copy, self.obj.id, way);
        display_spell_cost(&copy, ctx.ai_player, self.obj.id)
    }

    /// CR 118.9d: the alternative cast `alt` of the own face up with `way`
    /// paid; `None` when not known. On the copy, the cast is the one listed
    /// at the same place without a surcharge.
    fn alternative_cost(
        &self,
        ctx: &PolicyContext<'_>,
        alt: &DisplayAlternativeSpellCast,
        way: &ManaCost,
    ) -> Option<ManaCost> {
        if *way == NO_SURCHARGE {
            return Some(alt.mana_cost.clone());
        }
        if !self.reduced(ctx) {
            return Some(add_surcharge(&alt.mana_cost, way));
        }
        let plain = self
            .plain
            .get_or_init(|| self.listing(ctx, &NO_SURCHARGE))
            .as_ref()?;
        let mut raised = self.raised.borrow_mut();
        let index = match raised.iter().position(|(paid, _)| paid == way) {
            Some(index) => index,
            None => {
                raised.push((way.clone(), self.listing(ctx, way)?));
                raised.len() - 1
            }
        };
        let raised = &raised[index].1;
        if raised.len() != plain.len() {
            return None;
        }
        let mut prices = plain
            .iter()
            .zip(raised)
            .filter(|(listed, _)| *listed == alt)
            .map(|(_, raised)| &raised.mana_cost);
        let price = prices.next()?;
        prices.all(|other| other == price).then(|| price.clone())
    }

    /// The card's alternative casts on the copy with `way` paid.
    fn listing(
        &self,
        ctx: &PolicyContext<'_>,
        way: &ManaCost,
    ) -> Option<Vec<DisplayAlternativeSpellCast>> {
        let mut copy = self.copy(ctx)?;
        raise_own_cost(&mut copy, self.obj.id, way);
        Some(display_alternative_spell_casts(
            &copy,
            ctx.ai_player,
            self.obj.id,
        ))
    }

    /// CR 601.2f: what casting the card from `zone` with `way` paid costs
    /// once the casts `prior` of it from its zone now have put it there:
    /// `printed`, its cost there with no cost modification, plus `way` when
    /// no reduction or floor may apply and `base`, its cost now, is its
    /// printed mana cost; otherwise the engine's price on the copy
    /// ([`SurchargePricing::after_casts`]). `None` when not known.
    fn cost_from(
        &self,
        ctx: &PolicyContext<'_>,
        zone: Zone,
        base: &ManaCost,
        printed: ManaCost,
        way: &ManaCost,
        prior: &[SpellCastRecord],
    ) -> Option<ManaCost> {
        if self.unmodified(ctx, base) {
            return Some(add_surcharge(&printed, way));
        }
        self.after_casts(ctx, zone, way, prior, |copy, id| {
            display_spell_cost(copy, ctx.ai_player, id)
        })
    }

    /// `price` read on the copy with the card in `zone` and `way` paid, as
    /// if the AI had already made the casts `prior` from its zone now. Each
    /// cast counts toward the spells cast this turn and uses up the AI's
    /// first one-shot reduction for the next spell, and every next-spell
    /// modifier of the AI's goes with the first cast (CR 601.2f). The
    /// engine's test of whether a cast matches a reduction or modifier that
    /// names some spells is not reachable here, so with one of those
    /// pending for the AI the price is not known. The copy is restored
    /// afterwards.
    fn after_casts<T>(
        &self,
        ctx: &PolicyContext<'_>,
        zone: Zone,
        way: &ManaCost,
        prior: &[SpellCastRecord],
        price: impl FnOnce(&GameState, ObjectId) -> Option<T>,
    ) -> Option<T> {
        let ai = ctx.ai_player;
        let filtered_reduction = ctx
            .state
            .pending_spell_cost_reductions
            .iter()
            .any(|entry| entry.player == ai && entry.spell_filter.is_some());
        let filtered_modifier = ctx
            .state
            .pending_next_spell_modifiers
            .iter()
            .any(|entry| entry.player == ai && entry.spell_filter.is_some());
        if filtered_reduction || filtered_modifier {
            return None;
        }
        let mut copy = self.copy(ctx)?;
        let (id, owner, home) = (self.obj.id, self.obj.owner, self.obj.zone);
        raise_own_cost(&mut copy, id, way);
        let reductions = copy.pending_spell_cost_reductions.clone();
        let modifiers = copy.pending_next_spell_modifiers.clone();
        let mut used = 0;
        copy.pending_spell_cost_reductions.retain(|entry| {
            let uses = entry.player == ai && used < prior.len();
            used += usize::from(uses);
            !uses
        });
        if !prior.is_empty() {
            copy.pending_next_spell_modifiers
                .retain(|entry| entry.player != ai);
        }
        let cast_count = copy.spells_cast_this_turn;
        let own_casts = copy.spells_cast_this_turn_by_player.get(&ai).cloned();
        let earlier = u8::try_from(prior.len()).unwrap_or(u8::MAX);
        copy.spells_cast_this_turn = cast_count.saturating_add(earlier);
        let casts = copy.spells_cast_this_turn_by_player.entry(ai).or_default();
        casts.extend(prior.iter().cloned());
        let price = if zone == home {
            price(&copy, id)
        } else {
            move_scratch_card(&mut copy, id, owner, home, zone).and_then(|()| {
                let price = price(&copy, id);
                move_scratch_card(&mut copy, id, owner, zone, home).and(price)
            })
        };
        copy.pending_spell_cost_reductions = reductions;
        copy.pending_next_spell_modifiers = modifiers;
        copy.spells_cast_this_turn = cast_count;
        match own_casts {
            Some(own_casts) => {
                copy.spells_cast_this_turn_by_player.insert(ai, own_casts);
            }
            None => {
                copy.spells_cast_this_turn_by_player.remove(&ai);
            }
        }
        price
    }

    /// Whether the card's casts are priced as printed: no reduction or floor
    /// may apply, and `base`, its own face's cost now, is its printed mana
    /// cost.
    fn unmodified(&self, ctx: &PolicyContext<'_>, base: &ManaCost) -> bool {
        !self.reduced(ctx) && *base == self.obj.mana_cost
    }
}

/// CR 601.2i: the record a cast of `obj` from `from_zone` leaves, cast as
/// its own face or as `back`.
fn spell_cast_record(
    obj: &GameObject,
    back: Option<&BackFaceData>,
    from_zone: Zone,
) -> SpellCastRecord {
    let (name, card_types, keywords, colors, mana_cost) = match back {
        Some(back) => (
            &back.name,
            &back.card_types,
            &back.keywords,
            &back.color,
            &back.mana_cost,
        ),
        None => (
            &obj.name,
            &obj.card_types,
            &obj.keywords,
            &obj.color,
            &obj.mana_cost,
        ),
    };
    // CR 715.2a: a spell cast from an Adventure card's own face still has an
    // Adventure.
    let has_adventure = back.is_none()
        && obj
            .back_face
            .as_ref()
            .is_some_and(|back| back.layout_kind == Some(LayoutKind::Adventure));
    SpellCastRecord {
        name: name.clone(),
        core_types: card_types.core_types.clone(),
        supertypes: card_types.supertypes.clone(),
        subtypes: card_types.subtypes.clone(),
        keywords: keywords.clone(),
        colors: colors.clone(),
        mana_value: mana_cost.mana_value(),
        has_x_in_cost: mana_cost.has_x(),
        has_adventure,
        from_zone,
        spell_object_id: Some(obj.id),
        ..SpellCastRecord::default()
    }
}

/// Moves `id` from `from` to `to` on a scratch copy of the state, keeping
/// the object; `None` unless both are a hand, a library, a graveyard, exile
/// or the command zone.
fn move_scratch_card(
    copy: &mut GameState,
    id: ObjectId,
    owner: PlayerId,
    from: Zone,
    to: Zone,
) -> Option<()> {
    let seat = owner.0 as usize;
    let held = |zone| !matches!(zone, Zone::Battlefield | Zone::Stack);
    if !held(from) || !held(to) || copy.players.get(seat).is_none() {
        return None;
    }
    let others = |other: &ObjectId| *other != id;
    match from {
        Zone::Hand => copy.players[seat].hand.retain(others),
        Zone::Library => copy.players[seat].library.retain(others),
        Zone::Graveyard => copy.graveyard_of_mut(owner).retain(others),
        Zone::Exile => copy.exile.retain(others),
        Zone::Command => copy.command_zone.retain(others),
        Zone::Battlefield | Zone::Stack => return None,
    }
    match to {
        Zone::Hand => copy.players[seat].hand.push_back(id),
        Zone::Library => copy.players[seat].library.push_front(id),
        Zone::Graveyard => copy.graveyard_of_mut(owner).push_back(id),
        Zone::Exile => copy.exile.push_back(id),
        Zone::Command => copy.command_zone.push_back(id),
        Zone::Battlefield | Zone::Stack => return None,
    }
    copy.objects.get_mut(&id)?.zone = to;
    Some(())
}

/// Sets the cost increase [`SurchargePricing::for_card`] gave `object` on
/// `copy` to `way`.
fn raise_own_cost(copy: &mut GameState, object: ObjectId, way: &ManaCost) {
    let Some(card) = copy.objects.get_mut(&object) else {
        return;
    };
    let Some(last) = card.static_definitions.len().checked_sub(1) else {
        return;
    };
    if let Some(StaticDefinition {
        mode: StaticMode::ModifyCost { amount, .. },
        ..
    }) = card.static_definitions.get_mut(last)
    {
        *amount = way.clone();
    }
}

/// The keywords that cast a card face down: morph, megamorph (CR 702.37) and
/// disguise (CR 702.168).
const FACE_DOWN_KINDS: [KeywordKind; 3] = [
    KeywordKind::Morph,
    KeywordKind::Megamorph,
    KeywordKind::Disguise,
];

/// How many ways of paying a spell's surcharges [`spell_surcharges`] keeps.
const SURCHARGE_WAYS: usize = 16;

/// How many independent optional costs [`spell_surcharges`] combines.
const OPTIONAL_COST_LEGS: usize = 4;

/// CR 601.2b + CR 601.2f: the mana a cast of `obj` may add to its cost, with
/// the AI's other cards beside `ritual`: its mode choices
/// ([`modal_surcharges`]); kicker (CR 702.33a), "and/or" kicker paid either
/// way or both (CR 702.33b), or another optional additional cost that
/// includes mana; offspring (CR 702.175a); and splicing each card in hand
/// whose splice quality the spell has (CR 702.47a). Multikicker (CR
/// 702.33c), strive's cost for each target beyond the first, squad (CR
/// 702.157a) and replicate (CR 702.56a) may be paid any number of times. A
/// cost whose non-mana part [`cost_payments`] counts no payment of is not
/// offered. `None` when no legal mode choice exists.
fn spell_surcharges(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    ritual: ObjectId,
) -> Option<Surcharges> {
    let payable = |cost: &AbilityCost| cost_payments(ctx, obj, None, cost, ritual) > 0;
    let mut groups = match &obj.modal {
        Some(modal) => modal_surcharges(ctx, obj, modal, ritual)?,
        None => Vec::new(),
    };
    let mut repeatable = obj.strive_cost.is_some();
    let mut legs: Vec<ManaCost> = Vec::new();
    let optional = match &obj.additional_cost {
        Some(AdditionalCost::Optional {
            cost,
            repeatability,
            ..
        }) => Some((std::slice::from_ref(cost), *repeatability)),
        Some(AdditionalCost::Kicker {
            costs,
            repeatability,
        }) => Some((costs.as_slice(), *repeatability)),
        Some(AdditionalCost::Choice(_) | AdditionalCost::Required(_)) | None => None,
    };
    if let Some((costs, repeatability)) = optional {
        for cost in costs.iter().filter(|cost| payable(cost)) {
            let Some(mana) = activation_mana_cost(cost).filter(adds_mana) else {
                continue;
            };
            if repeatability.is_repeatable() {
                repeatable = true;
            } else {
                legs.push(mana);
            }
        }
    }
    let keywords = |kind| effective_keyword_instances(ctx.state, obj.id, kind);
    for keyword in keywords(KeywordKind::Offspring) {
        if let Keyword::Offspring(mana) = keyword {
            if adds_mana(&mana) && !legs.contains(&mana) {
                legs.push(mana);
            }
        }
    }
    let self_cost_adds_mana = adds_mana(&obj.mana_cost);
    // Squad has no keyword kind of its own, so it is read off the card.
    repeatable |= obj
        .keywords
        .iter()
        .chain(&keywords(KeywordKind::Replicate))
        .any(|keyword| match keyword {
            Keyword::Squad(mana) | Keyword::Replicate(ReplicateCost::Mana(mana)) => match mana {
                ManaCost::Cost { .. } => adds_mana(mana),
                ManaCost::NoCost => false,
                ManaCost::SelfManaCost
                | ManaCost::SelfManaValue
                | ManaCost::SelfManaCostReduced { .. } => self_cost_adds_mana,
            },
            _ => false,
        });
    legs.extend(splice_costs(ctx, obj, ritual));
    legs.truncate(OPTIONAL_COST_LEGS);
    groups.extend(legs.into_iter().map(|leg| vec![NO_SURCHARGE, leg]));
    let mut ways = vec![NO_SURCHARGE];
    for group in groups {
        let mut combined: Vec<ManaCost> = Vec::new();
        for way in &ways {
            for extra in &group {
                let total = add_surcharge(way, extra);
                if !combined.contains(&total) {
                    combined.push(total);
                }
            }
        }
        combined.sort_by_key(ManaCost::mana_value);
        combined.truncate(SURCHARGE_WAYS);
        ways = combined;
    }
    Some(Surcharges { ways, repeatable })
}

/// Whether paying `cost` takes mana: a positive amount, or an {X}.
fn adds_mana(cost: &ManaCost) -> bool {
    matches!(cost, ManaCost::Cost { .. }) && (cost.mana_value() > 0 || cost.has_x())
}

/// CR 702.47a: the splice cost of each other card in the AI's hand, beside
/// `ritual`, that may be spliced onto `obj`: one whose "splice onto
/// [subtype]" names a subtype the spell has.
fn splice_costs(ctx: &PolicyContext<'_>, obj: &GameObject, ritual: ObjectId) -> Vec<ManaCost> {
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return Vec::new();
    };
    player
        .hand
        .iter()
        .filter(|&&id| id != obj.id && id != ritual)
        .filter_map(|id| ctx.state.objects.get(id))
        .filter_map(|card| {
            card.keywords.iter().find_map(|keyword| match keyword {
                Keyword::Splice { subtype, cost } => Some((subtype, cost)),
                _ => None,
            })
        })
        .filter(|(subtype, cost)| obj.card_types.subtypes.contains(subtype) && adds_mana(cost))
        .map(|(_, cost)| cost.clone())
        .collect()
}

/// CR 700.2 + CR 601.2b: the mana each legal mode choice of `obj` adds, one
/// group per independent choice: the costs of the chosen modes (Spree, CR
/// 702.172a; Tiered, CR 702.183a), the escalate cost for each mode beyond the
/// first (CR 702.120a), and the entwine cost for choosing every mode (CR
/// 702.42a). A mode with no legal target cannot be chosen
/// (`spell_modal_unavailable_modes`), and a cost whose non-mana part
/// [`cost_payments`] counts too few payments of, beside `ritual`, is not
/// offered. `None` when no choice of the modes that cost mana is legal.
fn modal_surcharges(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    modal: &ModalChoice,
    ritual: ObjectId,
) -> Option<Vec<Vec<ManaCost>>> {
    let mut modal = modal_choice_for_player(
        ctx.state,
        ctx.ai_player,
        obj.id,
        modal,
        &SpellContext::default(),
    );
    // CR 700.2i: a pawprint modal's maximum is a point budget, not a count.
    if modal.mode_pawprints.is_empty() {
        modal.max_choices = modal.max_choices.min(modal.mode_count);
    }
    let modes = modal_spell_mode_abilities(obj);
    let unavailable =
        spell_modal_unavailable_modes(ctx.state, obj.id, ctx.ai_player, &modal, &modes);
    let available = (0..modal.mode_count)
        .filter(|mode| !unavailable.contains(mode))
        .count();
    let payments = |cost: &AbilityCost| cost_payments(ctx, obj, None, cost, ritual);
    let mut groups = Vec::new();
    if !modal.mode_costs.is_empty() {
        let mut choices: Vec<ManaCost> = Vec::new();
        for indices in generate_modal_index_sequences(&modal) {
            if indices.iter().any(|mode| unavailable.contains(mode)) {
                continue;
            }
            let Some(costs) = indices
                .iter()
                .map(|&mode| modal.mode_costs.get(mode))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let total = sum_mana_costs(costs);
            if !choices.contains(&total) {
                choices.push(total);
            }
        }
        if choices.is_empty() {
            return None;
        }
        groups.push(choices);
    }
    let escalate = effective_keyword_instances(ctx.state, obj.id, KeywordKind::Escalate)
        .into_iter()
        .find_map(|keyword| match keyword {
            Keyword::Escalate(cost) => Some(cost),
            _ => None,
        });
    if let Some(cost) = escalate {
        if let Some(mana) = activation_mana_cost(&cost).filter(adds_mana) {
            let extra_modes = modal
                .max_choices
                .min(modal.mode_count)
                .min(available)
                .saturating_sub(1);
            let extra_modes = u32::try_from(extra_modes)
                .unwrap_or(u32::MAX)
                .min(payments(&cost))
                .min(SURCHARGE_WAYS as u32);
            groups.push(
                (0..=extra_modes)
                    .map(|times| sum_mana_costs(std::iter::repeat_n(&mana, times as usize)))
                    .collect(),
            );
        }
    }
    if let Some(cost) = modal.entwine_cost.as_deref() {
        let every_mode = available == modal.mode_count && modal.mode_count > modal.min_choices;
        if let Some(mana) = activation_mana_cost(cost)
            .filter(adds_mana)
            .filter(|_| every_mode && payments(cost) > 0)
        {
            groups.push(vec![NO_SURCHARGE, mana]);
        }
    }
    Some(groups)
}

/// Every nonland card the AI may cast (or a card castable through an
/// alternative method, such as a Morph land) other than the ritual that costs
/// at most `reach` AND can legally be cast in this window. CR 601.3: the
/// engine says which cards a rule or effect lets the AI cast
/// (`spell_objects_available_to_cast`, given as `castable`): its hand, and its graveyard
/// (flashback, escape, a cast permission), exile (an impulse draw, a plotted
/// or foretold card) or the top of its library. A card outside its hand is
/// priced at what the engine charges from where it is ([`sink_spell_price`]),
/// so a flashback card costs its flashback cost. A commander in the command
/// zone is its own sink ([`collect_commander_sinks`]).
///
/// CR 304.1 + CR 702.8a: an instant, or a card with flash, is castable whenever
/// the AI has priority, so it counts unconditionally. CR 307.1: everything else
/// is sorcery-speed and counts only during a main phase of the AI's own turn.
/// The empty-stack half of CR 307.1 is deliberately not required — CR 106.4
/// empties the pool at the end of the *phase*, so mana made while a spell is on
/// the stack is still there for a main-phase cast once the stack clears.
///
/// Another ritual is not a sink: chaining rituals defers the question this
/// policy is asking rather than answering it. Its mana may add to the
/// ritual's reach instead ([`assess_chained_bursts`]).
///
/// `colors` is `Some` when the ritual's own output (plus floating mana) is all
/// the mana left (see step 3b of [`assess_ritual_cast`]); a sink must then also
/// have its coloured pips covered by it.
fn collect_castable_spell_sinks(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    castable: &[ObjectId],
    reach: u32,
    colors: Option<&ManaSupply>,
    sinks: &mut Vec<Sink>,
) {
    sinks.extend(
        castable
            .iter()
            .filter_map(|oid| ctx.state.objects.get(oid))
            .filter(|obj| obj.zone != Zone::Command && !is_mana_producer_spell(obj))
            .filter_map(|obj| {
                spell_sink(
                    ctx,
                    obj,
                    obj.mana_cost.mana_value(),
                    reach,
                    colors,
                    ritual,
                    "ritual_sink_present",
                )
            }),
    );
}

/// CR 307.1: whether this is a main phase of the AI's own turn — the window in
/// which sorcery-speed casts and activations are legal.
pub(super) fn own_main_phase(ctx: &PolicyContext<'_>) -> bool {
    turn_decision_maker(ctx.state) == ctx.ai_player
        && matches!(
            ctx.state.phase,
            Phase::PreCombatMain | Phase::PostCombatMain
        )
}

/// CR 304.1 + CR 702.8a: an instant, or a card with flash, is castable whenever
/// the AI has priority. CR 307.1: everything else is sorcery-speed and needs
/// `main_phase`.
fn castable_in_window(obj: &GameObject, main_phase: bool) -> bool {
    obj.card_types.core_types.contains(&CoreType::Instant) || has_flash(obj) || main_phase
}

/// Every commander the AI owns in the command zone that could be cast from
/// there with `reach` in this window. CR 903.8: the cast costs the commander's
/// mana cost plus {2} for each previous cast from the command zone, so the tax
/// is part of the price the ritual has to cover.
fn collect_commander_sinks(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    reach: u32,
    colors: Option<&ManaSupply>,
    sinks: &mut Vec<Sink>,
) {
    sinks.extend(
        ctx.state
            .command_zone
            .iter()
            .filter_map(|id| ctx.state.objects.get(id).map(|obj| (*id, obj)))
            .filter(|(_, obj)| {
                obj.owner == ctx.ai_player && obj.is_commander && !is_mana_producer_spell(obj)
            })
            .filter_map(|(id, obj)| {
                let printed_with_tax = obj
                    .mana_cost
                    .mana_value()
                    .saturating_add(commander_tax(ctx.state, id));
                spell_sink(
                    ctx,
                    obj,
                    printed_with_tax,
                    reach,
                    colors,
                    ritual,
                    "ritual_sink_commander",
                )
            }),
    );
}

/// Every activated ability the AI can activate whose mana cost the ritual
/// could pay: the mana buys an activation rather than a card (an X sink, an
/// equip, a counter put on for each activation). On the battlefield, its own
/// permanents' abilities, and another player's the engine lets it activate
/// ([`activatable_permanents`], [`ai_may_activate`]). Off it, the abilities
/// the engine lets it activate from a card in
/// its hand, a graveyard or exile (CR 113.6b + CR 602.2: cycling, CR 702.29a;
/// a graveyard return; an ability of an exiled card), read from the same
/// definitions the engine offers them from. The ritual's own abilities are
/// skipped: casting it takes it off its hand.
///
/// CR 605.1a: a mana ability is never a sink — it makes mana rather than
/// spending it. CR 602.2: activating pays the ability's costs, so the mana
/// component of the cost is what the ritual buys, and a cost whose non-mana
/// parts [`cost_payments`] counts no payment of, with the ritual cast, is no
/// sink. CR 702.6a + CR
/// 307.1: an "activate only as a sorcery" ability (equip, unearth) is legal
/// only in the AI's own main phase, the same window the spell scan applies to
/// sorcery-speed cards.
fn collect_activation_sinks(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    pass: &SinkPass<'_>,
    off_battlefield: &[ActivationSource<'_>],
    sinks: &mut Vec<Sink>,
) {
    let main_phase = own_main_phase(ctx);
    for obj in activatable_permanents(ctx) {
        sinks.extend(
            obj.abilities
                .iter()
                .enumerate()
                .filter(|(_, ability)| ai_may_activate(ctx, obj, ability))
                .filter_map(|(index, ability)| {
                    activation_sink(ctx, obj, index, ability, ritual, pass, main_phase)
                }),
        );
    }
    for (obj, abilities) in off_battlefield {
        for (index, ability) in abilities {
            if activation_source_and_activator_are_structurally_eligible(
                ctx.state,
                ctx.ai_player,
                obj.id,
                ability,
            ) {
                sinks.extend(activation_sink(
                    ctx, obj, *index, ability, ritual, pass, main_phase,
                ));
            }
        }
    }
}

/// The mana-costed special actions the AI may take now, as sinks: turning a
/// face-down permanent it controls face up (CR 116.2b), at the cost
/// [`turn_face_up_price`] reads; foretelling a card from its hand during its
/// own turn for {2} (CR 116.2h + CR 702.143a); and ninjutsu from its hand or
/// command zone while it has an unblocked attacker to return, in the steps
/// the engine allows it (CR 702.49a), at the cost the engine charges. Each
/// is one sink, open-ended with an {X}, within `reach` and, when the mana
/// left is all the bursts', `colors`. A card off the battlefield is one
/// sink with its casts ([`sink_needing_the_ritual`]). A face-down permanent
/// an effect keeps face down is a sink the engine doesn't offer, which keeps
/// the ritual, the stand-down direction. `None`, the ritual unassessed, when
/// a disguise cost varies with the game or the AI controls a static that
/// changes what one of these actions costs (CR 118.7a). Looks at the AI's
/// permanents, which [`assess_sinks_in`] bounds, and at its hand, which
/// [`off_battlefield_activation_sources`] has already looked through.
fn collect_special_action_sinks(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    reach: u32,
    colors: Option<&ManaSupply>,
    excluded: &[ObjectId],
    sinks: &mut Vec<Sink>,
) -> Option<()> {
    let mut found: Vec<(ObjectId, SpecialActionSink, ManaCost)> = Vec::new();
    for obj in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|obj| obj.controller == ctx.ai_player && obj.face_down)
    {
        match turn_face_up_price(obj) {
            ActionPrice::Mana(mana) => found.push((obj.id, SpecialActionSink::TurnFaceUp, mana)),
            ActionPrice::NotMana => {}
            ActionPrice::Varies => return None,
        }
    }
    if ctx.state.active_player == ctx.ai_player {
        let hand = ctx
            .state
            .players
            .get(ctx.ai_player.0 as usize)
            .into_iter()
            .flat_map(|player| player.hand.iter());
        for &id in hand {
            if id != ritual.id && effective_foretell_cost(ctx.state, id).is_some() {
                found.push((
                    id,
                    SpecialActionSink::Foretell,
                    ManaCost::generic(FORETELL_ACTION_COST),
                ));
            }
        }
    }
    for (id, _, variant, mana) in ninjutsu_family_activatable_sources(ctx.state, ctx.ai_player) {
        if ninjutsu_timing_ok(&ctx.state.phase, &variant)
            && !returnable_creatures_for_variant(ctx.state, ctx.ai_player, &variant).is_empty()
        {
            found.push((id, SpecialActionSink::Ninjutsu, mana));
        }
    }
    for (object, action, mana) in found {
        if object == ritual.id || excluded.contains(&object) {
            continue;
        }
        let changes = ritual.action_cost_changes(ctx);
        let cost_may_change = match action {
            SpecialActionSink::TurnFaceUp => changes.turn_face_up,
            SpecialActionSink::Foretell => changes.foretell,
            SpecialActionSink::Ninjutsu => false,
        };
        if cost_may_change {
            return None;
        }
        let mana_value = mana.mana_value();
        let fits = (mana_value > 0 || mana.has_x())
            && mana_value <= reach
            && colors.is_none_or(|supply| supply_covers_cost(ctx, supply, object, &mana));
        if !fits {
            continue;
        }
        sinks.push(Sink {
            kind: "ritual_sink_special_action",
            object,
            demand: if mana.has_x() {
                SinkDemand::OpenEnded
            } else {
                SinkDemand::Fixed
            },
            source: SinkSource::SpecialAction { action, mana },
            mana_value,
            extra_prices: Vec::new(),
            own_prices: None,
            graveyard: GraveyardUse::Untouched,
        });
    }
    Some(())
}

/// What casting the ritual triggers off the battlefield
/// ([`off_battlefield_cast_payoffs`]).
#[derive(Debug, Clone, Copy, Default)]
struct OffBoardCastPayoffs {
    /// A cast payoff of the AI's: an emblem's (CR 114.4), a trigger's that
    /// functions in the command zone (CR 113.6b), or a delayed trigger's
    /// (CR 603.7a) that does something other than copy the spell, whether or
    /// not it copies it too.
    pays_off: bool,
    /// A delayed trigger, anyone's, that copies the spell (CR 707.10).
    copies: bool,
}

/// CR 114.4 + CR 603.7a: the cast payoffs off the battlefield that casting
/// `ritual` triggers: an object the AI controls in the command zone that
/// pays off casts there ([`command_zone_object_pays_off_casts`]), not a
/// commander's that functions only on the battlefield, and each delayed
/// trigger, of any player's, waiting for a spell cast that the ritual's
/// cast matches ([`cast_trigger_matches`]).
/// One that copies the spell copies the ritual; one of the AI's that does
/// anything else as well pays off the cast.
/// `None`, the ritual unassessed, past [`MAX_SINK_SCAN_OBJECTS`] objects in
/// the command zone or delayed triggers.
fn off_battlefield_cast_payoffs(
    ctx: &PolicyContext<'_>,
    ritual: &GameObject,
) -> Option<OffBoardCastPayoffs> {
    if ctx.state.command_zone.len() > MAX_SINK_SCAN_OBJECTS
        || ctx.state.delayed_triggers.len() > MAX_SINK_SCAN_OBJECTS
    {
        return None;
    }
    let mut payoffs = OffBoardCastPayoffs {
        pays_off: ctx
            .state
            .command_zone
            .iter()
            .filter_map(|id| ctx.state.objects.get(id))
            .filter(|obj| obj.controller == ctx.ai_player)
            .any(command_zone_object_pays_off_casts),
        copies: false,
    };
    for delayed in &ctx.state.delayed_triggers {
        let matches = delayed_event_triggers(&delayed.condition).any(|trigger| {
            cast_trigger_matches(ctx, delayed.source_id, delayed.controller, trigger, ritual)
        });
        if !matches {
            continue;
        }
        let resolution = DelayedResolution::read(&delayed.ability);
        payoffs.copies |= resolution.copies;
        payoffs.pays_off |= resolution.does_more && delayed.controller == ctx.ai_player;
    }
    Some(payoffs)
}

/// CR 114.4 + CR 113.6b: whether `obj`, in the command zone, pays off its
/// controller's spell casts there: an emblem that does
/// ([`object_pays_off_casts`]), or a cast payoff trigger stated to function
/// there (CR 113.6p: a commander's or plane's that names the command zone).
pub(super) fn command_zone_object_pays_off_casts(obj: &GameObject) -> bool {
    let in_command_zone = obj
        .trigger_definitions
        .iter_unchecked()
        .map(|entry| &entry.definition)
        .filter(|definition| trigger_opts_in_to_command_zone(definition));
    (obj.is_emblem && object_pays_off_casts(obj)) || is_cast_payoff_parts(in_command_zone)
}

/// CR 603.7a: the event triggers a delayed trigger waits for, "whenever"
/// or "when next"; none for one that waits for a step, phase or turn, or
/// for an object to move.
pub(super) fn delayed_event_triggers(
    condition: &DelayedTriggerCondition,
) -> impl Iterator<Item = &TriggerDefinition> {
    let triggers = match condition {
        DelayedTriggerCondition::WheneverEvent { trigger, .. } => [Some(&**trigger), None],
        DelayedTriggerCondition::WhenNextEvent {
            trigger,
            or_trigger,
            ..
        } => [Some(&**trigger), or_trigger.as_deref()],
        DelayedTriggerCondition::AtNextPhase { .. }
        | DelayedTriggerCondition::AtNextPhaseForPlayer { .. }
        | DelayedTriggerCondition::AtBeginningOfAddedPhase { .. }
        | DelayedTriggerCondition::AtBeginningOfGrantedTurn { .. }
        | DelayedTriggerCondition::WhenLeavesPlay { .. }
        | DelayedTriggerCondition::WhenDies { .. }
        | DelayedTriggerCondition::WhenLeavesPlayFiltered { .. }
        | DelayedTriggerCondition::WhenEntersBattlefield { .. }
        | DelayedTriggerCondition::WhenDiesOrExiled { .. } => [None, None],
    };
    triggers.into_iter().flatten()
}

/// CR 601.1a: whether `mode` triggers on a spell being cast (playing a card
/// includes casting it).
pub(super) fn is_cast_trigger_mode(mode: &TriggerMode) -> bool {
    matches!(
        mode,
        TriggerMode::SpellCast
            | TriggerMode::SpellCastOrCopy
            | TriggerMode::SpellAbilityCast
            | TriggerMode::SpellAbilityCopy
            | TriggerMode::PlayCard
    )
}

/// CR 601.2i + CR 603.2: whether the AI casting `spell` sets off `trigger`,
/// a spell-cast trigger `controller` controls on `source`: the caster is
/// one it names, read against `controller` (any player when it names
/// none), and `spell` matches its card filter, as the engine evaluates it.
/// A caster named any other way counts, the stand-down direction.
pub(super) fn cast_trigger_matches(
    ctx: &PolicyContext<'_>,
    source: ObjectId,
    controller: PlayerId,
    trigger: &TriggerDefinition,
    spell: &GameObject,
) -> bool {
    let ai = ctx.ai_player;
    let caster_named = match &trigger.valid_target {
        None => true,
        Some(TargetFilter::Controller) => controller == ai,
        Some(TargetFilter::Opponent) => controller != ai,
        Some(TargetFilter::SpecificPlayer { id }) => *id == ai,
        Some(_) => true,
    };
    is_cast_trigger_mode(&trigger.mode)
        && caster_named
        && trigger.valid_card.as_ref().is_none_or(|filter| {
            matches_target_filter(
                ctx.state,
                spell.id,
                filter,
                &FilterContext::from_source_with_controller(source, controller),
            )
        })
}

/// What resolving a delayed trigger's ability does ([`DelayedResolution::read`]).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct DelayedResolution {
    /// An instruction may copy a spell (CR 707.10).
    pub(super) copies: bool,
    /// An instruction does something other than copy a spell.
    pub(super) does_more: bool,
}

impl DelayedResolution {
    /// Reads `root` and each instruction after it. An ability with more than
    /// [`MAX_STACK_ENTRY_NODES`] instructions is taken to do both.
    pub(super) fn read(root: &ResolvedAbility) -> Self {
        let mut resolution = Self::default();
        let mut pending = vec![root];
        let mut read = 0;
        while let Some(node) = pending.pop() {
            read += 1;
            if read > MAX_STACK_ENTRY_NODES {
                return Self {
                    copies: true,
                    does_more: true,
                };
            }
            if matches!(node.effect, Effect::CopySpell { .. }) {
                resolution.copies = true;
            } else {
                resolution.does_more = true;
            }
            pending.extend(
                [&node.sub_ability, &node.else_ability]
                    .into_iter()
                    .flatten()
                    .map(|next| &**next),
            );
        }
        resolution
    }
}

/// CR 116.2h + CR 702.143a: what foretelling a card costs.
const FORETELL_ACTION_COST: u32 = 2;

/// What an action costs, as far as the card says.
enum ActionPrice {
    Mana(ManaCost),
    /// It can't be taken for mana.
    NotMana,
    /// Its mana cost varies with the game.
    Varies,
}

/// CR 702.37e + CR 702.168d + CR 701.40b: what turning the face-down `obj`
/// face up costs, as the engine reads it: its face's first morph, megamorph
/// or disguise cost, else a manifested creature card's mana cost. A morph
/// cost that is not mana is no mana sink.
fn turn_face_up_price(obj: &GameObject) -> ActionPrice {
    let Some(face) = obj.back_face.as_ref() else {
        return ActionPrice::NotMana;
    };
    let keyword_price = face.keywords.iter().find_map(|keyword| match keyword {
        Keyword::Morph(MorphCost::Mana(cost))
        | Keyword::Morph(MorphCost::NonMana(AbilityCost::Mana { cost }))
        | Keyword::Megamorph(cost)
        | Keyword::Disguise(DisguiseCost::Mana(cost)) => Some(ActionPrice::Mana(cost.clone())),
        Keyword::Morph(MorphCost::NonMana(_)) => Some(ActionPrice::NotMana),
        Keyword::Disguise(DisguiseCost::Reduced { .. }) => Some(ActionPrice::Varies),
        _ => None,
    });
    keyword_price.unwrap_or_else(|| {
        if face.card_types.core_types.contains(&CoreType::Creature)
            && !matches!(face.mana_cost, ManaCost::NoCost)
        {
            ActionPrice::Mana(face.mana_cost.clone())
        } else {
            ActionPrice::NotMana
        }
    })
}

/// CR 118.7a: which special actions a static the AI controls changes what
/// it pays for.
#[derive(Debug, Clone, Copy, Default)]
struct ActionCostChanges {
    turn_face_up: bool,
    foretell: bool,
}

impl ActionCostChanges {
    /// One walk of the battlefield's functioning statics.
    fn read(ctx: &PolicyContext<'_>) -> Self {
        let mut changes = Self::default();
        for (obj, definition) in battlefield_active_statics(ctx.state) {
            let StaticMode::ReduceActionCost { action, amount, .. } = definition.mode else {
                continue;
            };
            if obj.controller != ctx.ai_player || amount == 0 {
                continue;
            }
            match action {
                SpecialAction::TurnFaceUp => changes.turn_face_up = true,
                SpecialAction::Foretell => changes.foretell = true,
                SpecialAction::CompanionToHand
                | SpecialAction::UnlockDoor
                | SpecialAction::Plot
                | SpecialAction::RollPlanarDie
                | SpecialAction::EndContinuousEffect
                | SpecialAction::Suspend => {}
            }
        }
        changes
    }
}

/// Whether the AI may spend mana in this window on an action whose cost or
/// legality only the engine reads, so no veto stands. In its own main
/// phase: unlocking a door of a Room it controls (CR 116.2m + CR 709.5e) or
/// rolling the planar die once more (CR 116.2i + CR 901.9), each priced
/// only as it is taken; putting its companion into its hand, a fixed {3}
/// (CR 116.2g) whose legality the engine keeps to itself; or plotting from
/// the top of its library (CR 702.170f). In any window: paying to end an
/// effect it controls (CR 116.2c), or casting the copy of the prepare spell
/// of a permanent it controls that is prepared (CR 722.3c), a cast whose
/// timing is that spell's own. Reads the AI's permanents and the game's
/// transient continuous effects, both of which [`too_large_to_scan`]
/// bounds.
fn unpriced_special_action_may_be_taken(ctx: &PolicyContext<'_>) -> bool {
    let main_phase = own_main_phase(ctx);
    let effects = &ctx.state.transient_continuous_effects;
    let ends_an_effect = effects
        .iter()
        .any(|effect| effect.controller == ctx.ai_player && effect.end_permission.is_some());
    let companion_waits = main_phase
        && ctx
            .state
            .players
            .get(ctx.ai_player.0 as usize)
            .and_then(|player| player.companion.as_ref())
            .is_some_and(|companion| !companion.used);
    let rolls_again = main_phase
        && ctx.state.active_player == ctx.ai_player
        && ctx.state.format_config.format.is_planechase_family()
        && ctx.state.planar_controller.is_some()
        && !planar_die_roll_cost(ctx.state, ctx.ai_player).is_without_paying_mana();
    let permanent_action = || {
        ctx.state
            .battlefield
            .iter()
            .filter_map(|id| ctx.state.objects.get(id))
            .filter(|obj| obj.controller == ctx.ai_player)
            .any(|obj| {
                obj.prepared.is_some()
                    || (main_phase
                        && (!eligible_doors(ctx.state, obj.id, DoorLockOp::Unlock).is_empty()
                            || obj.static_definitions.iter_unchecked().any(|definition| {
                                matches!(definition.mode, StaticMode::TopOfLibraryPlotPermission)
                            })))
            })
    };
    ends_an_effect || companion_waits || rolls_again || permanent_action()
}

/// The most cards off the battlefield [`off_battlefield_activation_sources`]
/// looks at for one verdict.
const MAX_OFF_BATTLEFIELD_SCAN: usize = 256;

/// A card off the battlefield and its activated abilities there
/// (`activated_ability_definitions`).
type ActivationSource<'a> = (&'a GameObject, Vec<(usize, AbilityDefinition)>);

/// CR 113.6b + CR 108.4a: the cards off the battlefield whose activated
/// abilities the AI may activate, as the engine enumerates them: its hand,
/// every graveyard (a shared one once) and exile, each card but the
/// `ritual` the AI owns (a card there has no controller) or whose text lets
/// it activate, that has an activated ability there, printed or granted
/// (cycling, a graveyard grant: `activated_ability_definitions`), with
/// those abilities. `None` when there are more than
/// [`MAX_OFF_BATTLEFIELD_SCAN`] cards to look at or the verdict runs out of
/// time.
fn off_battlefield_activation_sources<'a>(
    ctx: &'a PolicyContext<'_>,
    ritual: ObjectId,
) -> Option<Vec<ActivationSource<'a>>> {
    let state = ctx.state;
    let hand = state
        .players
        .get(ctx.ai_player.0 as usize)
        .into_iter()
        .flat_map(|player| player.hand.iter());
    let graveyards = state
        .players
        .iter()
        .filter(|player| state.zone_storage_seat(Zone::Graveyard, player.id) == player.id)
        .flat_map(|player| state.graveyard_of(player.id));
    let mut sources = Vec::new();
    for (looked_at, id) in hand.chain(graveyards).chain(state.exile.iter()).enumerate() {
        if looked_at >= MAX_OFF_BATTLEFIELD_SCAN || ctx.deadline_expired() {
            return None;
        }
        let Some(obj) = state.objects.get(id) else {
            continue;
        };
        if obj.id == ritual
            || (obj.owner != ctx.ai_player
                && !object_permits_non_controller_activation(state, ctx.ai_player, obj))
        {
            continue;
        }
        let abilities = activated_ability_definitions(state, obj.id);
        if abilities
            .iter()
            .any(|(_, ability)| ability.kind == AbilityKind::Activated)
        {
            sources.push((obj, abilities));
        }
    }
    Some(sources)
}

/// `obj`'s activated ability `index` as a sink: a non-mana ability whose
/// timing allows it in this window ([`activation_timing_allows`]; on the
/// battlefield, a `{T}` or `{Q}` one its permanent can pay,
/// [`pays_its_own_tap_symbols`]), whose non-mana costs [`cost_payments`]
/// counts at least one payment of once `ritual` is cast, and whose mana
/// cost spends some mana (or has an {X}) within the pass's reach. Its other
/// restrictions aren't read, which can only keep the ritual.
///
/// A cost that discards its card from the AI's hand or sacrifices it from
/// the battlefield puts it into the AI's graveyard, and its uses from there
/// in this window ([`graveyard_follow_ups`]) are paid for beside the
/// activation ([`follow_up_demand`]): a total the sources pay now
/// is one more price for a set, and one they can't, or an {X} use the
/// ritual pays more of, keeps the ritual. So is a card its library search
/// finds ([`search_follow_ups`]) and its use, and a card it draws or looks
/// at and keeps ([`draw_follow_ups`]) when the ritual must be cast first
/// ([`Deliveries::draws_need_the_ritual_first`]: the sources can't pay the
/// activation and the ritual together). Such an activation that costs no
/// mana is a sink for its follow-ups alone.
fn activation_sink(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
    ritual: &RitualCast,
    pass: &SinkPass<'_>,
    main_phase: bool,
) -> Option<Sink> {
    if ability.kind != AbilityKind::Activated || is_mana_ability(ability) {
        return None;
    }
    let board = ritual.activation_board(ctx);
    if !activation_timing_allows(ctx, board, obj, index, ability, main_phase)
        || ability.cost.is_none()
    {
        return None;
    }
    let cost = activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index)?;
    if obj.zone == Zone::Battlefield
        && !pays_its_own_tap_symbols(ctx, board, obj, &cost.categories())
    {
        return None;
    }
    let mana = activation_mana_cost(&cost).unwrap_or(NO_SURCHARGE);
    let mana_value = mana.mana_value();
    let spends_mana = mana_value > 0 || mana.has_x();
    let to_graveyard = matches!(obj.zone, Zone::Hand | Zone::Battlefield)
        && cost_puts_source_into_graveyard(&cost);
    let deliveries = Deliveries::of(std::iter::once(ability));
    let delivers = !deliveries.searches.is_empty() || !deliveries.draws.is_empty();
    if (!spends_mana && !to_graveyard && !delivers)
        || mana_value > pass.reach
        || cost_payments(ctx, obj, Some(ability), &cost, ritual.id) == 0
    {
        return None;
    }
    let follow_ups = if to_graveyard {
        graveyard_follow_ups(ctx, ritual, obj, obj.zone, main_phase)
    } else {
        FollowUps::default()
    };
    if !spends_mana && follow_ups.is_empty() && !delivers {
        return None;
    }
    let mut sink = Sink {
        kind: "ritual_sink_activation",
        object: obj.id,
        demand: activation_demand(ctx, obj, index, ability, ritual),
        source: SinkSource::Activation {
            index,
            mana: mana.clone(),
        },
        mana_value,
        extra_prices: Vec::new(),
        own_prices: None,
        graveyard: if cost_exiles_from_graveyard(&cost) {
            GraveyardUse::Exiles
        } else {
            GraveyardUse::Untouched
        },
    };
    let demand = follow_up_demand(ctx, ritual, pass, obj, index, &mana, follow_ups);
    if keeps_the_ritual_with(&mut sink, index, GRAVEYARD_FOLLOW_UP, demand) {
        return Some(sink);
    }
    if !deliveries.searches.is_empty() {
        let found = search_follow_ups(ctx, ritual, obj, &deliveries.searches, main_phase);
        let demand = follow_up_demand(ctx, ritual, pass, obj, index, &mana, found);
        if keeps_the_ritual_with(&mut sink, index, SEARCH_FOLLOW_UP, demand) {
            return Some(sink);
        }
    }
    let draws_first = deliveries.draws_need_the_ritual_first(|| {
        let together = sum_mana_costs([&mana, &ritual.cost]);
        sources_cannot_pay(ctx, ritual, obj.id, index, &together, pass.available)
    });
    if draws_first {
        let drawn = draw_follow_ups(ctx, ritual, &deliveries.draws, main_phase);
        let demand = follow_up_demand(ctx, ritual, pass, obj, index, &mana, drawn);
        if keeps_the_ritual_with(&mut sink, index, DRAW_FOLLOW_UP, demand) {
            return Some(sink);
        }
    }
    // A use that spends no mana sinks nothing without a follow-up.
    (spends_mana || !sink.extra_prices.is_empty()).then_some(sink)
}

/// How many prices with a follow-up one sink takes for a set
/// ([`Sink::extra_prices`]) before it takes any amount of mana instead:
/// half of what [`some_set_only_the_ritual_pays`] combines.
const MAX_FOLLOW_UP_PRICES: usize = SUBSET_PROBE_PRICES / 2;

/// Applies `demand`, for follow-ups of `sink`'s activation `index`, to the
/// sink: totals the sources pay now are more prices for a set, up to
/// [`MAX_FOLLOW_UP_PRICES`] in all; a total they can't pay, an open-ended
/// one or more prices than that keep the ritual, under the reason `kind`.
/// Whether the sink now keeps it.
fn keeps_the_ritual_with(
    sink: &mut Sink,
    index: usize,
    kind: &'static str,
    demand: FollowUpDemand,
) -> bool {
    match demand {
        FollowUpDemand::Absent => false,
        FollowUpDemand::Priced { prices, graveyard } => {
            for price in prices {
                if !sink.extra_prices.contains(&price) {
                    sink.extra_prices.push(price);
                }
            }
            sink.extra_prices.sort_by_key(ManaCost::mana_value);
            sink.graveyard = sink.graveyard.merge(graveyard);
            if sink.extra_prices.len() <= MAX_FOLLOW_UP_PRICES {
                return false;
            }
            sink.kind = kind;
            sink.demand = SinkDemand::OpenEnded;
            true
        }
        FollowUpDemand::Unpaid(total) => {
            sink.kind = kind;
            sink.mana_value = total.mana_value();
            sink.source = SinkSource::ActivationThenFollowUp { index, mana: total };
            true
        }
        FollowUpDemand::OpenEnded => {
            sink.kind = kind;
            sink.demand = SinkDemand::OpenEnded;
            true
        }
    }
}

/// The reason kind of an activation sink its card's uses from the
/// graveyard keep the ritual for ([`follow_up_demand`]).
const GRAVEYARD_FOLLOW_UP: &str = "ritual_sink_graveyard_follow_up";

/// The reason kind of a sink the card its library search finds keeps the
/// ritual for ([`search_follow_ups`]).
const SEARCH_FOLLOW_UP: &str = "ritual_sink_search_follow_up";

/// The reason kind of a sink a card it draws, or looks at and keeps, keeps
/// the ritual for ([`draw_follow_ups`]).
const DRAW_FOLLOW_UP: &str = "ritual_sink_draw_follow_up";

/// The uses of a card in this window once something has put it where it
/// may be used again: its owner's graveyard ([`graveyard_follow_ups`]), or
/// wherever a library search or draw leaves it ([`search_follow_ups`],
/// [`draw_follow_ups`]).
#[derive(Debug, Default)]
struct FollowUps {
    /// The mana of each use, with how it uses the graveyard.
    prices: Vec<(ManaCost, GraveyardUse)>,
    /// A use whose cost a modifier may change
    /// ([`graveyard_cast_cost_may_change`], or an activation-cost change,
    /// CR 118.7), or whose card is not known: its price is not known
    /// without a copy of the state, so it takes any amount of mana.
    unknown: bool,
    /// How many cards the uses are spread over.
    cards: DeliveredCards,
}

impl FollowUps {
    fn is_empty(&self) -> bool {
        self.prices.is_empty() && !self.unknown
    }

    /// Adds a use at `price` that spends some mana, once.
    fn push(&mut self, price: ManaCost, graveyard: GraveyardUse) {
        if (price.mana_value() > 0 || price.has_x())
            && !self.prices.iter().any(|(listed, _)| *listed == price)
        {
            self.prices.push((price, graveyard));
        }
    }

    fn merge(&mut self, other: FollowUps) {
        self.unknown |= other.unknown;
        if other.cards == DeliveredCards::Several {
            self.cards = DeliveredCards::Several;
        }
        for (price, graveyard) in other.prices {
            self.push(price, graveyard);
        }
    }
}

/// CR 400.7 + CR 113.6b: how `obj`, a card the AI owns, may be used again
/// from its graveyard in this window once it is put there from `from`: its
/// hand, discarded by a cost (CR 701.9a: cycling, CR 702.29a), the
/// battlefield, sacrificed by one (CR 701.21a), the stack, resolving
/// (CR 608.2n), or its library, found by a search (CR 701.23a). Nothing
/// follows for a token (CR 111.7), or when a replacement may put it
/// elsewhere ([`may_skip_the_graveyard`]).
///
/// - Its printed abilities that function in a graveyard: embalm
///   (CR 702.128a), eternalize (CR 702.129a), unearth (CR 702.84a), encore
///   (CR 702.141a), scavenge (CR 702.97a) and any other. Each is a non-mana
///   ability whose timing allows it in this window
///   ([`activation_timing_allows`]) and whose non-mana costs are payable
///   once the card is there ([`graveyard_cost_payable`]). Its cost is read
///   where the card is now, so one an activation-cost change may apply to
///   (CR 118.7: on the board, the card, or a rider of the ability's own)
///   is not known.
/// - From its hand or the battlefield, its casts from there (CR 601.3):
///   flashback (CR 702.34a), harmonize (CR 702.180a), escape while other
///   cards there pay it (CR 702.138a, [`escape_payments`]), jump-start with
///   another card in hand (CR 702.133a), retrace with a land card in hand
///   (CR 702.81a), its aftermath half (CR 702.127a), disturb (CR 702.146a),
///   and a static letting a player cast spells from a graveyard, taken to
///   admit it ([`ActivationBoard::graveyard_casts`]), the stand-down
///   direction. Each is priced as printed when its face is castable in this
///   window; a cost modification that may apply, an increase or otherwise
///   ([`graveyard_cast_cost_may_change`]), leaves them not known. A card
///   resolved from the stack has its casts from there priced with its
///   first cast ([`same_card_follow_ups`]).
///
/// The card itself is no other card to discard or exile for these: it
/// left its hand, and [`escape_payments`] and [`cost_payments`] count the
/// graveyard without it.
fn graveyard_follow_ups(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    obj: &GameObject,
    from: Zone,
    main_phase: bool,
) -> FollowUps {
    let mut follow_ups = FollowUps::default();
    if obj.owner != ctx.ai_player || obj.is_token || may_skip_the_graveyard(ctx, obj, from) {
        return follow_ups;
    }
    let board = ritual.activation_board(ctx);
    let abilities_modified = board.modifies_abilities
        || obj
            .static_definitions
            .iter_all()
            .any(modifies_ability_costs);
    for (index, ability) in obj.abilities.iter().enumerate() {
        if ability.kind != AbilityKind::Activated
            || ability.activation_zone != Some(Zone::Graveyard)
            || is_mana_ability(ability)
            || !activation_timing_allows(ctx, board, obj, index, ability, main_phase)
        {
            continue;
        }
        let Some(cost) =
            activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index)
        else {
            continue;
        };
        let Some(mana) = activation_mana_cost(&cost) else {
            continue;
        };
        if !graveyard_cost_payable(ctx, obj, Some(ability), &cost, ritual.id) {
            continue;
        }
        // CR 118.7: its cost is read where the card is now, so a change the
        // board, the card or the ability's own rider makes to it may differ
        // once the card is in the graveyard.
        if abilities_modified || ability.cost_reduction.is_some() {
            follow_ups.unknown = true;
            continue;
        }
        follow_ups.push(mana, graveyard_use_of(&cost));
    }
    if from == Zone::Stack || obj.card_types.core_types.contains(&CoreType::Land) {
        return follow_ups;
    }
    let mut casts: Vec<(ManaCost, GraveyardUse)> = Vec::new();
    if castable_in_window(obj, main_phase) {
        match effective_flashback_cost(ctx.state, obj.id) {
            Some(FlashbackCost::Mana(mana)) => casts.push((mana, GraveyardUse::Untouched)),
            Some(FlashbackCost::NonMana(other))
                if graveyard_cost_payable(ctx, obj, None, &other, ritual.id) =>
            {
                let mana = activation_mana_cost(&other).unwrap_or(NO_SURCHARGE);
                casts.push((mana, graveyard_use_of(&other)));
            }
            Some(FlashbackCost::NonMana(_)) | None => {}
        }
        if let Some(mana) = effective_harmonize_cost(ctx.state, obj.id) {
            casts.push((mana, GraveyardUse::Untouched));
        }
        if let Some((mana, exile)) = effective_escape_data(ctx.state, obj.id) {
            if escape_payments(ctx, obj, &exile, ritual) > 0 {
                casts.push((mana, GraveyardUse::Exiles));
            }
        }
        if object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::JumpStart)
            && other_hand_cards(ctx, obj, ritual.id).next().is_some()
        {
            casts.push((obj.mana_cost.clone(), GraveyardUse::Untouched));
        }
        if object_has_effective_keyword_kind(ctx.state, obj.id, KeywordKind::Retrace)
            && other_land_cards_in_hand(ctx, obj, ritual.id) > 0
        {
            casts.push((obj.mana_cost.clone(), GraveyardUse::Untouched));
        }
        if board.graveyard_casts
            || obj
                .static_definitions
                .iter_all()
                .any(permits_graveyard_casts)
        {
            casts.push((obj.mana_cost.clone(), GraveyardUse::Untouched));
        }
    }
    if let Some(back) = obj.back_face.as_ref() {
        if back.card_types.core_types.contains(&CoreType::Instant) || main_phase {
            if back.keywords.contains(&Keyword::Aftermath) {
                casts.push((back.mana_cost.clone(), GraveyardUse::Untouched));
            }
            if let Some(mana) = effective_disturb_cost(ctx.state, obj.id) {
                casts.push((mana, GraveyardUse::Untouched));
            }
        }
    }
    if casts.is_empty() {
        return follow_ups;
    }
    if graveyard_cast_cost_may_change(ctx, ritual, obj) {
        follow_ups.unknown = true;
        return follow_ups;
    }
    for (price, graveyard) in casts {
        follow_ups.push(price, graveyard);
    }
    follow_ups
}

/// CR 601.2f: whether a cost modification may change what casting `obj`
/// from its graveyard costs, so its printed price there isn't its price: a
/// reduction, floor or counting increase ([`SurchargePricing::reduced`]),
/// or any increase, fixed ones included, from the board or the card
/// itself, on either face.
fn graveyard_cast_cost_may_change(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    obj: &GameObject,
) -> bool {
    ritual.activation_board(ctx).raises_spell_costs
        || obj
            .static_definitions
            .iter_all()
            .chain(
                obj.back_face
                    .iter()
                    .flat_map(|back| back.static_definitions.iter_all()),
            )
            .any(raises_spell_costs)
        || SurchargePricing::for_card(ritual, obj).reduced(ctx)
}

/// How many cards of the AI's library a delivery's follow-ups look through
/// ([`search_follow_ups`], [`draw_follow_ups`]).
const MAX_SEARCH_LIBRARY_SCAN: usize = 128;

/// How many cards an instruction may put where the AI may use them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum DeliveredCards {
    #[default]
    One,
    /// More than one, whose uses aren't priced together: a use of any one
    /// that fits takes any amount of mana.
    Several,
}

impl DeliveredCards {
    fn of(count: &QuantityExpr) -> Self {
        match count {
            QuantityExpr::Fixed { value } if *value <= 1 => Self::One,
            QuantityExpr::UpTo { max } => Self::of(max),
            _ => Self::Several,
        }
    }

    fn kept(keep_count: Option<u32>) -> Self {
        match keep_count {
            Some(0 | 1) => Self::One,
            _ => Self::Several,
        }
    }
}

/// A search of the AI's own library ([`library_searches`]).
struct LibrarySearch<'a> {
    /// What cards it can find.
    filter: &'a TargetFilter,
    cards: DeliveredCards,
    destination: SearchDestination<'a>,
}

/// Where an instruction leaves a card from the AI's library, for a use of
/// it in this window.
#[derive(Clone, Copy)]
enum SearchDestination<'a> {
    /// Its owner's hand, where it may be cast (CR 601.3) and its abilities
    /// that function there used.
    Hand,
    /// Exile, with a permission to cast it from there for the cards the
    /// filter admits, or for any card without one (CR 601.3).
    Exile(Option<&'a TargetFilter>),
    /// The top of its owner's library, where a permission may let it be cast
    /// ([`top_of_library_cast_grants`]).
    LibraryTop,
    /// Its owner's graveyard, where it may be used again
    /// ([`graveyard_follow_ups`]).
    Graveyard,
}

/// The first permission to cast cards from exile among `effects`, with the
/// cards it admits (CR 601.3).
fn exile_cast_permission<'a>(effects: &[&'a Effect]) -> Option<Option<&'a TargetFilter>> {
    effects.iter().find_map(|effect| match effect {
        Effect::GrantCastingPermission {
            permission: CastingPermission::PlayFromExile { card_filter, .. },
            ..
        } => Some(card_filter.as_ref()),
        _ => None,
    })
}

/// CR 701.23a + CR 700.2: the searches of its controller's own library in
/// `ability`, in each branch and mode it may take, with where the
/// instructions after each leave the card it finds: the first that moves
/// it. One that puts it onto the battlefield, elsewhere in the library, or
/// into exile without a permission to cast it from there isn't listed; nor
/// is one that splits what it finds between zones, or one whose
/// instructions cast the card without paying its mana cost (CR 118.9),
/// which spends no mana on it.
fn library_searches(ability: &AbilityDefinition) -> Vec<LibrarySearch<'_>> {
    collect_scoped_nodes(ability, AbilityScope::Potential)
        .into_iter()
        .filter_map(|node| {
            let Effect::SearchLibrary {
                source_zones,
                filter,
                count,
                target_player: None,
                split: None,
                ..
            } = &*node.effect
            else {
                return None;
            };
            if !source_zones.contains(&Zone::Library) {
                return None;
            }
            let after = node
                .sub_ability
                .as_deref()
                .map(collect_chain_effects)
                .unwrap_or_default();
            let casts_free = after.iter().any(|effect| {
                matches!(
                    effect,
                    Effect::CastFromZone {
                        without_paying_mana_cost: true,
                        ..
                    }
                )
            });
            if casts_free {
                return None;
            }
            let moved = after.iter().find(|effect| {
                matches!(
                    effect,
                    Effect::ChangeZone { .. } | Effect::PutAtLibraryPosition { .. }
                )
            })?;
            let destination = match moved {
                Effect::ChangeZone {
                    destination: Zone::Hand,
                    ..
                } => SearchDestination::Hand,
                Effect::ChangeZone {
                    destination: Zone::Graveyard,
                    ..
                } => SearchDestination::Graveyard,
                Effect::ChangeZone {
                    destination: Zone::Exile,
                    ..
                } => SearchDestination::Exile(exile_cast_permission(&after)?),
                Effect::PutAtLibraryPosition {
                    position: LibraryPosition::Top,
                    ..
                } => SearchDestination::LibraryTop,
                _ => return None,
            };
            Some(LibrarySearch {
                filter,
                cards: DeliveredCards::of(count),
                destination,
            })
        })
        .collect()
}

/// How a library draw gets its cards ([`LibraryDraw`]).
#[derive(Clone, Copy, PartialEq)]
enum DrawRoute {
    /// CR 121.1: drawn, which a draw prohibition or replacement may stop
    /// ([`can_draw_at_least_one`]).
    Draw,
    /// Looked at and kept in hand, or exiled with a permission to play them.
    Look,
}

/// Cards an instruction moves from the top of the AI's own library to
/// where it may use them, unseen until then (CR 401.2): drawn, looked at
/// and kept in hand, or exiled with a permission to play them.
struct LibraryDraw<'a> {
    route: DrawRoute,
    /// What a look may keep.
    filter: Option<&'a TargetFilter>,
    cards: DeliveredCards,
    destination: SearchDestination<'a>,
}

/// CR 121.1 + CR 700.2: the instructions in `ability`, in each branch and
/// mode it may take, that may move cards from the top of its controller's
/// own library into that player's hand, or into exile with a permission to
/// cast them from there: a draw that may be the controller's, a look that
/// keeps cards in hand, and an exile from the top followed by that
/// permission. A node whose "each player" scope leaves the controller out
/// isn't listed.
fn library_draws(ability: &AbilityDefinition) -> Vec<LibraryDraw<'_>> {
    collect_scoped_nodes(ability, AbilityScope::Potential)
        .into_iter()
        .filter(|node| {
            node.player_scope
                .as_ref()
                .is_none_or(scope_may_include_controller)
        })
        .filter_map(|node| match &*node.effect {
            Effect::Draw { count, target } if may_be_controller(target) => Some(LibraryDraw {
                route: DrawRoute::Draw,
                filter: None,
                cards: DeliveredCards::of(count),
                destination: SearchDestination::Hand,
            }),
            Effect::Dig {
                player,
                count,
                destination: Some(Zone::Hand),
                keep_count,
                keep_count_expr,
                filter,
                source: DigSource::Library,
                ..
            } if own_library(player) && *keep_count != Some(0) => Some(LibraryDraw {
                route: DrawRoute::Look,
                filter: Some(filter),
                cards: match (keep_count, keep_count_expr) {
                    (None, None) => DeliveredCards::of(count),
                    (_, Some(_)) => DeliveredCards::Several,
                    (Some(_), None) => DeliveredCards::kept(*keep_count),
                },
                destination: SearchDestination::Hand,
            }),
            Effect::ExileTop { player, count, .. } if own_library(player) => {
                let after = node
                    .sub_ability
                    .as_deref()
                    .map(collect_chain_effects)
                    .unwrap_or_default();
                Some(LibraryDraw {
                    route: DrawRoute::Look,
                    filter: None,
                    cards: DeliveredCards::of(count),
                    destination: SearchDestination::Exile(exile_cast_permission(&after)?),
                })
            }
            _ => None,
        })
        .collect()
}

/// Whether a library instruction's `player` is its controller.
fn own_library(player: &TargetFilter) -> bool {
    matches!(
        player,
        TargetFilter::Controller | TargetFilter::SourceController
    )
}

/// Whether a draw's `target` may be its controller: any but an opponent.
fn may_be_controller(target: &TargetFilter) -> bool {
    !matches!(
        target,
        TargetFilter::Opponent | TargetFilter::DefendingPlayer { .. }
    )
}

/// Whether an "each player" `scope` may include the controller of the
/// ability it scopes: every scope but an opponent-relative one, or one of
/// players who have lost. A scope naming a player by an event, a vote, a
/// choice or a target may be anyone, the direction that keeps the ritual.
fn scope_may_include_controller(scope: &PlayerFilter) -> bool {
    match scope {
        PlayerFilter::HasLostTheGame
        | PlayerFilter::Opponent
        | PlayerFilter::OpponentLostLife
        | PlayerFilter::OpponentGainedLife
        | PlayerFilter::OpponentDealtDamage { .. }
        | PlayerFilter::OpponentAttacked { .. }
        | PlayerFilter::OpponentAttackingEnchantedPlayer
        | PlayerFilter::OpponentOtherThanTriggering
        | PlayerFilter::DefendingPlayer => false,
        PlayerFilter::AllExcept { relation, .. }
        | PlayerFilter::PerformedActionThisWay { relation, .. }
        | PlayerFilter::ControlsCount { relation, .. }
        | PlayerFilter::PlayerAttribute { relation, .. }
        | PlayerFilter::TrackedSetPossessor { relation, .. } => {
            *relation != PlayerRelation::Opponent
        }
        PlayerFilter::AnyOf { filters } => filters.iter().any(scope_may_include_controller),
        PlayerFilter::Controller
        | PlayerFilter::All
        | PlayerFilter::HighestSpeed
        | PlayerFilter::ZoneChangedThisWay
        | PlayerFilter::OwnersOfCardsExiledBySource
        | PlayerFilter::TriggeringPlayer
        | PlayerFilter::TriggeringSourceController
        | PlayerFilter::OpponentOfTriggeringPlayer
        | PlayerFilter::OpponentOfTriggeringPlayerNotAttacked
        | PlayerFilter::VotedFor { .. }
        | PlayerFilter::ParentObjectTargetController
        | PlayerFilter::ChosenPlayer { .. }
        | PlayerFilter::ParentObjectTargetOwner
        | PlayerFilter::GrantingObjectCaster
        | PlayerFilter::TargetPlayer
        | PlayerFilter::DeclaredPlayers { .. } => true,
    }
}

/// CR 701.9a + CR 400.7: whether `ability` may move its controller's whole
/// hand away, in a branch or mode it may take: a discard of as many cards
/// as a hand holds, or a move of every card in a hand. Resolving it first
/// takes the ritual with it.
fn moves_the_hand_away(ability: &AbilityDefinition) -> bool {
    collect_scoped_nodes(ability, AbilityScope::Potential)
        .into_iter()
        .filter(|node| {
            node.player_scope
                .as_ref()
                .is_none_or(scope_may_include_controller)
        })
        .any(|node| match &*node.effect {
            Effect::Discard {
                count:
                    QuantityExpr::Ref {
                        qty: QuantityRef::HandSize { .. },
                    },
                target,
                ..
            } => may_be_controller(target),
            Effect::ChangeZoneAll {
                origin: Some(Zone::Hand),
                ..
            } => true,
            _ => false,
        })
}

/// What one or more abilities that resolve together deliver from the AI's
/// library ([`library_searches`], [`library_draws`]), and whether they may
/// move its hand away ([`moves_the_hand_away`]).
struct Deliveries<'a> {
    searches: Vec<LibrarySearch<'a>>,
    draws: Vec<LibraryDraw<'a>>,
    moves_hand: bool,
}

impl<'a> Deliveries<'a> {
    fn of(abilities: impl IntoIterator<Item = &'a AbilityDefinition>) -> Self {
        let mut deliveries = Self {
            searches: Vec::new(),
            draws: Vec::new(),
            moves_hand: false,
        };
        for ability in abilities {
            deliveries.searches.extend(library_searches(ability));
            deliveries.draws.extend(library_draws(ability));
            deliveries.moves_hand |= moves_the_hand_away(ability);
        }
        deliveries
    }

    /// CR 601.2h + CR 121.1: whether cards the draws deliver may need the
    /// ritual's mana: only when the ritual must be cast first. That is when
    /// resolving the draws first takes the ritual from the hand, or when
    /// the sources can't pay the sink's cost and the ritual's together
    /// (`locked_out`, counted and coloured), so a draw first leaves the
    /// ritual uncast. Otherwise drawing first and casting the ritual after
    /// does as well, and the ritual isn't needed now.
    fn draws_need_the_ritual_first(&self, locked_out: impl FnOnce() -> bool) -> bool {
        !self.draws.is_empty() && (self.moves_hand || locked_out())
    }
}

/// The abilities `obj`'s cast resolves: its spell's instructions
/// (CR 608.2), or, as a permanent, its own triggers on entering the
/// battlefield (CR 603.6a).
fn cast_resolutions(obj: &GameObject) -> impl Iterator<Item = &AbilityDefinition> {
    let spell = obj
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell);
    let entering = obj
        .trigger_definitions
        .iter_unchecked()
        .map(|entry| &entry.definition)
        .filter(|trigger| {
            enters_as_permanent(&obj.card_types)
                && trigger.mode == TriggerMode::ChangesZone
                && trigger.valid_card == Some(TargetFilter::SelfRef)
                && trigger.destination == Some(Zone::Battlefield)
        })
        .filter_map(|trigger| trigger.execute.as_deref());
    spell.chain(entering)
}

/// How much of its own library the AI may search.
#[derive(PartialEq)]
enum LibraryAccess {
    Whole,
    /// CR 701.23f: only its top cards, which it can't see (CR 401.2).
    Top,
    /// CR 701.23 + CR 609.3: none; a search of it does nothing. Or an
    /// opponent makes the AI's choices as it searches (CR 723.5) or takes
    /// what it finds (CR 614.1a), which leaves it nothing to use.
    Barred,
}

/// How much of its own library the AI may search, as the controller of
/// the spell or ability that searches: a static that bars it from
/// searching, as the searcher or as that controller, bars it; so does an
/// opponent's static that controls it while it searches its library
/// (CR 723.5), or an opponent's replacement of what happens to the cards it
/// finds (CR 614.1a), which the engine applies to each one. One that
/// restricts its searches to the top cards restricts it.
fn ai_library_access(ctx: &PolicyContext<'_>) -> LibraryAccess {
    let mut access = LibraryAccess::Whole;
    for (source, definition) in battlefield_active_statics(ctx.state) {
        let controller = definition.source_controller.unwrap_or(source.controller);
        let applies = |scope| {
            prohibition_scope_matches_player_anchored(
                scope,
                ctx.ai_player,
                source,
                controller,
                ctx.state,
            )
        };
        match &definition.mode {
            StaticMode::CantSearchLibrary { cause, .. } if applies(cause) => {
                return LibraryAccess::Barred;
            }
            StaticMode::ControlPlayersDuringOwnLibrarySearch { who }
                if controller != ctx.ai_player && applies(who) =>
            {
                return LibraryAccess::Barred;
            }
            StaticMode::RestrictLibrarySearchToTop { who, .. } if applies(who) => {
                access = LibraryAccess::Top;
            }
            _ => {}
        }
    }
    if opponent_takes_what_the_ai_finds(ctx) {
        return LibraryAccess::Barred;
    }
    access
}

/// CR 614.1a: whether a permanent an opponent of the AI controls has a
/// replacement of what happens to the cards a search finds that applies to
/// the AI, as an opponent of its controller or as any player.
fn opponent_takes_what_the_ai_finds(ctx: &PolicyContext<'_>) -> bool {
    ctx.state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|source| {
            !source.is_phased_out()
                && players::is_opponent(ctx.state, source.controller, ctx.ai_player)
        })
        .flat_map(|source| source.replacement_definitions.iter_all())
        .any(|replacement| {
            replacement.event == ReplacementEvent::SearchFound
                && matches!(
                    replacement.valid_player,
                    Some(ReplacementPlayerScope::Opponent | ReplacementPlayerScope::AnyPlayer)
                )
        })
}

/// CR 601.3 + CR 601.2a: the permissions to cast spells from the top of its
/// own library at their mana costs that the AI may use now, each with its
/// source and the cards it admits: on a permanent the AI controls, with no
/// alternative cost (CR 118.9), and not yet used this turn when it allows
/// one cast a turn.
fn top_of_library_cast_grants<'a>(ctx: &'a PolicyContext<'_>) -> Vec<(ObjectId, &'a TargetFilter)> {
    battlefield_active_statics(ctx.state)
        .filter(|(source, _)| source.controller == ctx.ai_player)
        .filter_map(|(source, definition)| match &definition.mode {
            StaticMode::TopOfLibraryCastPermission {
                library: ControllerRef::You,
                alt_cost: None,
                frequency,
                ..
            } if !(matches!(frequency, CastFrequency::OncePerTurn)
                && ctx
                    .state
                    .top_of_library_cast_permissions_used
                    .contains(&source.id)) =>
            {
                Some((source.id, definition.affected.as_ref()?))
            }
            _ => None,
        })
        .collect()
}

/// Whether a delivery's follow-ups may look through the AI's library: at
/// most [`MAX_SEARCH_LIBRARY_SCAN`] cards in a state not too large to scan
/// ([`too_large_to_scan`]). Not, which takes any amount of mana.
fn library_scannable(ctx: &PolicyContext<'_>) -> bool {
    ctx.state.library_of(ctx.ai_player).len() <= MAX_SEARCH_LIBRARY_SCAN && !too_large_to_scan(ctx)
}

/// CR 701.23a: the uses in this window of a card that one of `searches`,
/// of `source` with the AI as its controller (CR 112.2 / CR 113.8), may
/// find in the AI's library, its filter read with `source` and the AI. One
/// it leaves where the AI may cast it ([`SearchDestination`]) is used as
/// [`found_card_uses`] reads; one it puts into the graveyard is used from
/// there ([`graveyard_follow_ups`]). A search that may find more than one
/// card delivers several ([`DeliveredCards`]). Not known, which takes any
/// amount of mana: a library the AI may search only the top of
/// ([`ai_library_access`]), one [`library_scannable`] doesn't admit, or the
/// verdict running out of time while it looks. Nothing follows when the AI
/// can't search it.
fn search_follow_ups(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    source: &GameObject,
    searches: &[LibrarySearch<'_>],
    main_phase: bool,
) -> FollowUps {
    let mut follow_ups = FollowUps::default();
    if searches.is_empty() {
        return follow_ups;
    }
    let access = ai_library_access(ctx);
    if access == LibraryAccess::Barred {
        return follow_ups;
    }
    if access == LibraryAccess::Top || !library_scannable(ctx) {
        follow_ups.unknown = true;
        return follow_ups;
    }
    let library = ctx.state.library_of(ctx.ai_player);
    let filter_context = FilterContext::from_source_with_controller(source.id, ctx.ai_player);
    let top_grants = if searches
        .iter()
        .any(|search| matches!(search.destination, SearchDestination::LibraryTop))
    {
        top_of_library_cast_grants(ctx)
    } else {
        Vec::new()
    };
    let admits = |card: &GameObject, filter: &TargetFilter, context: &FilterContext| {
        matches_target_filter(ctx.state, card.id, filter, context)
    };
    for search in searches {
        let mut found = FollowUps::default();
        for card in library.iter().filter_map(|id| ctx.state.objects.get(id)) {
            if ctx.deadline_expired() {
                follow_ups.unknown = true;
                return follow_ups;
            }
            if !admits(card, search.filter, &filter_context) {
                continue;
            }
            let zone = match search.destination {
                SearchDestination::Graveyard => {
                    found.merge(graveyard_follow_ups(
                        ctx,
                        ritual,
                        card,
                        Zone::Library,
                        main_phase,
                    ));
                    continue;
                }
                SearchDestination::Hand => Some(Zone::Hand),
                SearchDestination::Exile(permitted) => permitted
                    .is_none_or(|filter| admits(card, filter, &FilterContext::neutral()))
                    .then_some(Zone::Exile),
                SearchDestination::LibraryTop => top_grants
                    .iter()
                    .any(|&(grant, filter)| {
                        let context =
                            FilterContext::from_source_with_controller(grant, ctx.ai_player);
                        admits(card, filter, &context)
                    })
                    .then_some(Zone::Library),
            };
            if let Some(zone) = zone {
                found.merge(found_card_uses(ctx, ritual, card, zone, main_phase));
            }
        }
        if !found.is_empty() {
            found.cards = search.cards;
        }
        follow_ups.merge(found);
    }
    follow_ups
}

/// CR 121.1 + CR 401.2: the uses in this window of a card `draws` may move
/// from the AI's library ([`library_draws`]): any card there, since the AI
/// can't see which is on top, read as [`found_card_uses`] does where it
/// lands, and what a look's filter keeps. Nothing follows from an empty
/// library (CR 121.4), or from a draw the engine finds delivers no card
/// ([`can_draw_at_least_one`]).
/// Not known, which takes any amount of mana: a library
/// [`library_scannable`] doesn't admit, or the verdict running out of time
/// while it looks.
fn draw_follow_ups(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    draws: &[LibraryDraw<'_>],
    main_phase: bool,
) -> FollowUps {
    let mut follow_ups = FollowUps::default();
    let library = ctx.state.library_of(ctx.ai_player);
    if library.is_empty() {
        return follow_ups;
    }
    let may_draw = OnceCell::new();
    let draws: Vec<&LibraryDraw<'_>> = draws
        .iter()
        .filter(|draw| {
            draw.route != DrawRoute::Draw
                || *may_draw.get_or_init(|| can_draw_at_least_one(ctx.state, ctx.ai_player))
        })
        .collect();
    if draws.is_empty() {
        return follow_ups;
    }
    if !library_scannable(ctx) {
        follow_ups.unknown = true;
        return follow_ups;
    }
    let neutral = FilterContext::neutral();
    let admits = |card: &GameObject, filter: Option<&TargetFilter>| {
        filter.is_none_or(|filter| matches_target_filter(ctx.state, card.id, filter, &neutral))
    };
    for draw in draws {
        let mut found = FollowUps::default();
        for card in library.iter().filter_map(|id| ctx.state.objects.get(id)) {
            if ctx.deadline_expired() {
                follow_ups.unknown = true;
                return follow_ups;
            }
            let (zone, permitted) = match draw.destination {
                SearchDestination::Exile(permitted) => (Zone::Exile, permitted),
                _ => (Zone::Hand, None),
            };
            if admits(card, draw.filter) && admits(card, permitted) {
                found.merge(found_card_uses(ctx, ritual, card, zone, main_phase));
            }
        }
        if !found.is_empty() {
            found.cards = draw.cards;
        }
        follow_ups.merge(found);
    }
    follow_ups
}

/// CR 118.9 + CR 702.37c + CR 702.119a: the mana a keyword of `card` lets
/// it be cast for instead of its mana cost, when fixed: evoke, dash, blitz,
/// spectacle, surge, prowl, overload, mutate, freerunning, warp, sneak,
/// web-slinging, cleave, bestow, awaken, prototype, impending, and the
/// card's own "more than meets the eye" face, each taken to be castable
/// whatever its condition, the direction that keeps the ritual; `{3}` for
/// a face-down cast by morph, megamorph or disguise. Emerge's cost less a
/// sacrificed creature's mana value isn't fixed: its coloured mana with an
/// {X} for the rest, any amount up to its printed generic mana.
fn keyword_alternative_costs(card: &GameObject) -> Vec<ManaCost> {
    let mut costs = Vec::new();
    for keyword in &card.keywords {
        let cost = match keyword {
            Keyword::Evoke(EvokeCost::Mana(mana))
            | Keyword::Blitz(BlitzCost::Mana(mana))
            | Keyword::Bestow(BestowCost::Mana(mana))
            | Keyword::Dash(mana)
            | Keyword::Spectacle(mana)
            | Keyword::Surge(mana)
            | Keyword::Prowl(mana)
            | Keyword::Overload(mana)
            | Keyword::Mutate(mana)
            | Keyword::Freerunning(mana)
            | Keyword::Warp(mana)
            | Keyword::Sneak(mana)
            | Keyword::WebSlinging(mana)
            | Keyword::Cleave(mana)
            | Keyword::MoreThanMeetsTheEye(mana)
            | Keyword::Awaken { cost: mana, .. }
            | Keyword::Prototype { cost: mana, .. }
            | Keyword::Impending { cost: mana, .. } => mana.clone(),
            Keyword::Morph(_) | Keyword::Megamorph(_) | Keyword::Disguise(_) => {
                ManaCost::generic(3)
            }
            Keyword::Emerge(emerge) => match &emerge.mana_cost {
                ManaCost::Cost { shards, .. } => ManaCost::Cost {
                    shards: shards
                        .iter()
                        .cloned()
                        .chain(std::iter::once(ManaCostShard::X))
                        .collect(),
                    generic: 0,
                },
                _ => continue,
            },
            _ => continue,
        };
        if matches!(cost, ManaCost::Cost { .. }) && !costs.contains(&cost) {
            costs.push(cost);
        }
    }
    costs
}

/// CR 709.3 + CR 715.3 + CR 720.3 + CR 712.11b: the cost of `card`'s other
/// face when it may be cast as a spell in this window: a split card's other
/// half, an Adventure, an Omen or a modal double-faced card's back face,
/// with a mana cost, an instant or a card with flash, or in the AI's main
/// phase. CR 702.102a: from the hand, a fused split card casts both halves
/// for both costs.
fn other_face_costs(card: &GameObject, zone: Zone, main_phase: bool) -> Vec<ManaCost> {
    let Some(back) = card.back_face.as_ref() else {
        return Vec::new();
    };
    let castable_layout = matches!(
        back.layout_kind,
        Some(LayoutKind::Split | LayoutKind::Adventure | LayoutKind::Omen | LayoutKind::Modal)
    );
    let in_window = back.card_types.core_types.contains(&CoreType::Instant)
        || back.keywords.contains(&Keyword::Flash)
        || main_phase;
    if !castable_layout || !in_window || !matches!(back.mana_cost, ManaCost::Cost { .. }) {
        return Vec::new();
    }
    let mut costs = vec![back.mana_cost.clone()];
    let fused = zone == Zone::Hand
        && back.layout_kind == Some(LayoutKind::Split)
        && card.keywords.contains(&Keyword::Fuse)
        && castable_in_window(card, main_phase)
        && matches!(card.mana_cost, ManaCost::Cost { .. });
    if fused {
        costs.push(sum_mana_costs([&card.mana_cost, &back.mana_cost]));
    }
    costs
}

/// The ways the AI may spend mana in this window on `card`, a card from its
/// library once an instruction has put it into `zone`: its hand, exile or
/// the top of its library, where a permission lets it be cast (CR 601.3).
///
/// - Its casts (CR 601.2f): its own face at its mana cost, or at an
///   alternative cost a keyword fixes ([`keyword_alternative_costs`]), when
///   it is castable in this window and doesn't only add mana; its other
///   face ([`other_face_costs`]). A required additional cost's mana is
///   added to each cast of its own face, which is cast only when the other
///   parts can be paid ([`graveyard_cost_payable`]). A cost modification
///   that may apply ([`graveyard_cast_cost_may_change`]) leaves them not
///   known.
/// - From the hand, its abilities that function there (CR 113.6b: cycling,
///   CR 702.29a; plot, CR 702.170a; suspend, CR 702.62a; and any other) that
///   aren't mana abilities, whose timing allows them in this window
///   ([`activation_timing_allows`]) and whose other costs can be paid, at
///   their mana; one an activation-cost change may apply to (CR 118.7) is
///   not known. And foretelling it, `{2}` in the AI's own turn
///   (CR 702.143a), not known when a static of the AI's changes that.
///
/// Uses that spend no mana are left out ([`FollowUps::push`]).
fn found_card_uses(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    card: &GameObject,
    zone: Zone,
    main_phase: bool,
) -> FollowUps {
    let mut uses = FollowUps::default();
    let mut casts: Vec<ManaCost> = Vec::new();
    let additional = match &card.additional_cost {
        Some(AdditionalCost::Required(cost)) => {
            graveyard_cost_payable(ctx, card, None, cost, ritual.id)
                .then(|| activation_mana_cost(cost).unwrap_or(NO_SURCHARGE))
        }
        _ => Some(NO_SURCHARGE),
    };
    if let Some(additional) =
        additional.filter(|_| castable_in_window(card, main_phase) && !is_mana_producer_spell(card))
    {
        let printed =
            matches!(card.mana_cost, ManaCost::Cost { .. }).then(|| card.mana_cost.clone());
        for cost in printed.into_iter().chain(keyword_alternative_costs(card)) {
            casts.push(add_surcharge(&cost, &additional));
        }
    }
    casts.extend(other_face_costs(card, zone, main_phase));
    if !casts.is_empty() {
        if graveyard_cast_cost_may_change(ctx, ritual, card) {
            uses.unknown = true;
        } else {
            for cast in casts {
                uses.push(cast, GraveyardUse::Untouched);
            }
        }
    }
    if zone != Zone::Hand {
        return uses;
    }
    let board = ritual.activation_board(ctx);
    let abilities_modified = board.modifies_abilities
        || card
            .static_definitions
            .iter_all()
            .any(modifies_ability_costs);
    for (index, ability) in card.abilities.iter().enumerate() {
        if ability.kind != AbilityKind::Activated
            || ability.activation_zone != Some(Zone::Hand)
            || is_mana_ability(ability)
            || !activation_timing_allows(ctx, board, card, index, ability, main_phase)
        {
            continue;
        }
        let Some(cost) =
            activation_cost_before_target_selection(ctx.state, ctx.ai_player, card.id, index)
        else {
            continue;
        };
        let Some(mana) = activation_mana_cost(&cost) else {
            continue;
        };
        if !graveyard_cost_payable(ctx, card, Some(ability), &cost, ritual.id) {
            continue;
        }
        // CR 118.7: a change to its cost read in the library may differ
        // once the card is in the hand.
        if abilities_modified || ability.cost_reduction.is_some() {
            uses.unknown = true;
            continue;
        }
        uses.push(mana, GraveyardUse::Untouched);
    }
    let foretells = card
        .keywords
        .iter()
        .any(|keyword| matches!(keyword, Keyword::Foretell(_)));
    if foretells && ctx.state.active_player == ctx.ai_player {
        if ritual.action_cost_changes(ctx).foretell {
            uses.unknown = true;
        } else {
            uses.push(
                ManaCost::generic(FORETELL_ACTION_COST),
                GraveyardUse::Untouched,
            );
        }
    }
    uses
}

/// CR 601.2f + CR 601.2h: a sink at `cast`, then each of `follow_ups`, paid
/// for as one total: each total within `reach` and, when given, `colors`,
/// with whether a price is not known and how the uses use the graveyard.
/// An {X} use takes the most X that `reach` leaves beside the rest
/// (CR 107.3a), so the sources must pay that much for it; one whose total
/// at X = 0 is out of reach doesn't follow. A use that fits among several
/// cards delivered together ([`DeliveredCards::Several`]), or more than
/// [`MAX_FOLLOW_UP_PRICES`] totals, take any amount of mana instead.
fn follow_up_totals(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    cast: &ManaCost,
    follow_ups: FollowUps,
    reach: u32,
    colors: Option<&ManaSupply>,
) -> (Vec<ManaCost>, bool, GraveyardUse) {
    let mut totals: Vec<ManaCost> = Vec::new();
    let mut graveyard = GraveyardUse::Untouched;
    for (price, use_) in follow_ups.prices {
        let total = add_surcharge(cast, &without_x(&price));
        let Some(spare) = reach.checked_sub(total.mana_value()) else {
            continue;
        };
        let total = if price.has_x() {
            add_surcharge(&total, &ManaCost::generic(spare))
        } else {
            total
        };
        let covered = colors.is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, &total));
        if covered && !totals.contains(&total) {
            graveyard = graveyard.merge(use_);
            totals.push(total);
        }
    }
    let several = follow_ups.cards == DeliveredCards::Several && !totals.is_empty();
    if several || totals.len() > MAX_FOLLOW_UP_PRICES {
        return (Vec::new(), true, graveyard);
    }
    (totals, follow_ups.unknown, graveyard)
}

/// How a use of a card from its graveyard uses that graveyard: a cost that
/// exiles other cards from there exiles from it (CR 702.138a); exiling the
/// card itself leaves the rest to other sinks.
fn graveyard_use_of(cost: &AbilityCost) -> GraveyardUse {
    if cost_exiles_from_graveyard(cost) {
        GraveyardUse::Exiles
    } else {
        GraveyardUse::Untouched
    }
}

/// Whether the AI can pay the non-mana part of `cost`, a use of `obj` once
/// it is in its graveyard, once: every part of a composite and one arm of
/// a choice (CR 118.12a). A part that spends the card itself (exiling it)
/// is paid once; a sacrifice comes from the AI's other permanents
/// ([`sacrifice_spares`]), since the card may have been sacrificed to get
/// there; anything else is what [`cost_payments`] counts, which leaves the
/// card and the ritual out of the hand and the card out of the graveyard.
fn graveyard_cost_payable(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    ability: Option<&AbilityDefinition>,
    cost: &AbilityCost,
    ritual: ObjectId,
) -> bool {
    match cost {
        AbilityCost::Composite { costs } => costs
            .iter()
            .all(|part| graveyard_cost_payable(ctx, obj, ability, part, ritual)),
        AbilityCost::OneOf { costs } => costs
            .iter()
            .any(|arm| graveyard_cost_payable(ctx, obj, ability, arm, ritual)),
        AbilityCost::Sacrifice(sacrifice) => sacrifice_spares(ctx, ritual, sacrifice, obj.id),
        part if cost_spends_source(part) => true,
        part => cost_payments(ctx, obj, ability, part, ritual) > 0,
    }
}

/// How an activation at `mana` that puts its card into the AI's graveyard
/// and the card's uses from there need the ritual's mana together.
#[derive(Debug)]
enum FollowUpDemand {
    /// No use follows that fits.
    Absent,
    /// Each total fits and the sources pay it now: more prices for a set
    /// ([`Sink::extra_prices`]), cheapest first, with the graveyard they use.
    Priced {
        prices: Vec<ManaCost>,
        graveyard: GraveyardUse,
    },
    /// A total that fits, which the sources can't pay now.
    Unpaid(ManaCost),
    /// An {X} use the ritual pays more of (CR 107.3a), or one whose price
    /// is not known.
    OpenEnded,
}

/// CR 601.2f + CR 601.2h: the activation `index` of `obj` at `mana`, then
/// each of `follow_ups`, paid for as one total. A total fits the pass's
/// reach and, when the mana left is all the bursts', its colours. One the
/// sources can't pay now ([`sources_cannot_pay`], a probe the assessment
/// has no budget for included) keeps the ritual. An {X} use is open-ended
/// when its total at X = 0 fits and the sources can't pay it with X as
/// large as the reach allows. A use whose price is not known, or one that
/// fits among several cards delivered together ([`DeliveredCards::Several`]),
/// is open-ended.
fn follow_up_demand(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    pass: &SinkPass<'_>,
    obj: &GameObject,
    index: usize,
    mana: &ManaCost,
    follow_ups: FollowUps,
) -> FollowUpDemand {
    if follow_ups.unknown {
        return FollowUpDemand::OpenEnded;
    }
    let fits = |total: &ManaCost| {
        total.mana_value() <= pass.reach
            && pass
                .colors
                .is_none_or(|supply| supply_covers_cost(ctx, supply, obj.id, &without_x(total)))
    };
    let unpaid =
        |total: &ManaCost| sources_cannot_pay(ctx, ritual, obj.id, index, total, pass.available);
    let mut prices: Vec<ManaCost> = Vec::new();
    let mut graveyard = GraveyardUse::Untouched;
    for (price, use_) in follow_ups.prices {
        let total = sum_mana_costs([mana, &price]);
        if !fits(&total) {
            continue;
        }
        if follow_ups.cards == DeliveredCards::Several {
            return FollowUpDemand::OpenEnded;
        }
        if total.has_x() {
            let spare = ManaCost::generic(pass.reach - total.mana_value());
            if unpaid(&sum_mana_costs([&without_x(&total), &spare])) {
                return FollowUpDemand::OpenEnded;
            }
            continue;
        }
        if unpaid(&total) {
            return FollowUpDemand::Unpaid(total);
        }
        graveyard = graveyard.merge(use_);
        if total != *mana && !prices.contains(&total) {
            prices.push(total);
        }
    }
    if prices.is_empty() {
        return FollowUpDemand::Absent;
    }
    prices.sort_by_key(ManaCost::mana_value);
    FollowUpDemand::Priced { prices, graveyard }
}

/// `cost` with its {X} symbols paid as 0.
fn without_x(cost: &ManaCost) -> ManaCost {
    match cost {
        ManaCost::Cost { shards, generic } => ManaCost::Cost {
            shards: shards
                .iter()
                .filter(|shard| !matches!(shard, ManaCostShard::X))
                .cloned()
                .collect(),
            generic: *generic,
        },
        other => other.clone(),
    }
}

/// How much of the ritual's mana `obj`'s activation `index` can use: any
/// amount for an {X} cost, a repeatable amount when more activations add up,
/// or more moves of an attachment pay off ([`attach_repeats`]), and
/// [`repeat_limit`] allows at least two with `ritual` cast, else its cost
/// once.
fn activation_demand(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
    ritual: &RitualCast,
) -> SinkDemand {
    let repeats = if activation_scales_with_mana(ability) {
        if activation_has_x(ability) {
            return SinkDemand::OpenEnded;
        }
        u32::MAX
    } else {
        attach_repeats(ctx, ritual, obj, ability)
    };
    if repeats < 2 {
        return SinkDemand::Fixed;
    }
    match repeat_limit(ctx, obj, index, ability, ritual.id).min(repeats) {
        limit @ 2.. => SinkDemand::Repeatable { limit },
        _ => SinkDemand::Fixed,
    }
}

/// How many activations of `ability`, which attaches `obj` itself, pay off
/// though a second attach adds nothing ([`repeat_adds_to`]), counted among
/// the hosts it may name: the objects the AI controls the attach admits,
/// besides `obj`. Each payoff below is held to what its trigger may still do
/// this turn ([`trigger_turn_cap`]), and the most any of them pays off is
/// taken.
///
/// - CR 702.6a: an equip targets a host each time it is activated, so a
///   trigger of the AI's on one of them becoming the target of an ability
///   like it ([`admits_own_activation`]) pays off every one, even naming the
///   host `obj` is attached to, where the attach does nothing (CR 701.3b):
///   without end when one such trigger isn't held to a number each turn,
///   else at most [`targeting_payoffs`].
/// - CR 701.3a: a trigger of `obj`'s on becoming attached or unattached
///   ([`own_move_triggers`]), or of the AI's on something like `obj` becoming
///   attached, pays off moves between any two hosts, its own among them:
///   without end, or as often as the trigger may each turn; with one host,
///   one move to it when it isn't `obj`'s own.
/// - `obj` pays each host other than its own off once by being attached
///   ([`attachment_pays_off`]).
///
/// An ability activated only once (CR 602.5b) pays off at most once.
fn attach_repeats(
    ctx: &PolicyContext<'_>,
    ritual: &RitualCast,
    obj: &GameObject,
    ability: &AbilityDefinition,
) -> u32 {
    if activated_only_once(ability) {
        return 0;
    }
    let Some(host_filter) = collect_chain_effects(ability)
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Attach {
                attachment: TargetFilter::SelfRef,
                target,
                ..
            } => Some(target),
            _ => None,
        })
    else {
        return 0;
    };
    let filter_context = FilterContext::from_source(ctx.state, obj.id);
    let hosts: Vec<ObjectId> = ctx
        .state
        .battlefield
        .iter()
        .filter(|&&id| id != obj.id)
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|candidate| candidate.controller == ctx.ai_player)
        .filter(|candidate| {
            matches_target_filter(ctx.state, candidate.id, host_filter, &filter_context)
        })
        .map(|candidate| candidate.id)
        .collect();
    let board = ritual.activation_board(ctx);
    let mut repeats = 0;
    if ability.target_choice_timing == TargetChoiceTiming::Stack {
        let watching: Vec<(Vec<bool>, Option<u32>)> = board
            .targeting_triggers
            .iter()
            .filter(|payoff| {
                payoff
                    .trigger
                    .valid_source
                    .as_ref()
                    .is_none_or(|source| admits_own_activation(source, ability))
            })
            .map(|payoff| {
                let watched = hosts
                    .iter()
                    .map(|&host| payoff.names(ctx.state, host) == Some(true))
                    .collect();
                (
                    watched,
                    trigger_turn_cap(ctx, &payoff.trigger, &payoff.ledger, ctx.ai_player),
                )
            })
            .collect();
        repeats = targeting_payoffs(&watching);
    }
    let own_host = obj
        .attached_to
        .as_ref()
        .and_then(|target| target.as_object());
    let own_host_stays = own_host.is_some_and(|host| hosts.contains(&host));
    let others = u32::try_from(hosts.len() - usize::from(own_host_stays)).unwrap_or(u32::MAX);
    // Moves between two or more hosts go on as long as the trigger allows;
    // with one, the only move is to it.
    let moves = |cap: Option<u32>| {
        let cap = cap.unwrap_or(u32::MAX);
        if hosts.len() >= 2 {
            cap
        } else {
            others.min(cap)
        }
    };
    // Every move sets off all of them together, so the one that may go on
    // longest sets the count.
    // CR 113.8: `obj`'s own triggers are its controller's, so they pay the
    // AI off only on a permanent it controls.
    let own = (obj.controller == ctx.ai_player)
        .then(|| own_move_triggers(obj))
        .into_iter()
        .flatten();
    let move_triggers = own.chain(
        board
            .attaching_triggers
            .iter()
            .filter(|payoff| payoff.names(ctx.state, obj.id) != Some(false))
            .map(|payoff| (&payoff.trigger, payoff.ledger.clone())),
    );
    for (trigger, ledger) in move_triggers {
        repeats = repeats.max(moves(trigger_turn_cap(
            ctx,
            trigger,
            &ledger,
            ctx.ai_player,
        )));
    }
    if attachment_pays_off(obj) {
        repeats = repeats.max(others);
    }
    repeats
}

/// How many more times `trigger`, a trigger `controller` controls whose
/// limit is spent under `ledger`, may trigger this turn on what the AI does,
/// when it is held to a number (CR 603.2): a once-each-turn or once-each-game
/// trigger once unless it has triggered already, one that triggers only the
/// first N times each turn N less the times it has, a "do this only once each
/// turn" one once unless `controller` has taken its action this turn
/// (CR 603.2h), another held to one event once, and none on a turn or phase
/// it doesn't trigger in (`controller`'s turn, an opponent's of
/// `controller`, or `controller`'s main phase, CR 505.1), for one only a
/// source controlled by a player other than the one it names sets off when
/// the AI acts (CR 109.5), or for one only an opponent's life loss sets off.
/// `None` when it isn't held:
/// a trigger on "one or more" objects becoming a target
/// (`TriggerMode::BecomesTargetOnce`) triggers once for each spell or
/// ability, as often as they target.
fn trigger_turn_cap(
    ctx: &PolicyContext<'_>,
    trigger: &TriggerDefinition,
    ledger: &TriggerDefinitionRef,
    controller: PlayerId,
) -> Option<u32> {
    let state = ctx.state;
    let unless_spent = |spent: &HashSet<TriggerDefinitionRef>| u32::from(!spent.contains(ledger));
    let none_unless = |holds: bool| (!holds).then_some(0);
    match trigger.constraint.as_ref()? {
        TriggerConstraint::OncePerTurn {
            spent_by: TriggerLimitSpend::Triggering,
        } => Some(unless_spent(&state.triggers_fired_this_turn)),
        TriggerConstraint::OncePerGame => Some(unless_spent(&state.triggers_fired_this_game)),
        TriggerConstraint::MaxTimesPerTurn { max } => Some(
            max.saturating_sub(
                state
                    .trigger_fire_counts_this_turn
                    .get(ledger)
                    .copied()
                    .unwrap_or(0),
            ),
        ),
        // CR 603.2h: it triggers only while its controller hasn't taken the
        // indicated action this turn.
        TriggerConstraint::OncePerTurn {
            spent_by: TriggerLimitSpend::IndicatedAction,
        } => Some(u32::from(
            !state
                .trigger_indicated_actions_this_turn
                .contains(&(ledger.clone(), controller)),
        )),
        TriggerConstraint::NthSpellThisTurn { .. }
        | TriggerConstraint::NthDrawThisTurn { .. }
        | TriggerConstraint::AtClassLevel { .. } => Some(1),
        TriggerConstraint::OncePerOpponentPerTurn => Some(0),
        // CR 109.5: "you" is the trigger's controller; what the AI does is
        // set off by a source the AI controls.
        TriggerConstraint::EventSourceControlledBy { controller: scope } => {
            none_unless(match scope {
                ControllerRef::You => controller == ctx.ai_player,
                ControllerRef::Opponent => players::is_opponent(state, controller, ctx.ai_player),
                // A player named by a target, choice or event isn't known
                // before the AI acts.
                _ => false,
            })
        }
        TriggerConstraint::OnlyDuringOpponentsTurn => {
            none_unless(players::is_opponents_turn(state, controller))
        }
        TriggerConstraint::OnlyDuringYourTurn => {
            none_unless(players::is_turn_player(state, controller))
        }
        TriggerConstraint::OnlyDuringYourMainPhase => none_unless(
            players::is_turn_player(state, controller)
                && matches!(state.phase, Phase::PreCombatMain | Phase::PostCombatMain),
        ),
    }
}

/// CR 702.6a + CR 603.2: how many equips the targeting triggers in `watching`
/// pay off, each given as the hosts it watches, by position, and its
/// [`trigger_turn_cap`]: without end when one that watches a host isn't held
/// to a number. Else each equip names one host and sets off every trigger
/// watching it at once, so the equips that pay off are at most the most any
/// trigger watching a host gives, summed over the hosts, and at most the
/// most any trigger watching a set of hosts gives, summed over those sets.
fn targeting_payoffs(watching: &[(Vec<bool>, Option<u32>)]) -> u32 {
    let watching: Vec<&(Vec<bool>, Option<u32>)> = watching
        .iter()
        .filter(|(watched, _)| watched.contains(&true))
        .collect();
    let mut per_host: Vec<u32> = Vec::new();
    let mut per_set: Vec<(&[bool], u32)> = Vec::new();
    for (watched, cap) in watching {
        let Some(cap) = *cap else {
            return u32::MAX;
        };
        per_host.resize(per_host.len().max(watched.len()), 0);
        for (most, _) in per_host
            .iter_mut()
            .zip(watched)
            .filter(|(_, watches)| **watches)
        {
            *most = (*most).max(cap);
        }
        match per_set
            .iter_mut()
            .find(|(set, _)| *set == watched.as_slice())
        {
            Some((_, most)) => *most = (*most).max(cap),
            None => per_set.push((watched, cap)),
        }
    }
    let sum = |caps: &mut dyn Iterator<Item = u32>| caps.fold(0, u32::saturating_add);
    sum(&mut per_host.into_iter()).min(sum(&mut per_set.into_iter().map(|(_, most)| most)))
}

/// CR 115.1 + CR 602.1: whether a "becomes the target of" trigger's
/// `source` filter admits `ability`, an activated ability the trigger's
/// controller controls: not a spell, and not an ability an opponent
/// controls, of another kind, or with another tag. A filter it doesn't
/// read is taken to admit it, the stand-down direction.
fn admits_own_activation(source: &TargetFilter, ability: &AbilityDefinition) -> bool {
    match source {
        TargetFilter::StackAbility {
            controller,
            tag,
            kind,
        } => {
            controller
                .as_ref()
                .is_none_or(|controller| *controller == ControllerRef::You)
                && kind
                    .as_ref()
                    .is_none_or(|kind| *kind == StackAbilityKind::Activated)
                && tag
                    .as_ref()
                    .is_none_or(|tag| ability.ability_tag.as_ref() == Some(tag))
        }
        TargetFilter::StackSpell => false,
        TargetFilter::Typed(typed) => typed
            .controller
            .as_ref()
            .is_none_or(|controller| *controller == ControllerRef::You),
        TargetFilter::Or { filters } => filters
            .iter()
            .any(|filter| admits_own_activation(filter, ability)),
        TargetFilter::And { filters } => filters
            .iter()
            .all(|filter| admits_own_activation(filter, ability)),
        _ => true,
    }
}

/// CR 701.21a: whether every instruction of `trigger` sacrifices its own
/// source, a drawback rather than a payoff.
fn only_sacrifices_its_source(trigger: &TriggerDefinition) -> bool {
    trigger.execute.as_deref().is_some_and(|execute| {
        let effects = collect_chain_effects(execute);
        !effects.is_empty()
            && effects.iter().all(|effect| {
                matches!(
                    effect,
                    Effect::Sacrifice {
                        target: TargetFilter::SelfRef,
                        ..
                    }
                )
            })
    })
}

/// CR 701.3a + CR 603.2: `obj`'s triggers on its own becoming attached or
/// unattached, which every move sets off, but for those that only sacrifice
/// it, each with the key its turn limit is spent under.
fn own_move_triggers(
    obj: &GameObject,
) -> impl Iterator<Item = (&TriggerDefinition, TriggerDefinitionRef)> {
    obj.trigger_definitions
        .iter_unchecked()
        .filter(|entry| {
            let trigger = &entry.definition;
            matches!(trigger.mode, TriggerMode::Attached | TriggerMode::Unattach)
                && matches!(trigger.valid_card, None | Some(TargetFilter::SelfRef))
                && !only_sacrifices_its_source(trigger)
        })
        .map(|entry| {
            let ledger = obj
                .trigger_definition_ref(entry)
                .limit_ledger_ref(&entry.definition)
                .into_owned();
            (&entry.definition, ledger)
        })
}

/// Whether attaching `obj` to an object pays that object off, each object
/// once: a static of `obj`'s on what it is attached to that lowers its
/// toughness (CR 704.5f: one left at 0 or less dies) or grants it an
/// activated ability (CR 613.1f), or a trigger of `obj`'s on what it is
/// attached to leaving the battlefield.
fn attachment_pays_off(obj: &GameObject) -> bool {
    let names_its_host = |filter: &TargetFilter| match filter {
        TargetFilter::AttachedTo => true,
        TargetFilter::Typed(typed) => typed
            .properties
            .iter()
            .any(|property| matches!(property, FilterProp::EquippedBy | FilterProp::EnchantedBy)),
        _ => false,
    };
    let static_pays_off = obj.static_definitions.iter_all().any(|definition| {
        definition.affected.as_ref().is_some_and(names_its_host)
            && definition
                .modifications
                .iter()
                .any(|modification| match modification {
                    ContinuousModification::AddToughness { value } => *value < 0,
                    ContinuousModification::SetToughness { value } => *value <= 0,
                    ContinuousModification::GrantAbility { definition } => {
                        definition.kind == AbilityKind::Activated
                    }
                    _ => false,
                })
    });
    static_pays_off
        || obj
            .trigger_definitions
            .iter_unchecked()
            .map(|entry| &entry.definition)
            .any(|trigger| {
                matches!(
                    trigger.mode,
                    TriggerMode::ChangesZone | TriggerMode::LeavesBattlefield
                ) && trigger.origin == Some(Zone::Battlefield)
                    && trigger.valid_card.as_ref().is_some_and(names_its_host)
            })
}

/// CR 602.5b: whether `ability` may be activated only once each turn, or
/// only once.
fn activated_only_once(ability: &AbilityDefinition) -> bool {
    ability.activation_restrictions.iter().any(|restriction| {
        matches!(
            restriction,
            ActivationRestriction::OnlyOnceEachTurn | ActivationRestriction::OnlyOnce
        )
    })
}

/// Whether the activation's cost has an {X} (CR 107.3a) or a dynamic amount.
fn activation_has_x(ability: &AbilityDefinition) -> bool {
    cost_has_component(&ability.cost, |cost| match cost {
        AbilityCost::Mana { cost } => cost.has_x(),
        AbilityCost::ManaDynamic { .. } => true,
        _ => false,
    })
}

/// Whether more mana can buy more of this activation, card-locally: an {X}
/// in its cost (CR 107.3a), or an effect a second activation adds to
/// ([`repeat_adds_to`]) with no "activate only once" limit (CR 602.5b).
/// How often its non-mana costs can be paid is a question about the board
/// ([`repeat_limit`]).
fn activation_scales_with_mana(ability: &AbilityDefinition) -> bool {
    if activation_has_x(ability) {
        return true;
    }
    !activated_only_once(ability)
        && collect_chain_effects(ability)
            .into_iter()
            .any(repeat_adds_to)
}

/// How many times the AI could activate `obj`'s ability `index` now, mana
/// aside: what its turn limit leaves ([`activation_uses_left`]), and how
/// often [`cost_payments`] counts its non-mana costs paid once `ritual` is
/// cast.
fn repeat_limit(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
    ritual: ObjectId,
) -> u32 {
    let turn_limit = activation_uses_left(ctx, obj, index, ability);
    let payments = activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index)
        .map_or(1, |cost| {
            cost_payments(ctx, obj, Some(ability), &cost, ritual)
        });
    turn_limit.min(payments)
}

/// How many times the AI can pay the non-mana part of `cost` for `obj` now,
/// one payment after another, the `ritual` it is casting gone from its hand.
/// Mana is counted by the caller. A cost that spends the source itself
/// ([`cost_spends_source`]) is paid once. A cost paid from a resource is
/// paid as often as the resource covers it: life, energy, the library, the
/// source's counters, cards in hand, permanents to sacrifice, return or tap,
/// cards to exile. A resource the activation `ability` gets back is no limit
/// once paid ([`replenished_payments`]); a spell's additional cost, with no
/// `ability`, is not refilled. A cost of any other kind, or whose amount
/// is not a fixed number (any non-`Fixed` quantity, an X or other count
/// chosen on payment), is not counted against: it is taken as payable each
/// time, which can only keep the ritual.
fn cost_payments(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    ability: Option<&AbilityDefinition>,
    cost: &AbilityCost,
    ritual: ObjectId,
) -> u32 {
    if sacrifices_a_source_the_ai_does_not_control(ctx, obj, cost) {
        return 0;
    }
    if cost_spends_source(cost) {
        return 1;
    }
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return 1;
    };
    let per = |have: usize, each: u32| {
        u32::try_from(have)
            .unwrap_or(u32::MAX)
            .checked_div(each)
            .unwrap_or(u32::MAX)
    };
    let fixed = |amount: &QuantityExpr| match amount {
        QuantityExpr::Fixed { value } => u32::try_from(*value).ok(),
        _ => None,
    };
    // "You" in a cost is the player paying it (CR 109.5).
    let filter_context = FilterContext::from_source_with_controller(obj.id, ctx.ai_player);
    let matching = |id: ObjectId, filter: Option<&TargetFilter>| {
        filter.is_none_or(|filter| matches_target_filter(ctx.state, id, filter, &filter_context))
    };
    let in_hand = |filter: Option<&TargetFilter>| {
        player
            .hand
            .iter()
            .filter(|&&id| id != obj.id && id != ritual && matching(id, filter))
            .count()
    };
    let controlled = |filter: Option<&TargetFilter>| {
        ctx.state
            .battlefield
            .iter()
            .filter_map(|id| ctx.state.objects.get(id))
            .filter(|permanent| {
                permanent.controller == ctx.ai_player && matching(permanent.id, filter)
            })
            .count()
    };
    let refilled = |base: u32, resource: SpentResource<'_>| {
        ability.map_or(base, |ability| {
            replenished_payments(ctx, ability, resource, base)
        })
    };
    match cost {
        AbilityCost::Mana { .. } | AbilityCost::ManaDynamic { .. } => u32::MAX,
        AbilityCost::Composite { costs } => costs
            .iter()
            .map(|cost| cost_payments(ctx, obj, ability, cost, ritual))
            .min()
            .unwrap_or(u32::MAX),
        // CR 118.12a: each payment chooses one of the costs, so every one
        // the AI can pay adds its payments.
        AbilityCost::OneOf { costs } => costs
            .iter()
            .map(|cost| cost_payments(ctx, obj, ability, cost, ritual))
            .fold(0, u32::saturating_add),
        // CR 702.24a: the base cost is paid once per counter, so it can be
        // paid at most as often as the base.
        AbilityCost::PerCounter { base, .. } => cost_payments(ctx, obj, ability, base, ritual),
        // CR 119.4 + CR 704.5a: life may be paid while the total covers it,
        // but the AI keeps at least 1, so each payment comes out of `life - 1`.
        AbilityCost::PayLife { amount } => fixed(amount).map_or(u32::MAX, |each| {
            let life = usize::try_from(player.life.saturating_sub(1)).unwrap_or(0);
            refilled(per(life, each), SpentResource::Life)
        }),
        // CR 107.14: energy is paid from the player's energy counters.
        AbilityCost::PayEnergy { amount } => fixed(amount).map_or(u32::MAX, |each| {
            let energy = usize::try_from(player.energy).unwrap_or(usize::MAX);
            refilled(per(energy, each), SpentResource::Energy)
        }),
        // CR 701.17a: milling takes cards from the top of the library.
        AbilityCost::Mill { count } => per(player.library.len(), *count),
        // CR 122.1: counters removed from the source itself. An X, "all" or
        // "any number of" count is chosen on payment, so it is no limit.
        AbilityCost::RemoveCounter {
            count,
            counter_type,
            target: None,
            ..
        } => {
            if is_variable_remove_counter_cost_count(*count) {
                return u32::MAX;
            }
            let on_source: u32 = match counter_type {
                CounterMatch::Any => obj.counters.values().sum(),
                CounterMatch::OfType(kind) => obj.counters.get(kind).copied().unwrap_or(0),
            };
            let base = per(usize::try_from(on_source).unwrap_or(usize::MAX), *count);
            refilled(base, SpentResource::SourceCounters(counter_type))
        }
        // CR 701.9a: discarded from the AI's hand, which the ritual has left.
        AbilityCost::Discard { count, filter, .. } => fixed(count).map_or(u32::MAX, |each| {
            let held = in_hand(filter.as_ref());
            let payable_with_draws = per(held.saturating_add(player.library.len()), each);
            refilled(
                per(held, each),
                SpentResource::HandCards { payable_with_draws },
            )
        }),
        // CR 701.21a: sacrificed from the permanents the AI controls that the
        // engine lets it sacrifice for this cost.
        AbilityCost::Sacrifice(sacrifice) => match &sacrifice.requirement {
            SacrificeRequirement::ObjectCount { bounds } => {
                let eligible = find_eligible_sacrifice_targets(
                    ctx.state,
                    ctx.ai_player,
                    obj.id,
                    None,
                    &sacrifice.target,
                );
                let base = per(
                    eligible.len(),
                    u32::try_from(bounds.min_count()).unwrap_or(u32::MAX),
                );
                refilled(base, SpentResource::SacrificedPermanents)
            }
            SacrificeRequirement::All => 1,
            SacrificeRequirement::Variable | SacrificeRequirement::Aggregate { .. } => u32::MAX,
        },
        // CR 701.13a: exiled from the zone the cost names. With none named
        // the engine reads it as the AI's hand or its battlefield; both are
        // counted, an over-count that can only keep the ritual.
        AbilityCost::Exile {
            count,
            zone,
            filter,
        } => {
            if *count == EXILE_COST_X || *count == EXILE_COST_ANY_NUMBER {
                return u32::MAX;
            }
            let filter = filter.as_ref();
            let in_zone = match zone {
                Some(Zone::Hand) => in_hand(filter),
                Some(Zone::Graveyard) => {
                    let held = ctx
                        .state
                        .graveyard_of(ctx.ai_player)
                        .iter()
                        .filter(|&&id| id != obj.id && matching(id, filter))
                        .count();
                    return refilled(per(held, *count), SpentResource::GraveyardCards);
                }
                Some(Zone::Library) => player.library.len(),
                // The filter names whose permanents may be exiled.
                Some(Zone::Battlefield) => ctx
                    .state
                    .battlefield
                    .iter()
                    .filter(|&&id| id != obj.id && matching(id, filter))
                    .count(),
                Some(other) => ctx
                    .state
                    .objects
                    .values()
                    .filter(|object| {
                        object.zone == *other && object.id != obj.id && matching(object.id, filter)
                    })
                    .count(),
                None => in_hand(filter).saturating_add(controlled(filter)),
            };
            per(in_zone, *count)
        }
        // Returned to hand from the permanents the AI controls.
        AbilityCost::ReturnToHand { count, filter, .. } => refilled(
            per(controlled(filter.as_ref()), *count),
            SpentResource::ReturnedPermanents,
        ),
        // CR 701.26a: only untapped creatures can be tapped.
        AbilityCost::TapCreatures {
            requirement: TapCreaturesRequirement::Count { count },
            filter,
        } => {
            let untapped = ctx
                .state
                .battlefield
                .iter()
                .filter_map(|id| ctx.state.objects.get(id))
                .filter(|permanent| {
                    permanent.controller == ctx.ai_player
                        && !permanent.tapped
                        && permanent
                            .card_types
                            .core_types
                            .contains(&CoreType::Creature)
                        && matching(permanent.id, Some(filter))
                })
                .count();
            per(untapped, *count)
        }
        // CR 606.3: a loyalty ability is activated once each turn.
        AbilityCost::Loyalty { .. } => 1,
        AbilityCost::TapCreatures { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => u32::MAX,
        AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Unattach
        | AbilityCost::NinjutsuFamily { .. } => 1,
    }
}

/// CR 701.21a: a player can't sacrifice a permanent they don't control, so
/// the AI can't pay a `cost` that sacrifices `obj`, another player's
/// permanent, which it may otherwise activate.
pub(super) fn sacrifices_a_source_the_ai_does_not_control(
    ctx: &PolicyContext<'_>,
    obj: &GameObject,
    cost: &AbilityCost,
) -> bool {
    obj.zone == Zone::Battlefield && obj.controller != ctx.ai_player && cost_sacrifices_source(cost)
}

/// Whether every way of paying `cost` sacrifices its source (CR 701.21a).
fn cost_sacrifices_source(cost: &AbilityCost) -> bool {
    match cost {
        AbilityCost::Sacrifice(sacrifice) => matches!(sacrifice.target, TargetFilter::SelfRef),
        AbilityCost::Composite { costs } => costs.iter().any(cost_sacrifices_source),
        AbilityCost::OneOf { costs } => {
            !costs.is_empty() && costs.iter().all(cost_sacrifices_source)
        }
        AbilityCost::PerCounter { base, .. } => cost_sacrifices_source(base),
        AbilityCost::Mana { .. }
        | AbilityCost::ManaDynamic { .. }
        | AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::Discard { .. }
        | AbilityCost::Exile { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::ReturnToHand { .. }
        | AbilityCost::Unattach
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::NinjutsuFamily { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => false,
    }
}

/// What paying a non-mana cost spends that the activation could get back.
#[derive(Clone, Copy)]
enum SpentResource<'a> {
    /// CR 701.9a: cards discarded from hand. Drawing a card for each one
    /// lets the cost be paid as often as `payable_with_draws`, the cards in
    /// hand and library together cover it (CR 121.1).
    HandCards { payable_with_draws: u32 },
    /// CR 701.21a: permanents sacrificed.
    SacrificedPermanents,
    /// Permanents returned to hand.
    ReturnedPermanents,
    /// CR 119.4: life paid.
    Life,
    /// CR 107.14: energy paid.
    Energy,
    /// CR 122.1: counters of this kind removed from the source.
    SourceCounters(&'a CounterMatch),
    /// CR 701.13a: cards exiled from the graveyard.
    GraveyardCards,
}

/// How often a cost the AI can pay `base` times from `resource` can be paid
/// when the activation gives the resource back: without limit when the
/// ability's effects, or the effects of a trigger of a permanent the AI
/// controls that answers the payment ([`trigger_answers_payment`]), put more
/// of it back ([`effect_refills`]); as often as the hand and library allow
/// when either draws cards for discarded ones; else `base`. A cost not
/// payable once stays unpayable. A trigger's `valid_card` is not read, so a
/// trigger for some other object's discard, sacrifice or life loss counts
/// too: an over-count that can only keep the ritual.
fn replenished_payments(
    ctx: &PolicyContext<'_>,
    ability: &AbilityDefinition,
    resource: SpentResource<'_>,
    base: u32,
) -> u32 {
    if base == 0 {
        return 0;
    }
    let mut effects = collect_scoped_effects(ability, AbilityScope::Potential);
    effects.extend(
        ctx.state
            .battlefield
            .iter()
            .filter_map(|id| ctx.state.objects.get(id))
            .filter(|permanent| permanent.controller == ctx.ai_player)
            .flat_map(|permanent| permanent.trigger_definitions.iter_unchecked())
            .map(|entry| &entry.definition)
            .filter(|trigger| trigger_answers_payment(trigger, resource))
            .filter_map(|trigger| trigger.execute.as_deref())
            .flat_map(|execute| collect_scoped_effects(execute, AbilityScope::Potential)),
    );
    if effects
        .iter()
        .any(|effect| effect_refills(effect, resource))
    {
        return u32::MAX;
    }
    match resource {
        SpentResource::HandCards { payable_with_draws }
            if effects
                .iter()
                .any(|effect| matches!(effect, Effect::Draw { .. })) =>
        {
            payable_with_draws.max(base)
        }
        _ => base,
    }
}

/// Whether `effect` puts back what paying the cost spent, without the bound
/// a draw has: a card to hand from elsewhere, a permanent onto the
/// battlefield (CR 111.1 for tokens), life (CR 119.4), energy (CR 107.14),
/// a counter of the spent kind on the source (CR 701.34a for proliferate),
/// or a card into the graveyard (CR 701.17a / CR 701.9a). Only the effect's
/// presence is read, not its amount or who it is for: an over-count that can
/// only keep the ritual.
fn effect_refills(effect: &Effect, resource: SpentResource<'_>) -> bool {
    match resource {
        SpentResource::HandCards { .. } => matches!(
            effect,
            Effect::Dig {
                destination: None | Some(Zone::Hand),
                ..
            } | Effect::ChangeZone {
                destination: Zone::Hand,
                ..
            } | Effect::ChangeZoneAll {
                destination: Zone::Hand,
                ..
            }
        ),
        SpentResource::SacrificedPermanents | SpentResource::ReturnedPermanents => matches!(
            effect,
            Effect::Token { .. }
                | Effect::CopyTokenOf { .. }
                | Effect::CreateTokenCopyFromPool { .. }
                | Effect::Investigate
                | Effect::Populate
                | Effect::Amass { .. }
                | Effect::Incubate { .. }
                | Effect::ChangeZone {
                    destination: Zone::Battlefield,
                    ..
                }
                | Effect::ChangeZoneAll {
                    destination: Zone::Battlefield,
                    ..
                }
        ),
        SpentResource::Life => matches!(effect, Effect::GainLife { .. }),
        SpentResource::Energy => matches!(effect, Effect::GainEnergy { .. }),
        SpentResource::SourceCounters(spent) => match effect {
            Effect::PutCounter {
                counter_type,
                target: TargetFilter::SelfRef,
                ..
            } => match spent {
                CounterMatch::Any => true,
                CounterMatch::OfType(kind) => kind == counter_type,
            },
            Effect::Proliferate => true,
            _ => false,
        },
        SpentResource::GraveyardCards => matches!(
            effect,
            Effect::Mill {
                destination: Zone::Graveyard,
                ..
            } | Effect::Discard { .. }
                | Effect::DiscardCard { .. }
        ),
    }
}

/// Whether `trigger` triggers on paying the cost (CR 603.2): a discard, a
/// sacrifice or other death, or a loss of life (paying life is losing it,
/// CR 119.4). Whether it puts the resource back is its effects' question.
fn trigger_answers_payment(trigger: &TriggerDefinition, resource: SpentResource<'_>) -> bool {
    match resource {
        SpentResource::HandCards { .. } => {
            matches!(
                trigger.mode,
                TriggerMode::Discarded | TriggerMode::DiscardedAll
            )
        }
        SpentResource::SacrificedPermanents => match trigger.mode {
            TriggerMode::Sacrificed
            | TriggerMode::SacrificedOnce
            | TriggerMode::LeavesBattlefield => true,
            TriggerMode::ChangesZone | TriggerMode::ChangesZoneAll => {
                trigger.origin == Some(Zone::Battlefield)
                    || trigger.origin_zones.contains(&Zone::Battlefield)
            }
            _ => false,
        },
        SpentResource::Life => matches!(
            trigger.mode,
            TriggerMode::PayLife
                | TriggerMode::LifeLost
                | TriggerMode::LifeLostAll
                | TriggerMode::LifeChanged
        ),
        SpentResource::ReturnedPermanents
        | SpentResource::Energy
        | SpentResource::SourceCounters(_)
        | SpentResource::GraveyardCards => false,
    }
}

/// Whether paying `cost` spends the source itself, so it is paid once:
/// tapping it (CR 701.26a) or untapping it (CR 701.26b), unattaching it (CR 701.3d), or
/// moving it — discarding it (cycling, CR 702.29a), sacrificing it (CR
/// 701.21a), exiling it, returning it to its owner's hand, or putting it onto
/// the battlefield (ninjutsu, CR 702.49a).
fn cost_spends_source(cost: &AbilityCost) -> bool {
    match cost {
        AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Unattach
        | AbilityCost::NinjutsuFamily { .. } => true,
        AbilityCost::Discard { self_scope, .. } => self_scope.is_source_card(),
        AbilityCost::Sacrifice(sacrifice) => matches!(sacrifice.target, TargetFilter::SelfRef),
        AbilityCost::Exile { filter, .. } | AbilityCost::ReturnToHand { filter, .. } => {
            matches!(filter, Some(TargetFilter::SelfRef))
        }
        AbilityCost::Composite { costs } => costs.iter().any(cost_spends_source),
        AbilityCost::OneOf { costs } => costs.iter().all(cost_spends_source),
        AbilityCost::PerCounter { base, .. } => cost_spends_source(base),
        AbilityCost::Mana { .. }
        | AbilityCost::ManaDynamic { .. }
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::ExileMaterials { .. }
        | AbilityCost::CollectEvidence { .. }
        | AbilityCost::ExileWithAggregate { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => false,
    }
}

/// Whether paying `cost` exiles cards from a graveyard other than its source:
/// a number of cards there, collected evidence (CR 701.59a), or craft
/// materials, which may come from there (CR 702.167a).
fn cost_exiles_from_graveyard(cost: &AbilityCost) -> bool {
    match cost {
        AbilityCost::Exile { zone, filter, .. } => {
            *zone == Some(Zone::Graveyard) && !matches!(filter, Some(TargetFilter::SelfRef))
        }
        AbilityCost::ExileWithAggregate { zone, .. } => *zone == Zone::Graveyard,
        AbilityCost::ExileMaterials { .. } | AbilityCost::CollectEvidence { .. } => true,
        AbilityCost::Composite { costs } | AbilityCost::OneOf { costs } => {
            costs.iter().any(cost_exiles_from_graveyard)
        }
        AbilityCost::PerCounter { base, .. } => cost_exiles_from_graveyard(base),
        AbilityCost::Mana { .. }
        | AbilityCost::ManaDynamic { .. }
        | AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::Loyalty { .. }
        | AbilityCost::SayPhrase { .. }
        | AbilityCost::Sacrifice(_)
        | AbilityCost::PayLife { .. }
        | AbilityCost::Discard { .. }
        | AbilityCost::ReturnToHand { .. }
        | AbilityCost::Unattach
        | AbilityCost::NinjutsuFamily { .. }
        | AbilityCost::TapCreatures { .. }
        | AbilityCost::RemoveCounter { .. }
        | AbilityCost::PayEnergy { .. }
        | AbilityCost::PaySpeed { .. }
        | AbilityCost::UnattachFrom { .. }
        | AbilityCost::Mill { .. }
        | AbilityCost::Exert
        | AbilityCost::Blight { .. }
        | AbilityCost::Reveal { .. }
        | AbilityCost::Behold { .. }
        | AbilityCost::Waterbend { .. }
        | AbilityCost::EffectCost { .. }
        | AbilityCost::KeywordCostOfCastSpell { .. }
        | AbilityCost::GetPlayerCounters { .. }
        | AbilityCost::Unimplemented { .. } => false,
    }
}

/// Whether resolving `effect` a second time adds to the first.
///
/// An effect with a target (CR 115.1c) may name another object or player
/// each time — tap another creature, grant another creature a keyword,
/// destroy, bounce or animate another permanent — so a second activation
/// buys one more. An effect on its own source, its controller or another
/// context reference names the same thing again.
///
/// Some effects add up whatever they name: power and toughness changes
/// (CR 613.4c), counters, damage, life, cards drawn, milled, scried,
/// searched for or discarded, tokens and regeneration shields (CR 701.19a:
/// each is used up by the next destruction); cards exiled from the top of a
/// library or revealed until one is found, and cards cast or played from a
/// zone (CR 601.3), discovered (CR 701.57a) or cascaded into (CR 702.85a);
/// conniving, exploring, manifesting and cloaking, seeking or conjuring a
/// card; fights, edicts and copies of a spell; doubling a life total,
/// counters or mana (CR 701.10d / CR 701.10e / CR 701.10f), adding a chosen
/// kind of counter with no condition on how many are already there
/// (CR 608.2c), and time travel (CR 701.56a); player counters, speed, dungeon
/// and ring progress, the initiative, and "prevent the next N damage"
/// shields (CR 615.7); extra turns, phases, skipped turns and steps,
/// delayed triggers, emblems, replacements and pending cost, ability or
/// counter grants for the next spell or permanent; votes, clashes, coin
/// flips, die rolls, learning, foraging, drafting, heists, wishes,
/// stickers, attractions and contraptions, piles, and choices.
///
/// Others are had once whatever they name: an equip or other attach
/// (CR 301.5c: an Equipment equips one creature), whose moves may still pay
/// off ([`attach_repeats`]), mana, shuffles and reveals,
/// the monarchy, the day or night, winning or losing the game, ending the
/// turn or combat, solving a case, a class level, and monstrosity, adapt,
/// renown, harness and specialize on the permanent itself.
///
/// The arms that read what an effect names ([`names_a_target`]), where a
/// context reference is the source, its controller or the like:
///
/// | effect | adds up when it names |
/// |---|---|
/// | anything, on cards exiled with the source (CR 607.2a) | always |
/// | `RemoveCounter` | other than a context reference |
/// | `MoveCounters` (CR 122.5) | another source, or a target from any |
/// | `ExchangeControl` | other than a context reference on either side |
/// | `TurnFaceUp` | other than a context reference |
/// | `PreventDamage` | a target, or it prevents the next N or X (CR 615.7) |
/// | `Pump`, `GenericEffect` | a target, or it changes power or toughness |
/// | any other effect not listed above | a target |
fn repeat_adds_to(effect: &Effect) -> bool {
    match effect {
        Effect::Attach { .. }
        | Effect::Mana { .. }
        | Effect::NoOp
        | Effect::Cleanup { .. }
        | Effect::Shuffle { .. }
        | Effect::RevealHand { .. }
        | Effect::RevealFromHand { .. }
        | Effect::Reveal { .. }
        | Effect::RevealTop { .. }
        | Effect::RevealChosenNumbers { .. }
        | Effect::BecomeMonarch { .. }
        | Effect::LoseTheGame { .. }
        | Effect::WinTheGame { .. }
        | Effect::SetDayNight { .. }
        | Effect::EndTheTurn
        | Effect::EndCombatPhase
        | Effect::SolveCase
        | Effect::SetClassLevel { .. }
        | Effect::Monstrosity { .. }
        | Effect::Adapt { .. }
        | Effect::Renown { .. }
        | Effect::Harness
        | Effect::Specialize => false,
        Effect::Pump {
            power, toughness, ..
        } => {
            !matches!((power, toughness), (PtValue::Fixed(0), PtValue::Fixed(0)))
                || names_a_target(effect)
        }
        Effect::GenericEffect {
            static_abilities, ..
        } => {
            static_abilities
                .iter()
                .flat_map(|definition| &definition.modifications)
                .any(|modification| {
                    matches!(
                        modification,
                        ContinuousModification::AddPower { .. }
                            | ContinuousModification::AddToughness { .. }
                            | ContinuousModification::AddDynamicPower { .. }
                            | ContinuousModification::AddDynamicToughness { .. }
                    )
                })
                || names_a_target(effect)
        }
        Effect::PumpAll { .. }
        | Effect::DoublePT { .. }
        | Effect::PutCounter { .. }
        | Effect::PutCounterAll { .. }
        | Effect::Proliferate
        | Effect::Bolster { .. }
        | Effect::Amass { .. }
        | Effect::DealDamage { .. }
        | Effect::DamageAll { .. }
        | Effect::DamageEachPlayer { .. }
        | Effect::GainLife { .. }
        | Effect::LoseLife { .. }
        | Effect::Draw { .. }
        | Effect::Dig { .. }
        | Effect::Mill { .. }
        | Effect::Scry { .. }
        | Effect::Surveil { .. }
        | Effect::SearchLibrary { .. }
        | Effect::Token { .. }
        | Effect::CopyTokenOf { .. }
        | Effect::Investigate
        | Effect::Populate
        | Effect::GainEnergy { .. }
        | Effect::Regenerate { .. }
        | Effect::Discard { .. }
        | Effect::DiscardCard { .. }
        | Effect::ExileTop { .. }
        | Effect::ExileFromTopUntil { .. }
        | Effect::RevealUntil { .. }
        | Effect::Discover { .. }
        | Effect::Cascade
        | Effect::FreeCastFromZones { .. }
        | Effect::Connive { .. }
        | Effect::Explore
        | Effect::ExploreAll { .. }
        | Effect::Incubate { .. }
        | Effect::CreateTokenCopyFromPool { .. }
        | Effect::ProliferateTarget { .. }
        | Effect::Manifest { .. }
        | Effect::ManifestDread
        | Effect::Cloak { .. }
        | Effect::Endure { .. }
        | Effect::Seek { .. }
        | Effect::Conjure { .. }
        | Effect::CreateCardCopyByName { .. }
        | Effect::MultiplyCounter { .. }
        | Effect::DoublePTAll { .. }
        | Effect::EachDealsDamageEqualToPower { .. }
        | Effect::EachSourceDealsDamage { .. }
        | Effect::Fight { .. }
        | Effect::CopySpell { .. }
        | Effect::GivePlayerCounter { .. }
        | Effect::VentureIntoDungeon
        | Effect::VentureInto { .. }
        | Effect::RingTemptsYou
        | Effect::Intensify { .. }
        | Effect::Double { .. }
        | Effect::PutChosenCounter {
            target_condition: None,
            ..
        }
        | Effect::TimeTravel
        | Effect::ReduceNextSpellCost { .. }
        | Effect::GrantNextSpellAbility { .. }
        | Effect::AddPendingETBCounters { .. }
        | Effect::AddPendingEntersModifications { .. }
        | Effect::CreateDelayedTrigger { .. }
        | Effect::CreateEmblem { .. }
        | Effect::CreateBoon { .. }
        | Effect::ExtraTurn { .. }
        | Effect::AdditionalPhase { .. }
        | Effect::GrantExtraLoyaltyActivations { .. }
        | Effect::SkipNextTurn { .. }
        | Effect::SkipNextStep { .. }
        | Effect::TakeTheInitiative
        | Effect::Planeswalk
        | Effect::ChaosEnsues
        | Effect::Vote { .. }
        | Effect::Clash
        | Effect::FlipCoins { .. }
        | Effect::RollDie { .. }
        | Effect::Learn
        | Effect::Forage
        | Effect::DraftFromSpellbook { .. }
        | Effect::Heist { .. }
        | Effect::HeistExile
        | Effect::SearchOutsideGame { .. }
        | Effect::CastCopyOfCard { .. }
        | Effect::BlightEffect { .. }
        | Effect::ProcessRadCounters
        | Effect::ChangeSpeed { .. }
        | Effect::Tribute { .. }
        | Effect::OpenAttractions { .. }
        | Effect::RollToVisitAttractions
        | Effect::AssembleContraptions { .. }
        | Effect::CrankContraptions { .. }
        | Effect::SeparateIntoPiles { .. }
        | Effect::PutSticker { .. }
        | Effect::ApplySticker { .. }
        | Effect::ReproduceEventCounters { .. }
        | Effect::AddTargetReplacement { .. }
        | Effect::CreateDamageReplacement { .. }
        | Effect::CreateDrawReplacement { .. }
        | Effect::ChooseCard { .. }
        | Effect::ChooseFromZone { .. }
        | Effect::ChoosePermanent { .. }
        | Effect::ChooseOneOf { .. }
        | Effect::ChooseCounterAdjustment { .. } => true,
        // CR 615.7: "prevent the next N damage" shields add up; "prevent all"
        // is had once for what it names.
        Effect::PreventDamage {
            amount,
            amount_dynamic,
            ..
        } => {
            amount_dynamic.is_some()
                || matches!(amount, PreventionAmount::Next(_))
                || names_a_target(effect)
        }
        Effect::RemoveCounter { target, .. } => names_another(target),
        Effect::MoveCounters { source, .. } => names_another(source) || names_a_target(effect),
        Effect::ExchangeControl { target_a, target_b } => {
            names_another(target_a) || names_another(target_b)
        }
        Effect::TurnFaceUp { target } => names_another(target),
        _ => names_a_target(effect),
    }
}

/// CR 115.1c: whether the filter `effect` acts on ([`Effect::target_filter`])
/// names another object or player each time ([`names_another`]).
fn names_a_target(effect: &Effect) -> bool {
    effect.target_filter().is_some_and(names_another)
}

/// CR 115.1c + CR 607.2a: whether `filter` names an object or player chosen
/// for it, or a card exiled with its source, which is another card each time,
/// rather than its source, its controller or another context reference.
fn names_another(filter: &TargetFilter) -> bool {
    !filter.is_context_ref() || filter.references_exiled_by_source()
}

/// The mana part of an activation cost as one cost, coloured pips kept, or
/// `None` when it has none: a `Composite` cost's mana parts are summed (CR
/// 601.2h: the total cost is paid as one), a `OneOf` cost takes its cheapest
/// mana arm, legacy quantity-only mana is one generic. The single fold behind
/// [`activation_mana_value`].
pub(super) fn activation_mana_cost(cost: &AbilityCost) -> Option<ManaCost> {
    match cost {
        AbilityCost::Mana { cost } => Some(cost.clone()),
        AbilityCost::ManaDynamic { printed: None, .. } => Some(ManaCost::Cost {
            shards: Vec::new(),
            generic: 1,
        }),
        AbilityCost::Composite { costs } => {
            let parts: Vec<ManaCost> = costs.iter().filter_map(activation_mana_cost).collect();
            (!parts.is_empty()).then(|| sum_mana_costs(&parts))
        }
        AbilityCost::OneOf { costs } => costs
            .iter()
            .filter_map(activation_mana_cost)
            .min_by_key(ManaCost::mana_value),
        _ => None,
    }
}

/// Mana value of the mana component of an activation cost, or `None` when the
/// cost has no mana component. A `Composite` cost sums its components (CR
/// 601.2h: the total cost is paid as one), a `OneOf` cost takes its cheapest
/// mana arm. Legacy quantity-only mana uses the policy's one-mana estimate.
/// The engine has already priced a text-defined X before this fold. Every other cost shape (tap, sacrifice,
/// life, discard, …) spends no mana and is not what a ritual buys.
pub(super) fn activation_mana_value(cost: &AbilityCost) -> Option<u32> {
    activation_mana_cost(cost).map(|mana| mana.mana_value())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::zones::create_object;
    use engine::types::ability::{ManaContribution, QuantityExpr, TargetFilter};
    use engine::types::counter::CounterType;
    use engine::types::game_state::{
        CastPaymentMode, DelayedTrigger, PendingSpellCostReduction, WaitingFor,
    };
    use engine::types::identifiers::CardId;
    use engine::types::keywords::Keyword;
    use engine::types::mana::{ManaColor, ManaCost};
    use engine::types::triggers::TriggerMode;
    use engine::types::zones::Zone;
    use engine::types::TriggerDefinition;
    use std::sync::Arc;

    use crate::config::AiConfig;
    use crate::context::AiContext;
    use crate::policies::registry::PolicyRegistry;

    const AI: PlayerId = PlayerId(0);
    const OPPONENT: PlayerId = PlayerId(1);

    /// `Add {B}{B}{B}` as a spell chain — Dark Ritual's whole text.
    fn fixed_mana_spell(colors: Vec<ManaColor>) -> AbilityDefinition {
        AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::Mana {
                produced: ManaProduction::Fixed {
                    colors,
                    contribution: ManaContribution::Base,
                },
                restrictions: Vec::new(),
                grants: Vec::new(),
                expiry: None,
                target: None,
            },
        )
    }

    fn generic_cost(generic: u32) -> ManaCost {
        ManaCost::Cost {
            shards: Vec::new(),
            generic,
        }
    }

    /// Dark Ritual in the AI's hand: a `{B}`-costed instant adding {B}{B}{B}.
    fn dark_ritual(state: &mut GameState) -> ObjectId {
        let id = create_object(state, CardId(1), AI, "Dark Ritual".to_string(), Zone::Hand);
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(CoreType::Instant);
        obj.mana_cost = generic_cost(1);
        Arc::make_mut(&mut obj.abilities).push(fixed_mana_spell(vec![
            ManaColor::Black,
            ManaColor::Black,
            ManaColor::Black,
        ]));
        id
    }

    /// A vanilla nonland card in the AI's hand at `mana_value`, of `core_type`.
    fn hand_card(
        state: &mut GameState,
        card_id: CardId,
        core_type: CoreType,
        mana_value: u32,
    ) -> ObjectId {
        let id = create_object(state, card_id, AI, "Follow Up".to_string(), Zone::Hand);
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(core_type);
        obj.mana_cost = generic_cost(mana_value);
        id
    }

    /// An untapped Swamp under the AI's control — one point of `available_mana`.
    fn untapped_land(state: &mut GameState, card_id: CardId) -> ObjectId {
        let id = create_object(state, card_id, AI, "Swamp".to_string(), Zone::Battlefield);
        state
            .objects
            .get_mut(&id)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Land);
        id
    }

    /// The reported window: the opponent's end step, so no sorcery is castable.
    fn opponent_end_step(state: &mut GameState) {
        state.turn_number = 6;
        state.active_player = OPPONENT;
        state.phase = Phase::End;
    }

    /// The AI's own precombat main phase.
    fn own_main_phase(state: &mut GameState) {
        state.turn_number = 5;
        state.active_player = AI;
        state.phase = Phase::PreCombatMain;
    }

    /// No `evaluate_layers` pass: every read this policy makes is a direct field
    /// read (`card_types`, `abilities`, `keywords`, `trigger_definitions`,
    /// `tapped`), never a derived index, and the layer pass would clobber the
    /// post-creation edits these fixtures make on hand objects.
    fn verdict(state: &GameState, object_id: ObjectId, card_id: CardId) -> PolicyVerdict {
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id,
                card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority { player: AI },
            candidates: Vec::new(),
        };
        let config = AiConfig::default();
        let context = AiContext::empty(&config.weights);
        let ctx = PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };
        RitualSinkPolicy.verdict(&ctx)
    }

    fn assert_neutral(verdict: PolicyVerdict, kind: &str) {
        match verdict {
            PolicyVerdict::Score { delta, reason } => {
                assert_eq!(reason.kind, kind, "reason kind");
                assert_eq!(delta, 0.0, "delta");
            }
            PolicyVerdict::Reject { reason } => panic!("unexpected reject: {}", reason.kind),
        }
    }

    fn assert_rejected(verdict: PolicyVerdict, kind: &str) {
        match verdict {
            PolicyVerdict::Reject { reason } => assert_eq!(reason.kind, kind, "reason kind"),
            PolicyVerdict::Score { reason, .. } => panic!("expected reject, got {}", reason.kind),
        }
    }

    /// [`assert_rejected`], at the reach the verdict reports.
    fn assert_rejected_at(verdict: PolicyVerdict, kind: &str, reach: i64) {
        match verdict {
            PolicyVerdict::Reject { reason } => {
                assert_eq!(reason.kind, kind, "reason kind");
                assert_eq!(reason.facts, vec![("reach", reach)], "reach");
            }
            PolicyVerdict::Score { reason, .. } => panic!("expected reject, got {}", reason.kind),
        }
    }

    /// [`payable_with_the_bursts`] for the ritual alone.
    fn payable_with_the_ritual(
        ctx: &PolicyContext<'_>,
        cast: &RitualCast,
        source: ObjectId,
        cost: &ManaCost,
    ) -> bool {
        let alone = SinkPass {
            available: 0,
            reach: 0,
            colors: None,
            cost: &cast.cost,
            output: &cast.output,
            excluded: &[],
        };
        payable_with_the_bursts(ctx, cast, &alone, source, cost)
    }

    /// The reported bug: Dark Ritual at the opponent's end step with an empty
    /// hand behind it. CR 106.4 — the {B}{B}{B} empties for nothing.
    #[test]
    fn ritual_with_no_castable_follow_up_is_rejected() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// A 4-drop that one untapped land alone cannot reach, but the ritual can:
    /// 1 source − {B} + 3 produced = 3 … so a 3-drop is the sink.
    #[test]
    fn ritual_enabling_a_hand_card_is_not_rejected() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        hand_card(&mut state, CardId(2), CoreType::Creature, 3);
        assert_neutral(verdict(&state, ritual, CardId(1)), "ritual_sink_present");
    }

    /// Same reachable sorcery-speed card, but cast at the opponent's end step:
    /// CR 307.1 makes it uncastable in this window, so the mana is still wasted.
    #[test]
    fn ritual_at_instant_speed_with_only_sorceries_is_rejected() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        hand_card(&mut state, CardId(2), CoreType::Creature, 3);
        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// An instant in reach is castable on the opponent's turn (CR 304.1).
    #[test]
    fn ritual_with_instant_in_reach_on_opponents_turn_is_not_rejected() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        hand_card(&mut state, CardId(2), CoreType::Instant, 3);
        assert_neutral(verdict(&state, ritual, CardId(1)), "ritual_sink_present");
    }

    /// A flash creature is castable in the same window (CR 702.8a).
    #[test]
    fn ritual_with_flash_creature_in_reach_is_not_rejected() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        let follow_up = hand_card(&mut state, CardId(2), CoreType::Creature, 3);
        state
            .objects
            .get_mut(&follow_up)
            .unwrap()
            .keywords
            .push(Keyword::Flash);
        assert_neutral(verdict(&state, ritual, CardId(1)), "ritual_sink_present");
    }

    /// A second ritual is not a sink — chaining defers the same question.
    #[test]
    fn second_ritual_in_hand_is_not_a_sink() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        let other = create_object(
            &mut state,
            CardId(3),
            AI,
            "Cabal Ritual".to_string(),
            Zone::Hand,
        );
        {
            let obj = state.objects.get_mut(&other).unwrap();
            obj.card_types.core_types.push(CoreType::Instant);
            obj.mana_cost = generic_cost(2);
            Arc::make_mut(&mut obj.abilities)
                .push(fixed_mana_spell(vec![ManaColor::Black, ManaColor::Black]));
        }
        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// Guttersnipe shape: a caster-scoped spell-cast trigger on our own board
    /// makes the cast itself the payoff, so the veto stands down.
    #[test]
    fn ritual_with_cast_payoff_on_battlefield_is_not_rejected() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        let payoff = create_object(
            &mut state,
            CardId(4),
            AI,
            "Guttersnipe".to_string(),
            Zone::Battlefield,
        );
        {
            let obj = state.objects.get_mut(&payoff).unwrap();
            obj.card_types.core_types.push(CoreType::Creature);
            obj.trigger_definitions.push(
                TriggerDefinition::new(TriggerMode::SpellCast)
                    .valid_target(TargetFilter::Controller)
                    .execute(AbilityDefinition::new(
                        AbilityKind::Spell,
                        Effect::Proliferate,
                    )),
            );
        }
        assert_neutral(
            verdict(&state, ritual, CardId(1)),
            "ritual_sink_cast_payoff",
        );
    }

    /// An opponent's cast payoff is not ours — the stand-down must not fire.
    #[test]
    fn opponent_cast_payoff_does_not_stand_down() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        let payoff = create_object(
            &mut state,
            CardId(4),
            OPPONENT,
            "Guttersnipe".to_string(),
            Zone::Battlefield,
        );
        {
            let obj = state.objects.get_mut(&payoff).unwrap();
            obj.card_types.core_types.push(CoreType::Creature);
            obj.trigger_definitions.push(
                TriggerDefinition::new(TriggerMode::SpellCast)
                    .valid_target(TargetFilter::Controller)
                    .execute(AbilityDefinition::new(
                        AbilityKind::Spell,
                        Effect::Proliferate,
                    )),
            );
        }
        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// A ritual whose output is a quantity expression rather than a fixed colour
    /// list (Rite of Flame's graveyard-scaled half) is never vetoed.
    #[test]
    fn dynamic_output_ritual_is_not_vetoed() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(90));
        let ritual = dark_ritual(&mut state);
        Arc::make_mut(&mut state.objects.get_mut(&ritual).unwrap().abilities).push(
            AbilityDefinition::new(
                AbilityKind::Spell,
                Effect::Mana {
                    produced: ManaProduction::Colorless {
                        count: QuantityExpr::Fixed { value: 1 },
                    },
                    restrictions: Vec::new(),
                    grants: Vec::new(),
                    expiry: None,
                    target: None,
                },
            ),
        );
        assert_neutral(
            verdict(&state, ritual, CardId(1)),
            "ritual_sink_output_unknown",
        );
    }

    /// A non-ritual cast is out of class before any board read.
    /// An activated ability on the AI's own board at `generic` mana, optionally
    /// sorcery-speed. `Effect::Proliferate` is a stand-in body: the policy reads
    /// only the ability's kind, cost, and restrictions.
    fn board_activation(
        state: &mut GameState,
        card_id: CardId,
        generic: u32,
        sorcery_speed: bool,
    ) -> ObjectId {
        let id = create_object(state, card_id, AI, "Outlet".to_string(), Zone::Battlefield);
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(CoreType::Artifact);
        let mut ability = AbilityDefinition::new(AbilityKind::Activated, Effect::Proliferate);
        ability.cost = Some(AbilityCost::Mana {
            cost: generic_cost(generic),
        });
        if sorcery_speed {
            ability
                .activation_restrictions
                .push(ActivationRestriction::AsSorcery);
        }
        Arc::make_mut(&mut obj.abilities).push(ability);
        id
    }

    /// The AI's commander in the command zone at `mana_value`, a creature.
    fn commander_in_command_zone(state: &mut GameState, mana_value: u32) -> ObjectId {
        let id = create_object(
            state,
            CardId(90),
            AI,
            "Commander".to_string(),
            Zone::Command,
        );
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(CoreType::Creature);
        obj.mana_cost = generic_cost(mana_value);
        obj.is_commander = true;
        id
    }

    #[test]
    fn ritual_buys_only_a_positive_reachable_linked_activation() {
        use engine::game::scenario::{GameRunner, GameScenario};
        use engine::types::mana::{ManaType, ManaUnit};

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_mana_pool(
            AI,
            (0..4)
                .map(|_| ManaUnit::new(ManaType::Black, ObjectId(0), false, vec![]))
                .collect(),
        );
        let portal = scenario.add_artifact_to_hand_from_oracle(AI, "Prototype Portal",
            "Imprint — When this artifact enters, you may exile an artifact card from your hand.\n{X}, {T}: Create a token that's a copy of the exiled card. X is the mana value of that card.")
            .with_mana_cost(generic_cost(4)).id();
        let [zero, two, five] = [
            (
                "Tormod's Crypt",
                0,
                "{T}, Sacrifice this artifact: Exile target player's graveyard.",
            ),
            (
                "Mind Stone",
                2,
                "{T}: Add {C}.\n{1}, {T}, Sacrifice this artifact: Draw a card.",
            ),
            ("Gilded Lotus", 5, "{T}: Add three mana of any one color."),
        ]
        .map(|(name, value, text)| {
            scenario
                .add_artifact_to_hand_from_oracle(AI, name, text)
                .with_mana_cost(generic_cost(value))
                .id()
        });
        let mut base = scenario.build();
        base.cast(portal).commit();
        for _ in 0..8 {
            if matches!(base.state().waiting_for, WaitingFor::OptionalEffectChoice { source_id, .. } if source_id == portal)
            {
                break;
            }
            let action = match &base.state().waiting_for {
                WaitingFor::OrderTriggers { triggers, .. } => GameAction::OrderTriggers {
                    order: (0..triggers.len()).collect(),
                },
                _ => GameAction::PassPriority,
            };
            base.act(action).unwrap();
        }
        assert!(
            matches!(base.state().waiting_for, WaitingFor::OptionalEffectChoice { source_id, .. } if source_id == portal)
        );
        for donor in [None, Some(zero), Some(two), Some(five)] {
            let mut runner = GameRunner::from_state(base.state().clone());
            runner
                .act(GameAction::DecideOptionalEffect {
                    accept: donor.is_some(),
                })
                .unwrap();
            if let Some(card) = donor {
                runner
                    .act(GameAction::SelectCards { cards: vec![card] })
                    .unwrap();
                assert_eq!(runner.state().objects[&card].zone, Zone::Exile);
            }
            let state = runner.state_mut();
            opponent_end_step(state);
            untapped_land(state, CardId(90));
            let ritual = dark_ritual(state);
            let result = verdict(state, ritual, CardId(1));
            if donor == Some(two) {
                assert_neutral(result, "ritual_sink_activation");
            } else {
                assert_rejected(result, "ritual_no_sink");
            }
        }
    }

    #[test]
    fn quantity_only_mana_keeps_the_legacy_ritual_sink_estimate() {
        assert_eq!(
            activation_mana_value(&AbilityCost::ManaDynamic {
                quantity: QuantityExpr::Fixed { value: 6 },
                printed: None,
            }),
            Some(1)
        );
    }

    /// CR 602.2: the ritual's mana buys an activation. A {2} outlet on the
    /// AI's own board at the opponent's end step is a sink even with an empty
    /// hand behind the ritual.
    #[test]
    fn activation_on_own_board_is_a_sink() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        board_activation(&mut state, CardId(20), 2, false);

        assert_neutral(verdict(&state, ritual, CardId(1)), "ritual_sink_activation");
    }

    /// CR 702.6a + CR 307.1: an "activate only as a sorcery" outlet is not a
    /// sink at the opponent's end step, but it is in the AI's own main phase.
    #[test]
    fn sorcery_speed_activation_is_a_sink_only_in_own_main_phase() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        board_activation(&mut state, CardId(20), 2, true);

        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");

        own_main_phase(&mut state);
        assert_neutral(verdict(&state, ritual, CardId(1)), "ritual_sink_activation");
    }

    /// An outlet the pool cannot reach is not a sink: {5} against a reach of 3.
    #[test]
    fn activation_out_of_reach_is_not_a_sink() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        board_activation(&mut state, CardId(20), 5, false);

        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// CR 605.1a: a mana ability makes mana rather than spending it, so a
    /// tap-for-mana permanent on the AI's board is not a sink.
    #[test]
    fn mana_ability_on_own_board_is_not_a_sink() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        let rock = create_object(
            &mut state,
            CardId(20),
            AI,
            "Rock".to_string(),
            Zone::Battlefield,
        );
        let obj = state.objects.get_mut(&rock).unwrap();
        obj.card_types.core_types.push(CoreType::Artifact);
        let mut ability = AbilityDefinition::new(
            AbilityKind::Activated,
            Effect::Mana {
                produced: ManaProduction::Fixed {
                    colors: vec![ManaColor::Black],
                    contribution: ManaContribution::Base,
                },
                restrictions: Vec::new(),
                grants: Vec::new(),
                expiry: None,
                target: None,
            },
        );
        ability.cost = Some(AbilityCost::Tap);
        Arc::make_mut(&mut obj.abilities).push(ability);

        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// CR 903.8: the commander is castable from the command zone, which the
    /// hand scan cannot see. A {3} commander against a reach of 3 in the AI's
    /// own main phase is the ordinary ritual-into-commander line.
    #[test]
    fn commander_in_command_zone_is_a_sink() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        commander_in_command_zone(&mut state, 3);

        assert_neutral(verdict(&state, ritual, CardId(1)), "ritual_sink_commander");
    }

    /// CR 903.8: the {2} tax per previous command-zone cast is part of the
    /// price. One prior cast puts the same {3} commander at 5, past a reach of 3.
    #[test]
    fn commander_tax_can_put_the_commander_out_of_reach() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        let commander = commander_in_command_zone(&mut state, 3);
        state.commander_cast_count.insert(commander, 1);

        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    /// A creature commander is sorcery-speed: not a sink at the opponent's end
    /// step, mirroring the hand scan's CR 307.1 half.
    #[test]
    fn commander_is_not_a_sink_at_instant_speed() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        untapped_land(&mut state, CardId(10));
        let ritual = dark_ritual(&mut state);
        commander_in_command_zone(&mut state, 3);

        assert_rejected(verdict(&state, ritual, CardId(1)), "ritual_no_sink");
    }

    #[test]
    fn non_ritual_cast_is_na() {
        let mut state = GameState::new_two_player(42);
        opponent_end_step(&mut state);
        let creature = hand_card(&mut state, CardId(5), CoreType::Creature, 2);
        assert_neutral(verdict(&state, creature, CardId(5)), "ritual_sink_na");
    }

    #[test]
    fn registry_registers_ritual_sink() {
        assert!(PolicyRegistry::default().has_policy(PolicyId::RitualSink));
    }

    // ---- Colour-aware sinks and temporary mana-ability grants ----

    use engine::game::scenario::{GameScenario, P0, P1};
    use engine::types::mana::ManaCostShard;

    const CABAL_RITUAL_ORACLE: &str =
        "Add {B}{B}{B}.\nThreshold — Add {B}{B}{B}{B}{B} instead if there are seven or more cards in your graveyard.";
    const RAIN_OF_FILTH_ORACLE: &str =
        "Until end of turn, lands you control gain \"Sacrifice this land: Add {B}.\"";

    fn cost(generic: u32, shards: Vec<ManaCostShard>) -> ManaCost {
        ManaCost::Cost { shards, generic }
    }

    /// The AI's own precombat main with `lands` untapped Swamps, `spell` (from
    /// Oracle) in hand at `spell_cost`, and a creature at `follow_up` in hand.
    fn producer_board(
        lands: usize,
        name: &str,
        oracle: &str,
        spell_cost: ManaCost,
        follow_up: ManaCost,
    ) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..lands {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let spell = scenario
            .add_spell_to_hand_from_oracle(P0, name, true, oracle)
            .with_mana_cost(spell_cost)
            .id();
        scenario
            .add_creature_to_hand(P0, "Follow Up", 2, 2)
            .with_mana_cost(follow_up);
        let runner = scenario.build();
        (runner.state().clone(), spell)
    }

    fn cabal_board(lands: usize, follow_up: ManaCost) -> (GameState, ObjectId) {
        producer_board(
            lands,
            "Cabal Ritual",
            CABAL_RITUAL_ORACLE,
            cost(1, vec![ManaCostShard::Black]),
            follow_up,
        )
    }

    fn verdict_of(state: &GameState, spell: ObjectId) -> PolicyVerdict {
        verdict(state, spell, state.objects[&spell].card_id)
    }

    /// Cabal Ritual on two Swamps leaves only {B}s: a {U}{U} follow-up is out
    /// of reach although its mana value is not.
    #[test]
    fn fixed_colour_ritual_cannot_buy_an_off_colour_follow_up() {
        let (state, ritual) = cabal_board(2, cost(0, vec![ManaCostShard::Blue; 2]));
        assert!(
            is_ritual_parts(
                &state.objects[&ritual].card_types.core_types,
                &state.objects[&ritual].abilities
            ),
            "reach guard: the parsed Cabal Ritual is a ritual"
        );
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");
    }

    /// Positive controls: an on-colour follow-up, a hybrid pip the ritual's
    /// colour pays, and a spare source (three Swamps for a two-mana ritual)
    /// each keep the cast.
    #[test]
    fn fixed_colour_ritual_with_a_payable_or_spare_source_follow_up_is_kept() {
        let (state, ritual) = cabal_board(2, cost(0, vec![ManaCostShard::Black; 2]));
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let (state, ritual) = cabal_board(2, cost(0, vec![ManaCostShard::BlueBlack; 2]));
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let (state, ritual) = cabal_board(3, cost(0, vec![ManaCostShard::Blue; 2]));
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
    }

    /// CR 106.4: mana already floating stays for the follow-up and can pay its
    /// off-colour pip.
    #[test]
    fn floating_mana_covers_the_missing_colour() {
        let (mut state, ritual) = cabal_board(2, cost(0, vec![ManaCostShard::Blue]));
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");
        state.players[0]
            .mana_pool
            .add(engine::types::mana::ManaUnit::new(
                engine::types::mana::ManaType::Blue,
                ObjectId(0),
                false,
                vec![],
            ));
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
    }

    /// Dark Ritual paid from one source, with Divination ({2}{U}) to follow.
    /// `aqueduct` makes that source Dimir Aqueduct ("{T}: Add {U}{B}."),
    /// otherwise a Swamp.
    fn dark_ritual_board(aqueduct: bool) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        if aqueduct {
            scenario.add_land_from_oracle(P0, "Dimir Aqueduct", "{T}: Add {U}{B}.");
        } else {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario
            .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
            .with_mana_cost(cost(2, vec![ManaCostShard::Blue]));
        (scenario.build().state().clone(), ritual)
    }

    /// A source making two mana is counted as one, so after paying the ritual
    /// it still has mana (here the {U}) the colour check can't see: the check
    /// stands down to the count. A single-mana Swamp keeps it.
    #[test]
    fn multi_mana_source_stands_the_colour_check_down() {
        let (state, ritual) = dark_ritual_board(false);
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");
        let (state, ritual) = dark_ritual_board(true);
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
    }

    /// Hall's condition, not a greedy pass: two pips that both accept only
    /// blue need two blue, whatever the hybrid order.
    #[test]
    fn pip_cover_is_an_exact_matching() {
        let mut supply = ManaSupply::default();
        supply.add(ManaType::Blue, 1);
        supply.add(ManaType::White, 1);
        assert!(supply.covers_pips(
            &cost(3, vec![ManaCostShard::WhiteBlue, ManaCostShard::Blue]),
            None,
        ));
        assert!(!supply.covers_pips(
            &cost(
                0,
                vec![
                    ManaCostShard::Blue,
                    ManaCostShard::BlueBlack,
                    ManaCostShard::Blue
                ]
            ),
            None,
        ));
        // Phyrexian and {2/W} pips are payable another way: left out.
        assert!(supply.covers_pips(
            &cost(
                0,
                vec![ManaCostShard::PhyrexianRed, ManaCostShard::TwoGreen]
            ),
            None,
        ));
        let mut black_only = ManaSupply::default();
        black_only.add(ManaType::Black, 3);
        let two_u = cost(2, vec![ManaCostShard::Blue]);
        let two_c = cost(2, vec![ManaCostShard::Colorless]);
        assert!(!black_only.covers_pips(&two_u, None));
        assert!(black_only.covers_pips(&two_u, Some(ManaSpendPermission::AnyColor)));
        // CR 106.1a + CR 609.4b: "any color" relaxes coloured pips, not {C}.
        assert!(!black_only.covers_pips(&two_c, Some(ManaSpendPermission::AnyColor)));
        // CR 118.14: "mana of any type" also relaxes {C}.
        assert!(black_only.covers_pips(&two_c, Some(ManaSpendPermission::AnyTypeOrColor)));
    }

    fn rain_board(lands: usize, follow_up_generic: u32) -> (GameState, ObjectId) {
        producer_board(
            lands,
            "Rain of Filth",
            RAIN_OF_FILTH_ORACLE,
            cost(0, vec![ManaCostShard::Black]),
            cost(follow_up_generic, Vec::new()),
        )
    }

    /// Turn one, one Swamp: Rain of Filth leaves one sacrifice for {B}, so a
    /// three-mana follow-up is out of reach and the card is wasted.
    #[test]
    fn temporary_mana_grant_with_no_reachable_sink_is_rejected() {
        let (state, rain) = rain_board(1, 3);
        assert!(
            temporary_mana_grant_parts(&state.objects[&rain]).is_some(),
            "reach guard: the parsed Rain of Filth is a temporary mana grant: {:#?}",
            state.objects[&rain].abilities
        );
        assert_rejected(verdict_of(&state, rain), "ritual_no_sink");
    }

    /// Three Swamps: after paying {B}, two taps plus three sacrifices reach a
    /// five-mana follow-up.
    #[test]
    fn temporary_mana_grant_with_a_reachable_sink_is_kept() {
        let (state, rain) = rain_board(3, 5);
        assert_neutral(verdict_of(&state, rain), "ritual_sink_present");
        let (state, rain) = rain_board(3, 6);
        assert_rejected(verdict_of(&state, rain), "ritual_no_sink");
    }

    /// Production path: the scored pool drops the Cabal Ritual cast with only
    /// an off-colour follow-up and keeps it with an on-colour one.
    #[test]
    fn off_colour_ritual_is_dropped_from_the_scored_pool() {
        let config = AiConfig::default();
        let casts = |state: &GameState, spell: ObjectId| {
            crate::search::score_candidates(state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                        && score.is_finite()
                })
        };
        let (state, ritual) = cabal_board(2, cost(0, vec![ManaCostShard::Blue; 2]));
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == ritual
                )),
            "reach guard: the engine issues the Cabal Ritual cast"
        );
        assert!(!casts(&state, ritual), "the off-colour ritual is vetoed");
        // {1}{B}{B}: two Swamps cannot cast it, so the ritual is needed.
        let (state, ritual) = cabal_board(2, cost(1, vec![ManaCostShard::Black; 2]));
        assert!(casts(&state, ritual), "the on-colour ritual is kept");
        let (state, ritual) = dark_ritual_board(true);
        assert!(
            casts(&state, ritual),
            "Dark Ritual off Dimir Aqueduct into Divination is kept"
        );
        let (state, ritual) = dark_ritual_board(false);
        assert!(
            !casts(&state, ritual),
            "Dark Ritual off a Swamp into Divination is vetoed"
        );
    }

    /// Spend-as-any-color and mana-of-any-type permissions keep rituals that
    /// fund off-colour follow-ups (and {C} when any-type applies) even when the
    /// static source itself is tapped.
    #[test]
    fn spend_permission_keeps_off_colour_ritual_sink() {
        const CHROMATIC_ORRERY: &str = "You may spend mana as though it were mana of any color.\n\
{T}: Add {C}{C}{C}{C}{C}.\n\
{5}, {T}: Draw a card for each color among permanents you control.";
        const VIZIER_OF_THE_MENAGERIE: &str =
            "You may look at the top card of your library any time.\n\
You may cast creature spells from the top of your library.\n\
You can spend mana of any type to cast creature spells.";

        // 1. Tapped Chromatic Orrery + 1 Swamp + Dark Ritual + Divination ({2}{U}).
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let orrery = scenario
            .add_artifact_from_oracle(P0, "Chromatic Orrery", CHROMATIC_ORRERY)
            .id();
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let divination = scenario
            .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
            .with_mana_cost(cost(2, vec![ManaCostShard::Blue]))
            .id();
        let mut state = scenario.build().state().clone();
        state.objects.get_mut(&orrery).unwrap().tapped = true;
        assert!(
            state.objects[&orrery].tapped,
            "reach guard: Orrery is tapped"
        );
        assert_eq!(
            player_mana_spend_permission_for_spell_object(&state, P0, divination),
            Some(ManaSpendPermission::AnyColor),
            "reach guard: Orrery grants AnyColor while tapped"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let config = AiConfig::default();
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == ritual
                )),
            "reach guard: the engine issues the Dark Ritual cast"
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == ritual)
                        && score.is_finite()
                }),
            "tapped Chromatic Orrery keeps Dark Ritual into Divination in the scored pool"
        );

        // 2. Tapped Chromatic Orrery does NOT cover a {2}{C} colourless pip (CR 106.1a).
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let orrery = scenario
            .add_artifact_from_oracle(P0, "Chromatic Orrery", CHROMATIC_ORRERY)
            .id();
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario
            .add_spell_to_hand_from_oracle(P0, "Void Spell", false, "Draw a card.")
            .with_mana_cost(cost(2, vec![ManaCostShard::Colorless]));
        let mut state = scenario.build().state().clone();
        state.objects.get_mut(&orrery).unwrap().tapped = true;
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 3. Vizier of the Menagerie covers {C} on creature spells, not sorceries.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_creature_from_oracle(
            P0,
            "Vizier of the Menagerie",
            3,
            4,
            VIZIER_OF_THE_MENAGERIE,
        );
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let eldrazi = scenario
            .add_creature_to_hand(P0, "Eldrazi", 3, 2)
            .with_mana_cost(cost(2, vec![ManaCostShard::Colorless]))
            .id();
        let state = scenario.build().state().clone();
        assert_eq!(
            player_mana_spend_permission_for_spell_object(&state, P0, eldrazi),
            Some(ManaSpendPermission::AnyTypeOrColor),
            "reach guard: Vizier grants AnyTypeOrColor to creature spells"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_creature_from_oracle(
            P0,
            "Vizier of the Menagerie",
            3,
            4,
            VIZIER_OF_THE_MENAGERIE,
        );
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let divination = scenario
            .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
            .with_mana_cost(cost(2, vec![ManaCostShard::Blue]))
            .id();
        let state = scenario.build().state().clone();
        assert_eq!(
            player_mana_spend_permission_for_spell_object(&state, P0, divination),
            None,
            "reach guard: Vizier does not apply to non-creature spells"
        );
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 4. Tapped Chromatic Orrery + {2}{U} commander in command zone (no hand sinks).
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let orrery = scenario
            .add_artifact_from_oracle(P0, "Chromatic Orrery", CHROMATIC_ORRERY)
            .id();
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let mut state = scenario.build().state().clone();
        state.objects.get_mut(&orrery).unwrap().tapped = true;
        let cmd_id = create_object(
            &mut state,
            CardId(99),
            AI,
            "Blue Commander".to_string(),
            Zone::Command,
        );
        let cmd_obj = state.objects.get_mut(&cmd_id).unwrap();
        cmd_obj.card_types.core_types.push(CoreType::Creature);
        cmd_obj.mana_cost = cost(2, vec![ManaCostShard::Blue]);
        cmd_obj.is_commander = true;
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_commander");
    }

    /// CR 601.2f: colored cost reductions (Ragemonger: Minotaur spells cost
    /// {B}{R} less to cast) eliminate off-colour printed pips and reduce total
    /// mana value, so a ritual's mana can pay the modified cost.
    #[test]
    fn colored_cost_reduction_keeps_ritual_sink() {
        const RAGEMONGER_ORACLE: &str = "Minotaur spells you cast cost {B}{R} less to cast. This effect reduces only the amount of colored mana you pay.";

        let ragemonger_board = |subtypes: Vec<&str>, follow_up_cost: ManaCost| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario
                .add_creature_from_oracle(P0, "Ragemonger", 2, 3, RAGEMONGER_ORACLE)
                .with_subtypes(vec!["Minotaur", "Shaman"]);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let follow_up = scenario
                .add_creature_to_hand(P0, "Follow Up Creature", 2, 2)
                .with_subtypes(subtypes)
                .with_mana_cost(follow_up_cost)
                .id();
            (scenario.build().state().clone(), ritual, follow_up)
        };

        // 1. Ragemonger reduces Minotaur Skullcleaver ({2}{R}) to {2}, payable by Dark Ritual's {B}{B}{B}.
        let (state, ritual, skullcleaver) =
            ragemonger_board(vec!["Minotaur"], cost(2, vec![ManaCostShard::Red]));
        assert_eq!(
            display_spell_cost(&state, P0, skullcleaver),
            Some(cost(2, Vec::new())),
            "reach guard: Ragemonger reduces {{2}}{{R}} Minotaur to {{2}}"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let config = AiConfig::default();
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == ritual)
                        && score.is_finite()
                }),
            "Ragemonger keeps Dark Ritual into Minotaur Skullcleaver in the scored pool"
        );

        // 2. Printed MV 5 ({3}{B}{R}) reduced to {3} fits within reach 3.
        let (state, ritual, big_minotaur) = ragemonger_board(
            vec!["Minotaur"],
            cost(3, vec![ManaCostShard::Black, ManaCostShard::Red]),
        );
        assert_eq!(
            display_spell_cost(&state, P0, big_minotaur),
            Some(cost(3, Vec::new())),
            "reach guard: Ragemonger reduces {{3}}{{B}}{{R}} Minotaur to {{3}}"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");

        // 3. Negative control: non-Minotaur {2}{R} does not receive the reduction.
        let (state, ritual, non_minotaur) =
            ragemonger_board(vec!["Goblin"], cost(2, vec![ManaCostShard::Red]));
        assert_eq!(
            display_spell_cost(&state, P0, non_minotaur),
            Some(cost(2, vec![ManaCostShard::Red])),
            "reach guard: non-Minotaur keeps {{2}}{{R}}"
        );
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");
    }

    /// CR 601.2f: cost reductions on the ritual itself (Jet Medallion reducing
    /// Cabal Ritual from `{1}{B}` to `{B}`) keep an untapped Island spare so
    /// the colour veto stands down and expand reach from 3 to 4.
    #[test]
    fn ritual_cost_reduction_governs_colour_veto_and_reach() {
        const JET_MEDALLION_ORACLE: &str = "Black spells you cast cost {1} less to cast.";
        const SAPPHIRE_MEDALLION_ORACLE: &str = "Blue spells you cast cost {1} less to cast.";

        let board =
            |medallion: Option<(&str, &str)>, with_island: bool, follow_up_cost: ManaCost| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                scenario.add_basic_land(P0, ManaColor::Black);
                if with_island {
                    scenario.add_basic_land(P0, ManaColor::Blue);
                }
                if let Some((name, oracle)) = medallion {
                    scenario.add_artifact_from_oracle(P0, name, oracle);
                }
                let ritual = scenario
                    .add_spell_to_hand_from_oracle(P0, "Cabal Ritual", true, CABAL_RITUAL_ORACLE)
                    .with_mana_cost(cost(1, vec![ManaCostShard::Black]))
                    .id();
                let follow_up = scenario
                    .add_spell_to_hand_from_oracle(P0, "Follow Up", false, "Draw two cards.")
                    .with_mana_cost(follow_up_cost)
                    .id();
                (scenario.build().state().clone(), ritual, follow_up)
            };

        // 1. Regression board: Jet Medallion + Swamp + Island + Cabal Ritual + Divination ({2}{U}).
        let (state, ritual, _) = board(
            Some(("Jet Medallion", JET_MEDALLION_ORACLE)),
            true,
            cost(2, vec![ManaCostShard::Blue]),
        );
        assert_eq!(
            display_spell_cost(&state, P0, ritual),
            Some(cost(0, vec![ManaCostShard::Black])),
            "reach guard: Jet Medallion reduces Cabal Ritual to {{B}}"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let config = AiConfig::default();
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == ritual)
                        && score.is_finite()
                }),
            "Jet Medallion keeps Cabal Ritual into Divination in the scored pool"
        );

        // 2. Reduced ritual cost expands reach: 2 sources - 1 + 3 = 4 buys a {4} spell.
        let (state, ritual, four_drop) = board(
            Some(("Jet Medallion", JET_MEDALLION_ORACLE)),
            true,
            cost(4, Vec::new()),
        );
        assert_eq!(
            display_spell_cost(&state, P0, four_drop),
            Some(cost(4, Vec::new())),
            "reach guard: colourless follow-up is unreduced at {{4}}"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");

        // 3. Negative control: Jet Medallion with only 1 Swamp leaves no spare source.
        let (state, ritual, _) = board(
            Some(("Jet Medallion", JET_MEDALLION_ORACLE)),
            false,
            cost(2, vec![ManaCostShard::Blue]),
        );
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 4. Negative control: Sapphire Medallion does not reduce Cabal Ritual.
        let (state, ritual, _) = board(
            Some(("Sapphire Medallion", SAPPHIRE_MEDALLION_ORACLE)),
            true,
            cost(2, vec![ManaCostShard::Blue]),
        );
        assert_eq!(
            display_spell_cost(&state, P0, ritual),
            Some(cost(1, vec![ManaCostShard::Black])),
            "reach guard: Sapphire Medallion leaves Cabal Ritual at {{1}}{{B}}"
        );
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");
    }

    /// CR 601.2f + CR 602.2b: activation cost reductions (Training Grounds)
    /// bring battlefield activations within a ritual's reach.
    #[test]
    fn activation_cost_reduction_keeps_ritual_sink() {
        const TRAINING_GROUNDS_ORACLE: &str =
            "Activated abilities of creatures you control cost {2} less to activate. This effect can't reduce the mana in that cost to less than one mana.";

        let board = |with_grounds: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            if with_grounds {
                scenario.add_enchantment_from_oracle(
                    P0,
                    "Training Grounds",
                    TRAINING_GROUNDS_ORACLE,
                );
            }
            let creature = scenario
                .add_creature_from_oracle(P0, "Mana Sink Adept", 2, 2, "{4}: Draw a card.")
                .id();
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            (scenario.build().state().clone(), ritual, creature)
        };

        let (state, ritual, creature) = board(true);
        assert_eq!(
            activation_cost_before_target_selection(&state, P0, creature, 0)
                .as_ref()
                .and_then(activation_mana_value),
            Some(2),
            "reach guard: Training Grounds reduces {{4}} activation to {{2}}"
        );
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_activation");

        let (state, ritual, _) = board(false);
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // Activation cost increase (Suppression Field) pushes a printed {2}
        // ability to {4}, out of Dark Ritual's 3-mana reach.
        const SUPPRESSION_FIELD_ORACLE: &str =
            "Activated abilities cost {2} more to activate unless they're mana abilities.";
        let tax_board = |with_tax: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            if with_tax {
                scenario.add_enchantment_from_oracle(
                    P1,
                    "Suppression Field",
                    SUPPRESSION_FIELD_ORACLE,
                );
            }
            let creature = scenario
                .add_creature_from_oracle(P0, "Taxed Adept", 2, 2, "{2}: Draw a card.")
                .id();
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            (scenario.build().state().clone(), ritual, creature)
        };
        let (state, ritual, creature) = tax_board(true);
        assert_eq!(
            activation_cost_before_target_selection(&state, P0, creature, 0)
                .as_ref()
                .and_then(activation_mana_value),
            Some(4),
            "reach guard: Suppression Field raises {{2}} activation to {{4}}"
        );
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        let (state, ritual, _) = tax_board(false);
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_activation");
    }

    /// CR 601.2b + CR 702.37c + CR 708.4 + CR 702.160a + CR 715.3a: alternative
    /// casting methods (Willbender face-down Morph {3}, Phyrexian Fleshgorger
    /// Prototype {1}{B}{B}, instant Adventure {1}{R}) count as ritual sinks
    /// when legal in this timing window and payable, while free pitch Evoke and
    /// timing/tax-gated alternatives stay rejected.
    #[test]
    fn alternative_casting_methods_govern_ritual_sinks() {
        use engine::game::game_object::BackFaceData;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::card::LayoutKind;

        let db = crate::test_support::shared_integration_card_db();

        // 1. Regression board: 1 Swamp, Dark Ritual, Willbender ({1}{U}, Morph {1}{U})
        //    in AI's main phase.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_real_card(P0, "Willbender", Zone::Hand, db);
        let mut state = scenario.build().state().clone();
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let config = AiConfig::default();
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == ritual)
                        && score.is_finite()
                }),
            "Willbender face-down cast keeps Dark Ritual in the scored pool"
        );

        // 2. Negative control (timing, CR 307.1 + CR 708.4): at opponent's end
        //    step, face-down Willbender is sorcery-speed.
        opponent_end_step(&mut state);
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 3. Negative control (cost increase): 2 Swamps + Sphere of Resistance
        //    raises Dark Ritual to {1}{B} (reach 3) and face-down Willbender to {4}.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        scenario.add_artifact_from_oracle(
            P1,
            "Sphere of Resistance",
            "Spells cost {1} more to cast.",
        );
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_real_card(P0, "Willbender", Zone::Hand, db);
        let state = scenario.build().state().clone();
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 4. Positive control (Prototype, CR 702.160a): 1 Swamp, Dark Ritual,
        //    Phyrexian Fleshgorger ({7}, Prototype {1}{B}{B}) in main phase.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_real_card(P0, "Phyrexian Fleshgorger", Zone::Hand, db);
        let state = scenario.build().state().clone();
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");

        // 5. Positive control (instant Adventure, CR 715.3a): 2 Mountains,
        //    Pyretic Ritual ({1}{R} -> {R}{R}{R}), creature with instant Adventure
        //    {1}{R} at opponent's end step.
        let adventure_board = |with_adventure_face: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, "Add {R}{R}{R}.")
                .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                .id();
            let giant = scenario
                .add_creature_to_hand(P0, "Giant Adventurer", 4, 3)
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]))
                .id();
            let mut state = scenario.build().state().clone();
            opponent_end_step(&mut state);
            if with_adventure_face {
                let mut back = BackFaceData {
                    name: "Stomp".to_string(),
                    mana_cost: cost(1, vec![ManaCostShard::Red]),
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
            }
            (state, ritual)
        };
        let (state, ritual) = adventure_board(true);
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        let (state, ritual) = adventure_board(false);
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 6. Negative control (zero-mana pitch Evoke, CR 702.74a): Fury ({3}{R}{R},
        //    Evoke — Exile a red card from your hand) spends no mana, both
        //    without and with an unreachable red pitch card in hand.
        for with_red_pitch in [false, true] {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario.add_real_card(P0, "Fury", Zone::Hand, db);
            if with_red_pitch {
                scenario
                    .add_creature_to_hand(P0, "Big Red Pitch", 5, 5)
                    .with_mana_cost(cost(4, vec![ManaCostShard::Red, ManaCostShard::Red]));
            }
            let state = scenario.build().state().clone();
            assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");
        }

        // 7. Morph land (Zoetic Cavern class, CR 702.37c + CR 708.4): a land in hand
        //    with Morph is castable face down for {3} during own main phase, not
        //    at an opponent's end step.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario
            .add_land_to_hand(P0, "Morphing Cavern")
            .from_oracle_text("Morph {2}");
        let mut state = scenario.build().state().clone();
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
        opponent_end_step(&mut state);
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 8. Command-zone alternative cast + commander tax (CR 903.8): a Morph
        //    commander in the command zone is castable face down for {3} on its
        //    first cast, and moves out of reach at {3} + {2} after one prior cast.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let mut state = scenario.build().state().clone();
        state.format_config.command_zone = true;
        let cmd_card_id = CardId(state.next_object_id);
        let cmd_id = create_object(
            &mut state,
            cmd_card_id,
            P0,
            "Morph Commander".to_string(),
            Zone::Command,
        );
        let cmd_obj = state.objects.get_mut(&cmd_id).unwrap();
        cmd_obj.card_types.core_types.push(CoreType::Creature);
        cmd_obj.base_card_types = cmd_obj.card_types.clone();
        cmd_obj.mana_cost = cost(4, vec![ManaCostShard::Blue, ManaCostShard::Blue]);
        cmd_obj.base_mana_cost = cmd_obj.mana_cost.clone();
        cmd_obj
            .keywords
            .push(Keyword::Morph(engine::types::keywords::MorphCost::Mana(
                cost(0, vec![ManaCostShard::Blue]),
            )));
        cmd_obj.base_keywords = cmd_obj.keywords.clone();
        cmd_obj.is_commander = true;
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_commander");
        state.commander_cast_count.insert(cmd_id, 1);
        assert_rejected(verdict_of(&state, ritual), "ritual_no_sink");

        // 9. Split back face (CR 709.3): front {4}{U}{U} is unreachable, back {1}{B}{B}
        //    is covered by 1 Swamp + Dark Ritual.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let split_card = scenario
            .add_spell_to_hand_from_oracle(P0, "Half A", false, "Draw a card.")
            .with_mana_cost(cost(4, vec![ManaCostShard::Blue, ManaCostShard::Blue]))
            .id();
        let mut state = scenario.build().state().clone();
        let mut split_back = BackFaceData {
            name: "Half B".to_string(),
            mana_cost: cost(1, vec![ManaCostShard::Black, ManaCostShard::Black]),
            layout_kind: Some(LayoutKind::Split),
            ..BackFaceData::default()
        };
        split_back.card_types.core_types.push(CoreType::Sorcery);
        split_back.abilities.push(AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::Draw {
                count: QuantityExpr::Fixed { value: 1 },
                target: TargetFilter::Controller,
            },
        ));
        state.objects.get_mut(&split_card).unwrap().back_face = Some(split_back);
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");

        // 10. Disguise (CR 702.168b): Printlifter Ooze ({1}{G}, Disguise) counts as
        //     a face-down {3} sink in main phase.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, "Add {B}{B}{B}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_real_card(P0, "Printlifter Ooze", Zone::Hand, db);
        let state = scenario.build().state().clone();
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");

        // 11. Omen instant back face (CR 720.3a): creature with instant Omen {1}{R}
        //     counts as a sink at opponent's end step with Pyretic Ritual.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, "Add {R}{R}{R}.")
            .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
            .id();
        let dragon = scenario
            .add_creature_to_hand(P0, "Omen Dragon", 5, 5)
            .with_mana_cost(generic_cost(5))
            .id();
        let mut state = scenario.build().state().clone();
        opponent_end_step(&mut state);
        let mut omen_back = BackFaceData {
            name: "Dragon Omen".to_string(),
            mana_cost: cost(1, vec![ManaCostShard::Red]),
            layout_kind: Some(LayoutKind::Omen),
            ..BackFaceData::default()
        };
        omen_back.card_types.core_types.push(CoreType::Instant);
        omen_back.card_types.subtypes.push("Omen".to_string());
        omen_back.abilities.push(AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::DealDamage {
                amount: QuantityExpr::Fixed { value: 2 },
                target: TargetFilter::Any,
                damage_source: None,
                excess: None,
            },
        ));
        state.objects.get_mut(&dragon).unwrap().back_face = Some(omen_back);
        assert_neutral(verdict_of(&state, ritual), "ritual_sink_present");
    }

    const DARK_RITUAL_TEXT: &str = "Add {B}{B}{B}.";

    /// [`verdict`] with `offers` as the decision's issued candidates: the
    /// actions the engine says are legal, and so payable, right now.
    fn verdict_offering(
        state: &GameState,
        ritual: ObjectId,
        offers: &[GameAction],
    ) -> PolicyVerdict {
        let config = AiConfig::default();
        verdict_offering_in(state, ritual, offers, &AiContext::empty(&config.weights))
    }

    fn verdict_offering_in(
        state: &GameState,
        ritual: ObjectId,
        offers: &[GameAction],
        context: &AiContext,
    ) -> PolicyVerdict {
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: ritual,
                card_id: state.objects[&ritual].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority { player: AI },
            candidates: offers
                .iter()
                .map(|action| CandidateAction {
                    action: action.clone(),
                    metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
                })
                .collect(),
        };
        let config = AiConfig::default();
        RitualSinkPolicy.verdict(&PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    fn offer_cast(state: &GameState, object_id: ObjectId) -> GameAction {
        GameAction::CastSpell {
            object_id,
            card_id: state.objects[&object_id].card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Auto,
        }
    }

    fn offers_object(offers: &[GameAction]) -> ObjectId {
        offers[0].source_object().expect("a cast offer")
    }

    fn offer_activation(source_id: ObjectId, ability_index: usize) -> GameAction {
        GameAction::ActivateAbility {
            source_id,
            ability_index,
            payment_mode: CastPaymentMode::Auto,
        }
    }

    /// Two lands and a two-drop the engine already offers: the ritual's mana
    /// buys nothing the lands could not (CR 106.4).
    #[test]
    fn ritual_into_an_already_castable_sink_is_rejected() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        untapped_land(&mut state, CardId(90));
        untapped_land(&mut state, CardId(91));
        let ritual = dark_ritual(&mut state);
        let two_drop = hand_card(&mut state, CardId(2), CoreType::Creature, 2);
        assert_rejected(
            verdict_offering(&state, ritual, &[offer_cast(&state, two_drop)]),
            "ritual_sink_unneeded",
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// Two castable two-drops on two lands: the ritual turns a one-spell turn
    /// into a two-spell turn.
    #[test]
    fn ritual_for_a_multi_spell_turn_is_kept() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        untapped_land(&mut state, CardId(90));
        untapped_land(&mut state, CardId(91));
        let ritual = dark_ritual(&mut state);
        let first = hand_card(&mut state, CardId(2), CoreType::Creature, 2);
        let second = hand_card(&mut state, CardId(3), CoreType::Creature, 2);
        let offers = [offer_cast(&state, first), offer_cast(&state, second)];
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// An {X} spell spends whatever the ritual adds (CR 107.3a).
    #[test]
    fn ritual_into_an_x_spell_is_kept() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        untapped_land(&mut state, CardId(90));
        untapped_land(&mut state, CardId(91));
        let ritual = dark_ritual(&mut state);
        let x_spell = hand_card(&mut state, CardId(2), CoreType::Sorcery, 0);
        state.objects.get_mut(&x_spell).unwrap().mana_cost = ManaCost::Cost {
            shards: vec![ManaCostShard::X],
            generic: 1,
        };
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_cast(&state, x_spell)]),
            "ritual_sink_present",
        );
    }

    /// The AI's own creature with a `{1}` activation, from Oracle text.
    fn activation_board(activation_text: &str) -> (GameState, ObjectId, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let creature = scenario
            .add_creature_from_oracle(P0, "Golem", 1, 1, activation_text)
            .id();
        (scenario.build().state().clone(), ritual, creature)
    }

    /// A `{1}` evasion grant is had once however often it is activated, and
    /// the lands already pay for it: no reason to ritual.
    #[test]
    fn idempotent_affordable_activation_does_not_need_the_ritual() {
        let (state, ritual, golem) = activation_board(
            "{1}: This creature can't be blocked this turn except by creatures with haste.",
        );
        assert_rejected(
            verdict_offering(&state, ritual, &[offer_activation(golem, 0)]),
            "ritual_sink_unneeded",
        );
    }

    /// A `{1}: +1/+0` pump adds up with every activation (CR 613.4c), so the
    /// ritual's extra mana is more damage.
    #[test]
    fn stacking_activation_keeps_the_ritual() {
        let (state, ritual, golem) =
            activation_board("{1}: This creature gets +1/+0 until end of turn.");
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_activation(golem, 0)]),
            "ritual_sink_activation",
        );
    }

    /// A counterspell answers nothing with an empty stack, so it is no reason
    /// to ritual at the opponent's end step; with an opponent's spell to
    /// answer, it is.
    #[test]
    fn counterspell_is_a_ritual_sink_only_with_a_spell_to_counter() {
        let board = || {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::End);
            scenario.add_basic_land(P0, ManaColor::Black);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Counterspell", true, "Counter target spell.")
                .with_mana_cost(cost(2, Vec::new()));
            let mut state = scenario.build().state().clone();
            state.active_player = OPPONENT;
            state.priority_player = AI;
            (state, ritual)
        };
        let (state, ritual) = board();
        assert_rejected(
            verdict_offering(&state, ritual, &[]),
            "ritual_sink_unneeded",
        );

        let (mut state, ritual) = board();
        let spell = create_object(
            &mut state,
            CardId(77),
            OPPONENT,
            "Their Spell".to_string(),
            Zone::Stack,
        );
        state.objects.get_mut(&spell).unwrap().mana_cost = generic_cost(3);
        state
            .stack
            .push_back(engine::types::game_state::StackEntry {
                id: spell,
                source_id: spell,
                controller: OPPONENT,
                kind: engine::types::game_state::StackEntryKind::Spell {
                    ability: None,
                    card_id: CardId(77),
                    casting_variant: Default::default(),
                    actual_mana_spent: 0,
                },
            });
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 702.40a: a storm spell in hand counts the ritual's own cast, so the
    /// ritual is kept even when the lands already cast the storm spell; the
    /// same card without storm is not reason enough.
    #[test]
    fn storm_spell_in_hand_keeps_the_ritual() {
        const DRAIN: &str = "Target player loses 2 life and you gain 2 life.";
        let board = |text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..4 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let drain = scenario
                .add_spell_to_hand_from_oracle(P0, "Drain", false, text)
                .with_mana_cost(cost(2, vec![ManaCostShard::Black; 2]))
                .id();
            (scenario.build().state().clone(), ritual, drain)
        };
        let (state, ritual, drain) = board(&format!("{DRAIN}\nStorm"));
        assert!(
            state.objects[&drain].has_keyword(&Keyword::Storm),
            "reach guard: storm parses"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_cast(&state, drain)]),
            "ritual_sink_storm",
        );
        let (state, ritual, drain) = board(DRAIN);
        assert_rejected(
            verdict_offering(&state, ritual, &[offer_cast(&state, drain)]),
            "ritual_sink_unneeded",
        );
    }

    /// A pump instant is a sink only while an attack is under way; outside
    /// combat it answers nothing.
    #[test]
    fn combat_trick_is_a_ritual_sink_only_during_an_attack() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::DeclareBlockers);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Pump",
                true,
                "Target creature gets +3/+0 until end of turn.",
            )
            .with_mana_cost(generic_cost(2));
        let attacker = scenario.add_creature(P0, "Attacker", 2, 2).id();
        let mut state = scenario.build().state().clone();
        assert_rejected(
            verdict_offering(&state, ritual, &[]),
            "ritual_sink_unneeded",
        );
        state.combat = Some(engine::game::combat::CombatState {
            attackers: vec![engine::game::combat::AttackerInfo::attacking_player(
                attacker, OPPONENT,
            )],
            ..Default::default()
        });
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 601.2h: a {B} activation and a {B} spell are each castable from a
    /// Swamp and an Island, but not together; the ritual's {B}{B}{B} pays
    /// both. Two Swamps pay both without it.
    #[test]
    fn coloured_activation_and_spell_that_share_a_colour_keep_the_ritual() {
        let board = |second_land: ManaColor| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, second_land);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let flier = scenario
                .add_creature_from_oracle(
                    P0,
                    "Bat",
                    1,
                    1,
                    "{B}: This creature gains flying until end of turn.",
                )
                .id();
            let spell = scenario
                .add_creature_to_hand(P0, "Follow Up", 1, 1)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let state = scenario.build().state().clone();
            let offers = [offer_activation(flier, 0), offer_cast(&state, spell)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(ManaColor::Blue);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(ManaColor::Black);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// Gives `card` an Adventure face of `core_type` at `mana_cost` that deals
    /// 2 damage to any target.
    fn give_adventure(
        state: &mut GameState,
        card: ObjectId,
        mana_cost: ManaCost,
        core_type: CoreType,
    ) {
        use engine::game::game_object::BackFaceData;
        use engine::types::card::LayoutKind;

        let mut back = BackFaceData {
            name: "Adventure Face".to_string(),
            mana_cost,
            layout_kind: Some(LayoutKind::Adventure),
            ..BackFaceData::default()
        };
        back.card_types.core_types.push(core_type);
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
        state.objects.get_mut(&card).unwrap().back_face = Some(back);
    }

    /// CR 601.2b + CR 715.3: a {2}{R} creature with a {1}{R} Adventure on a
    /// Swamp and a Mountain. The engine offers the card for its Adventure,
    /// but the creature itself needs Dark Ritual, so the ritual is kept.
    /// Four Mountains cast the Adventure and then the creature from exile
    /// (CR 715.3d) without it.
    #[test]
    fn a_cast_offered_through_a_cheap_alternative_still_needs_the_ritual() {
        let board = |mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let adventurer = scenario
                .add_creature_to_hand(P0, "Adventurer", 3, 3)
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]))
                .id();
            let mut state = scenario.build().state().clone();
            give_adventure(
                &mut state,
                adventurer,
                cost(1, vec![ManaCostShard::Red]),
                CoreType::Sorcery,
            );
            let offers = [offer_cast(&state, adventurer)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(1);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(4);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.33a: an {R} instant with kicker {4} on four Mountains. The
    /// unkicked cast is offered, but only Pyretic Ritual pays {4}{R}, so the
    /// ritual is kept. Without kicker, or on five Mountains that already pay
    /// the kicked cast, it is rejected.
    #[test]
    fn a_kicker_the_lands_cannot_pay_keeps_the_ritual() {
        const PYRETIC_RITUAL_TEXT: &str = "Add {R}{R}{R}.";
        let board = |mountains: usize, oracle: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, PYRETIC_RITUAL_TEXT)
                .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                .id();
            let burst = scenario
                .add_spell_to_hand_from_oracle(P0, "Burst", true, oracle)
                .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                .id();
            let state = scenario.build().state().clone();
            let offers = [offer_cast(&state, burst)];
            (state, ritual, offers)
        };
        let kicked = "Kicker {4}\nBurst deals 2 damage to any target. If this spell was kicked, it deals 4 damage instead.";
        let unkicked = "Burst deals 2 damage to any target.";
        let (state, ritual, offers) = board(4, kicked);
        assert!(
            matches!(
                state.objects[&offers_object(&offers)].additional_cost,
                Some(AdditionalCost::Kicker { .. })
            ),
            "reach guard: the kicker parses"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        for (mountains, oracle) in [(4, unkicked), (5, kicked)] {
            let (state, ritual, offers) = board(mountains, oracle);
            assert_rejected(
                verdict_offering(&state, ritual, &offers),
                "ritual_sink_unneeded",
            );
        }
    }

    /// CR 702.33a: an {R} instant with kicker {4} beside an {R} instant on
    /// five Mountains. Either is castable, and the kicked one alone is too,
    /// but kicked beside the other they cost six: Pyretic Ritual makes that,
    /// so it is kept. Six Mountains pay both without it.
    #[test]
    fn a_payable_kicker_counts_toward_a_set_the_ritual_funds() {
        const PYRETIC_RITUAL_TEXT: &str = "Add {R}{R}{R}.";
        let board = |mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, PYRETIC_RITUAL_TEXT)
                .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                .id();
            let spells = [
                (
                    "Burst",
                    "Kicker {4}\nBurst deals 2 damage to any target. If this spell was kicked, it deals 4 damage instead.",
                ),
                ("Zap", "Zap deals 2 damage to any target."),
            ]
            .map(|(name, oracle)| {
                scenario
                    .add_spell_to_hand_from_oracle(P0, name, true, oracle)
                    .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                    .id()
            });
            let state = scenario.build().state().clone();
            let offers = spells.map(|spell| offer_cast(&state, spell));
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(5);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(6);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// Two lands that each tap for {C}{C} beside two Swamps make six mana from
    /// four sources, so Dark Ritual reaches eight: a lone {7}{B} creature in
    /// hand is a sink it funds, and it is kept. Four lands that tap for one
    /// reach six, and there is nothing to cast.
    #[test]
    fn a_lone_sink_is_priced_against_what_multi_mana_sources_make() {
        let board = |land_text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Black);
            for name in ["First Waste", "Second Waste"] {
                scenario.add_land_from_oracle(P0, name, land_text);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario
                .add_creature_to_hand(P0, "Big Follow Up", 8, 8)
                .with_mana_cost(cost(7, vec![ManaCostShard::Black]));
            let state = scenario.build().state().clone();
            (state, ritual)
        };
        let (state, ritual) = board("{T}: Add {C}{C}.");
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
        let (state, ritual) = board("{T}: Add {C}.");
        assert_rejected(verdict_offering(&state, ritual, &[]), "ritual_no_sink");
    }

    /// CR 702.33b: a {B} instant with "kicker {3} and/or {4}" on three
    /// Swamps. The {3} leg alone costs {3}{B}, which only Dark Ritual pays, so
    /// the ritual is kept although both legs together cost more than it
    /// reaches. On five Swamps either leg alone is payable and both together
    /// are out of reach, so it is rejected.
    #[test]
    fn each_and_or_kicker_leg_is_priced_on_its_own() {
        let board = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let burst = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Burst",
                    true,
                    "Kicker {3} and/or {4}\nBurst deals 2 damage to any target.",
                )
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let state = scenario.build().state().clone();
            let offers = [offer_cast(&state, burst)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(3);
        assert!(
            matches!(
                &state.objects[&offers_object(&offers)].additional_cost,
                Some(AdditionalCost::Kicker { costs, .. }) if costs.len() == 2
            ),
            "reach guard: both kicker legs parse"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(5);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 118.9: a {2}{B}{B} creature that may be cast for 4 life instead, on
    /// two Swamps, offered as a cast. The engine lists the life alternative,
    /// so the offer may be for it, and the creature's own cost needs Dark
    /// Ritual: the ritual is kept. Four Swamps pay the cost without it.
    #[test]
    fn a_cast_offered_through_a_life_alternative_still_needs_the_ritual() {
        use engine::types::ability::SpellCastingOption;

        let board = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let creature = scenario
                .add_creature_to_hand(P0, "Life Payer", 4, 4)
                .with_mana_cost(cost(2, vec![ManaCostShard::Black, ManaCostShard::Black]))
                .id();
            let mut state = scenario.build().state().clone();
            state
                .objects
                .get_mut(&creature)
                .unwrap()
                .casting_options
                .push(SpellCastingOption::alternative_cost(AbilityCost::PayLife {
                    amount: QuantityExpr::Fixed { value: 4 },
                }));
            let offers = [offer_cast(&state, creature)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(2);
        assert!(
            !display_alternative_spell_casts(&state, P0, offers_object(&offers)).is_empty(),
            "reach guard: the engine lists the life alternative"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(4);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// Two lands that each tap for {C}{C} beside two Swamps make six mana from
    /// four sources. Two {3}{B} creatures cost eight together: more than the
    /// six, within Dark Ritual's eight, so the ritual is kept. Four lands
    /// that tap for one make four, the ritual reaches six, and the pair stays
    /// out of reach.
    #[test]
    fn a_set_is_priced_against_what_multi_mana_sources_make() {
        let board = |land_text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Black);
            for name in ["First Waste", "Second Waste"] {
                scenario.add_land_from_oracle(P0, name, land_text);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let creatures = ["First Follow Up", "Second Follow Up"].map(|name| {
                scenario
                    .add_creature_to_hand(P0, name, 3, 3)
                    .with_mana_cost(cost(3, vec![ManaCostShard::Black]))
                    .id()
            });
            let state = scenario.build().state().clone();
            let offers = creatures.map(|creature| offer_cast(&state, creature));
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board("{T}: Add {C}{C}.");
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board("{T}: Add {C}.");
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// A {U} creature with an {X}{U} Adventure on a Swamp and an Island: the
    /// creature is payable now, and the Adventure takes whatever X the ritual
    /// adds, so Dark Ritual is kept.
    #[test]
    fn an_x_alternative_beside_a_payable_cast_keeps_the_ritual() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Blue);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let adventurer = scenario
            .add_creature_to_hand(P0, "Adventurer", 1, 1)
            .with_mana_cost(cost(0, vec![ManaCostShard::Blue]))
            .id();
        let mut state = scenario.build().state().clone();
        give_adventure(
            &mut state,
            adventurer,
            cost(0, vec![ManaCostShard::X, ManaCostShard::Blue]),
            CoreType::Sorcery,
        );
        let offers = [offer_cast(&state, adventurer)];
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 709.3b + CR 715.3b: a {U}{U} creature with an instant {3}{U}
    /// counterspell Adventure on a Swamp and two Islands. The creature's cast
    /// is offered and the Adventure is not payable, but with no spell to
    /// counter the Adventure has nothing to answer, so Dark Ritual is
    /// rejected. With an opponent's spell on the stack it is kept.
    #[test]
    fn idle_reactive_adventure_does_not_keep_the_ritual() {
        use engine::game::game_object::BackFaceData;
        use engine::types::card::LayoutKind;

        let counter_abilities = {
            let mut scenario = GameScenario::new();
            let id = scenario
                .add_spell_to_hand_from_oracle(P0, "Counter Face", true, "Counter target spell.")
                .id();
            scenario.build().state().objects[&id].abilities.to_vec()
        };
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Blue);
        scenario.add_basic_land(P0, ManaColor::Blue);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let adventurer = scenario
            .add_creature_to_hand(P0, "Adventurer", 2, 2)
            .with_mana_cost(cost(0, vec![ManaCostShard::Blue, ManaCostShard::Blue]))
            .id();
        let mut state = scenario.build().state().clone();
        let mut back = BackFaceData {
            name: "Refusal".to_string(),
            mana_cost: cost(3, vec![ManaCostShard::Blue]),
            layout_kind: Some(LayoutKind::Adventure),
            ..BackFaceData::default()
        };
        back.card_types.core_types.push(CoreType::Instant);
        back.card_types.subtypes.push("Adventure".to_string());
        back.abilities = counter_abilities;
        state.objects.get_mut(&adventurer).unwrap().back_face = Some(back);
        let offers = [offer_cast(&state, adventurer)];
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );

        let spell = create_object(
            &mut state,
            CardId(77),
            OPPONENT,
            "Their Spell".to_string(),
            Zone::Stack,
        );
        state
            .stack
            .push_back(engine::types::game_state::StackEntry {
                id: spell,
                source_id: spell,
                controller: OPPONENT,
                kind: engine::types::game_state::StackEntryKind::Spell {
                    ability: None,
                    card_id: CardId(77),
                    casting_variant: Default::default(),
                    actual_mana_spent: 0,
                },
            });
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 601.2f: two {2}{U} sorceries on a Swamp and two Islands. A {1}
    /// instant-and-sorcery reducer makes each cost {1}{U}, so together they
    /// cost 4: more than the lands make, within Dark Ritual's 5. Without the
    /// reducer they cost 6 and the ritual reaches neither pair.
    #[test]
    fn reduced_costs_decide_whether_the_ritual_funds_a_set() {
        let board = |reducer: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Blue);
            if reducer {
                scenario.add_creature_from_oracle(
                    P0,
                    "Reducer",
                    2,
                    2,
                    "Instant and sorcery spells you cast cost {1} less to cast.",
                );
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let sorceries = ["First Sorcery", "Second Sorcery"].map(|name| {
                scenario
                    .add_spell_to_hand_from_oracle(P0, name, false, "Draw a card.")
                    .with_mana_cost(cost(2, vec![ManaCostShard::Blue]))
                    .id()
            });
            let state = scenario.build().state().clone();
            let offers = sorceries.map(|spell| offer_cast(&state, spell));
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(true);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(false);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 601.2b + CR 715.3: a {W} creature with a {2}{W} Adventure on a Swamp
    /// and a Plains. The creature's cast is offered, but the Adventure is
    /// not payable without Dark Ritual, so the ritual is kept. With three
    /// Plains the Adventure and then the creature from exile (CR 715.3d) are
    /// payable, and with no Adventure there is nothing more to cast, so the
    /// ritual is rejected either way.
    #[test]
    fn unpayable_alternative_cast_keeps_the_ritual_beside_an_offered_normal_cast() {
        use engine::game::game_object::BackFaceData;

        let board = |plains: usize, with_adventure: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..plains {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let adventurer = scenario
                .add_creature_to_hand(P0, "Adventurer", 1, 2)
                .with_mana_cost(cost(0, vec![ManaCostShard::White]))
                .id();
            let mut state = scenario.build().state().clone();
            if with_adventure {
                let mut back = BackFaceData {
                    name: "Chop".to_string(),
                    mana_cost: cost(2, vec![ManaCostShard::White]),
                    layout_kind: Some(LayoutKind::Adventure),
                    ..BackFaceData::default()
                };
                back.card_types.core_types.push(CoreType::Sorcery);
                back.card_types.subtypes.push("Adventure".to_string());
                back.abilities.push(AbilityDefinition::new(
                    AbilityKind::Spell,
                    Effect::DealDamage {
                        amount: QuantityExpr::Fixed { value: 4 },
                        target: TargetFilter::Any,
                        damage_source: None,
                        excess: None,
                    },
                ));
                state.objects.get_mut(&adventurer).unwrap().back_face = Some(back);
            }
            let offers = [offer_cast(&state, adventurer)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(1, true);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        // Both halves are payable now; then there is no alternative cast.
        for (plains, with_adventure) in [(3, true), (1, false)] {
            let (state, ritual, offers) = board(plains, with_adventure);
            assert_rejected(
                verdict_offering(&state, ritual, &offers),
                "ritual_sink_unneeded",
            );
        }
    }

    /// CR 106.4 + CR 601.2h: three {R}{R} spells on two Mountains and two
    /// Islands. Any two fit the four lands by count, but the lands pay only
    /// one of them. Pyretic Ritual turns a Mountain and an Island into
    /// {R}{R}{R} and pays two, so it is kept although the three spells together
    /// cost more than it reaches. Four Mountains pay two without it.
    #[test]
    fn ritual_that_fixes_colours_for_an_affordable_pair_is_kept() {
        const PYRETIC_RITUAL_TEXT: &str = "Add {R}{R}{R}.";
        let board = |second_colour: ManaColor| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for colour in [ManaColor::Red, ManaColor::Red, second_colour, second_colour] {
                scenario.add_basic_land(P0, colour);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, PYRETIC_RITUAL_TEXT)
                .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                .id();
            let spells = ["First Follow Up", "Second Follow Up", "Third Follow Up"].map(|name| {
                scenario
                    .add_creature_to_hand(P0, name, 2, 2)
                    .with_mana_cost(cost(0, vec![ManaCostShard::Red, ManaCostShard::Red]))
                    .id()
            });
            let state = scenario.build().state().clone();
            let offers = spells.map(|spell| offer_cast(&state, spell));
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(ManaColor::Blue);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(ManaColor::Red);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// The set search keeps the ritual when it runs out of probes before it
    /// finishes. On two Mountains and two Islands, four `{U}{U}` creatures
    /// and two `{R}{R}` creatures: only the two `{R}{R}` creatures together
    /// need Pyretic Ritual, but that pair comes last, after the pairs that
    /// use up the 16 probes, so the ritual is kept. With three `{U}{U}`
    /// creatures and one `{R}{R}` creature every pair is probed and none
    /// needs it, so it is rejected.
    #[test]
    fn an_unfinished_set_search_keeps_the_ritual() {
        const PYRETIC_RITUAL_TEXT: &str = "Add {R}{R}{R}.";
        let board = |blue: usize, red: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for colour in [
                ManaColor::Red,
                ManaColor::Red,
                ManaColor::Blue,
                ManaColor::Blue,
            ] {
                scenario.add_basic_land(P0, colour);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, PYRETIC_RITUAL_TEXT)
                .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                .id();
            let mut spells = Vec::new();
            for (index, shard) in std::iter::repeat_n(ManaCostShard::Blue, blue)
                .chain(std::iter::repeat_n(ManaCostShard::Red, red))
                .enumerate()
            {
                spells.push(
                    scenario
                        .add_creature_to_hand(P0, &format!("Follow Up {index}"), 2, 2)
                        .with_mana_cost(cost(0, vec![shard, shard]))
                        .id(),
                );
            }
            let state = scenario.build().state().clone();
            let offers: Vec<GameAction> = spells
                .iter()
                .map(|&spell| offer_cast(&state, spell))
                .collect();
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(board(4, 2), "ritual_sink_present");
        assert_rejected(board(3, 1), "ritual_sink_unneeded");
    }

    /// Two four-drops on four lands: either is castable now, and the ritual's
    /// net two mana does not reach both, so it buys nothing.
    #[test]
    fn ritual_that_funds_no_extra_spell_is_rejected() {
        let mut state = GameState::new_two_player(42);
        own_main_phase(&mut state);
        for card in 90..94 {
            untapped_land(&mut state, CardId(card));
        }
        let ritual = dark_ritual(&mut state);
        let first = hand_card(&mut state, CardId(2), CoreType::Creature, 4);
        let second = hand_card(&mut state, CardId(3), CoreType::Creature, 4);
        let offers = [offer_cast(&state, first), offer_cast(&state, second)];
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// An {X} counterspell with nothing to counter is no open-ended sink.
    #[test]
    fn idle_x_counterspell_does_not_keep_the_ritual() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::End);
        scenario.add_basic_land(P0, ManaColor::Black);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "X Counter",
                true,
                "Counter target spell with mana value X.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::X],
                generic: 0,
            });
        let mut state = scenario.build().state().clone();
        state.active_player = OPPONENT;
        state.priority_player = AI;
        assert_rejected(
            verdict_offering(&state, ritual, &[]),
            "ritual_sink_unneeded",
        );
    }

    /// Repeating an activation adds up for counters, damage, regeneration
    /// shields, discard and removal outlets, not for an equip, a land becoming a
    /// creature, or a permanent moving itself.
    #[test]
    fn only_activations_whose_effect_adds_up_are_open_ended() {
        let first_non_mana = |state: &GameState, id: ObjectId| {
            state.objects[&id]
                .abilities
                .iter()
                .find(|ability| ability.kind == AbilityKind::Activated && !is_mana_ability(ability))
                .cloned()
                .expect("a non-mana activated ability")
        };
        let mut scenario = GameScenario::new();
        let blade = scenario
            .add_artifact_from_oracle(P0, "Blade", "Equipped creature gets +1/+1.\nEquip {1}")
            .id();
        let land = scenario
            .add_land_from_oracle(
                P0,
                "Faerie Land",
                "{T}: Add {U}.\n{1}{U}: This land becomes a 1/1 blue Faerie creature with flying until end of turn. It's still a land.",
            )
            .id();
        let grower = scenario
            .add_creature_from_oracle(
                P0,
                "Grower",
                1,
                1,
                "{1}: Put a +1/+1 counter on this creature.",
            )
            .id();
        let pinger = scenario
            .add_creature_from_oracle(
                P0,
                "Pinger",
                1,
                1,
                "{2}: This creature deals 1 damage to any target.",
            )
            .id();
        let regenerator = scenario
            .add_creature_from_oracle(P0, "Regenerator", 1, 1, "{B}: Regenerate this creature.")
            .id();
        let bouncer = scenario
            .add_creature_from_oracle(
                P0,
                "Bouncer",
                1,
                1,
                "{3}: Return target creature to its owner's hand.",
            )
            .id();
        let self_bouncer = scenario
            .add_creature_from_oracle(
                P0,
                "Self Bouncer",
                1,
                1,
                "{2}: Return this creature to its owner's hand.",
            )
            .id();
        let discarder = scenario
            .add_creature_from_oracle(P0, "Discarder", 1, 1, "{2}: Target player discards a card.")
            .id();
        let destroyer = scenario
            .add_creature_from_oracle(P0, "Destroyer", 1, 1, "{4}: Destroy target creature.")
            .id();
        let state = scenario.build().state().clone();
        for id in [blade, land, self_bouncer] {
            assert!(
                !activation_scales_with_mana(&first_non_mana(&state, id)),
                "{} is had once",
                state.objects[&id].name
            );
        }
        for id in [grower, pinger, regenerator, bouncer, discarder, destroyer] {
            assert!(
                activation_scales_with_mana(&first_non_mana(&state, id)),
                "{} adds up",
                state.objects[&id].name
            );
        }
    }

    /// End to end through the engine's own offers: Dark Ritual on two Swamps
    /// into a {1}{B} creature the Swamps already cast is vetoed; into a
    /// {2}{B}{B} creature they cannot, it is kept.
    #[test]
    fn ritual_into_an_already_castable_creature_is_dropped_from_the_scored_pool() {
        let config = AiConfig::default();
        let casts = |state: &GameState, spell: ObjectId| {
            crate::search::score_candidates(state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                        && score.is_finite()
                })
        };
        let dark_ritual_cost = cost(0, vec![ManaCostShard::Black]);
        let (state, ritual) = producer_board(
            2,
            "Dark Ritual",
            DARK_RITUAL_TEXT,
            dark_ritual_cost.clone(),
            cost(1, vec![ManaCostShard::Black]),
        );
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == ritual
                )),
            "reach guard: the engine issues the Dark Ritual cast"
        );
        assert!(!casts(&state, ritual), "the spare ritual is vetoed");
        let (state, ritual) = producer_board(
            2,
            "Dark Ritual",
            DARK_RITUAL_TEXT,
            dark_ritual_cost,
            cost(2, vec![ManaCostShard::Black; 2]),
        );
        assert!(casts(&state, ritual), "the ritual into a four-drop is kept");
    }

    /// CR 601.2b + CR 715.3: two {W} creatures with {2}{W} Adventures on two
    /// Swamps and two Plains. Each card is payable now at either price, but
    /// both Adventures together cost six, which only Dark Ritual makes, so it
    /// is kept. Cast as an Adventure and then as a creature (CR 715.3d), both
    /// cards cost eight. Dark Ritual leaves a Swamp spare, so the set check
    /// counts mana alone: on six Swamps and two Plains the lands make the
    /// eight, so it is rejected, while on four Swamps and two Plains eight is
    /// beyond the lands and the ritual is kept, though neither pays the four
    /// white that both cards' casts need.
    #[test]
    fn payable_alternative_casts_count_toward_a_set_the_ritual_funds() {
        let board = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let adventurers = ["First Adventurer", "Second Adventurer"].map(|name| {
                scenario
                    .add_creature_to_hand(P0, name, 1, 1)
                    .with_mana_cost(cost(0, vec![ManaCostShard::White]))
                    .id()
            });
            let mut state = scenario.build().state().clone();
            for adventurer in adventurers {
                give_adventure(
                    &mut state,
                    adventurer,
                    cost(2, vec![ManaCostShard::White]),
                    CoreType::Sorcery,
                );
            }
            let offers = adventurers.map(|adventurer| offer_cast(&state, adventurer));
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(2);
        assert!(
            can_pay_cost_after_auto_tap(
                &state,
                P0,
                offers_object(&offers),
                &cost(2, vec![ManaCostShard::White])
            ),
            "reach guard: each Adventure is payable now"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(4);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = board(6);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 106.4: a sorcery ritual that sacrifices a creature for {R}{R}{R},
    /// cast on one Mountain in the AI's precombat main phase, makes mana that
    /// empties before combat, so a {2}{R} pump bought with it is cast now. It
    /// is kept while a creature that can attack survives the sacrifice. It is
    /// rejected when the only attacker would be sacrificed, when no creature
    /// can attack, and when the ritual is an instant that could wait for the
    /// attack.
    #[test]
    fn sorcery_ritual_keeps_a_combat_trick_for_an_attack_to_come() {
        const OFFERING_TEXT: &str =
            "As an additional cost to cast this spell, sacrifice a creature.\nAdd {R}{R}{R}.";
        let board = |instant: bool, attacker_ready: bool, fodder: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Red);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Offering", instant, OFFERING_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Pump",
                    true,
                    "Target creature gets +3/+0 until end of turn.",
                )
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]));
            let attacker = scenario.add_creature(P0, "Attacker", 2, 2).id();
            let fodder = fodder.then(|| scenario.add_creature(P0, "Fodder", 1, 1).id());
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&attacker).unwrap().summoning_sick = !attacker_ready;
            // The fodder came under the AI's control this turn: it cannot attack.
            if let Some(fodder) = fodder {
                state.objects.get_mut(&fodder).unwrap().summoning_sick = true;
            }
            (state, ritual)
        };
        let (state, ritual) = board(false, true, true);
        assert!(
            matches!(
                &state.objects[&ritual].additional_cost,
                Some(AdditionalCost::Required(AbilityCost::Sacrifice(_)))
            ),
            "reach guard: the sacrifice parses as an additional cost"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
        for (instant, attacker_ready, fodder) in [
            (false, true, false),
            (false, false, true),
            (true, true, true),
        ] {
            let (state, ritual) = board(instant, attacker_ready, fodder);
            assert_rejected(
                verdict_offering(&state, ritual, &[]),
                "ritual_sink_unneeded",
            );
        }
    }

    /// The scan gate follows the card-local class check at once. A sorcery
    /// ritual in the AI's precombat main phase walks the board for attackers
    /// only when a spell sink is judged at instant speed, and not at all with
    /// more than [`MAX_BATTLEFIELD_SCAN`] creatures that can attack or out of
    /// time: then it is unassessed. Rain of Filth with more lands than that
    /// is unassessed without counting them.
    #[test]
    fn the_scan_gate_comes_before_any_board_walk() {
        let walks = || BOARD_WALKS.with(std::cell::Cell::get);
        let walked = |verdict: &dyn Fn() -> PolicyVerdict| {
            let before = walks();
            let verdict = verdict();
            (verdict, walks() - before)
        };
        let board = |creatures: usize, pump: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Red);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Offering", false, "Add {R}{R}{R}.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Pump",
                    pump,
                    "Target creature gets +3/+0 until end of turn.",
                )
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]));
            let attackers: Vec<ObjectId> = (0..creatures)
                .map(|_| scenario.add_creature(P0, "Attacker", 2, 2).id())
                .collect();
            let mut state = scenario.build().state().clone();
            for attacker in attackers {
                state.objects.get_mut(&attacker).unwrap().summoning_sick = false;
            }
            (state, ritual)
        };
        let (state, ritual) = board(1, true);
        let (verdict, count) = walked(&|| verdict_offering(&state, ritual, &[]));
        assert_neutral(verdict, "ritual_sink_present");
        assert_eq!(count, 1, "reach guard: an instant pump walks for attackers");
        let (state, ritual) = board(1, false);
        let (_, count) = walked(&|| verdict_offering(&state, ritual, &[]));
        assert_eq!(count, 0, "a sorcery sink judges no combat window");
        let (state, ritual) = board(MAX_BATTLEFIELD_SCAN + 1, true);
        let (verdict, count) = walked(&|| verdict_offering(&state, ritual, &[]));
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(count, 0, "a board too large to scan is not walked");
        let (state, ritual) = board(1, true);
        let config = AiConfig::default();
        let mut context = AiContext::empty(&config.weights);
        context.deadline = engine::util::Deadline::after(0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        let (verdict, count) = walked(&|| verdict_offering_in(&state, ritual, &[], &context));
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(count, 0, "a verdict out of time does not walk the board");

        let (state, rain) = rain_board(1, 3);
        let (verdict, count) = walked(&|| verdict_of(&state, rain));
        assert_rejected(verdict, "ritual_no_sink");
        assert_eq!(count, 1, "reach guard: the grant counts its lands");
        let (state, rain) = rain_board(MAX_BATTLEFIELD_SCAN + 1, 3);
        let (verdict, count) = walked(&|| verdict_of(&state, rain));
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(count, 0, "more lands than the scan takes are not counted");
    }

    /// CR 704.5g: a {3}{G} instant giving +7/+7, cast on a Swamp and a Forest
    /// in the AI's main phase, saves its 2/2 from an opponent's 3 damage on
    /// the stack, aimed at it or at every creature, so Dark Ritual is kept.
    /// With nothing on the stack, with a draw spell there, or with a pump that
    /// adds only power, the pump answers nothing and the ritual is rejected.
    #[test]
    fn a_pump_that_saves_a_creature_from_damage_on_the_stack_keeps_the_ritual() {
        use engine::types::ability::{ResolvedAbility, TargetRef, TypedFilter};
        use engine::types::game_state::{StackEntry, StackEntryKind};

        enum Pending {
            Nothing,
            Bolt,
            Sweep,
            Draw,
        }
        let board = |pump_text: &str, pending: Pending| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Green);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Pump", true, pump_text)
                .with_mana_cost(cost(3, vec![ManaCostShard::Green]));
            let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
            let mut state = scenario.build().state().clone();
            let three = QuantityExpr::Fixed { value: 3 };
            let (effect, targets) = match pending {
                Pending::Nothing => return (state, ritual),
                Pending::Bolt => (
                    Effect::DealDamage {
                        amount: three,
                        target: TargetFilter::Any,
                        damage_source: None,
                        excess: None,
                    },
                    vec![TargetRef::Object(bear)],
                ),
                Pending::Sweep => (
                    Effect::DamageAll {
                        amount: three,
                        target: TargetFilter::Typed(TypedFilter::creature()),
                        player_filter: None,
                        damage_source: None,
                    },
                    Vec::new(),
                ),
                Pending::Draw => (
                    Effect::Draw {
                        count: QuantityExpr::Fixed { value: 2 },
                        target: TargetFilter::Controller,
                    },
                    Vec::new(),
                ),
            };
            let spell = create_object(
                &mut state,
                CardId(77),
                OPPONENT,
                "Their Spell".to_string(),
                Zone::Stack,
            );
            state.stack.push_back(StackEntry {
                id: spell,
                source_id: spell,
                controller: OPPONENT,
                kind: StackEntryKind::Spell {
                    ability: Some(Box::new(ResolvedAbility::new(
                        effect, targets, spell, OPPONENT,
                    ))),
                    card_id: CardId(77),
                    casting_variant: Default::default(),
                    actual_mana_spent: 0,
                },
            });
            (state, ritual)
        };
        const BIG_PUMP: &str = "Target creature gets +7/+7 until end of turn.";
        for pending in [Pending::Bolt, Pending::Sweep] {
            let (state, ritual) = board(BIG_PUMP, pending);
            assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
        }
        for (pump_text, pending) in [
            (BIG_PUMP, Pending::Nothing),
            (BIG_PUMP, Pending::Draw),
            (
                "Target creature gets +7/+0 until end of turn.",
                Pending::Bolt,
            ),
        ] {
            let (state, ritual) = board(pump_text, pending);
            assert_rejected(
                verdict_offering(&state, ritual, &[]),
                "ritual_sink_unneeded",
            );
        }
    }

    /// CR 601.2c: before combat a trick needs a legal target among the
    /// creatures that will attack. With a sorcery ritual that sacrifices a
    /// creature for {R}{R}{R}, an expendable creature and an attack-ready one
    /// in the AI's precombat main phase, a {2}{R} pump for "target attacking
    /// creature" has no target yet, so the ritual is rejected. A pump for
    /// "target creature", or one for every creature the AI controls, keeps it.
    #[test]
    fn a_precombat_trick_needs_a_target_among_the_attackers_to_come() {
        const OFFERING_TEXT: &str =
            "As an additional cost to cast this spell, sacrifice a creature.\nAdd {R}{R}{R}.";
        let board = |pump_text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Red);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Offering", false, OFFERING_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Pump", true, pump_text)
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]));
            scenario.add_creature(P0, "Attacker", 2, 2);
            let fodder = scenario.add_creature(P0, "Fodder", 1, 1).id();
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&fodder).unwrap().summoning_sick = true;
            (state, ritual)
        };
        let (state, ritual) = board("Target attacking creature gets +3/+0 until end of turn.");
        assert_rejected(
            verdict_offering(&state, ritual, &[]),
            "ritual_sink_unneeded",
        );
        for pump_text in [
            "Target creature gets +3/+0 until end of turn.",
            "Creatures you control get +2/+0 until end of turn.",
        ] {
            let (state, ritual) = board(pump_text);
            assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
        }
    }

    /// Two lands that each tap for {C}{C} beside two Swamps make six mana from
    /// four sources. Two {2}{B} creatures cost six together: more than the
    /// four sources by count, but the lands pay both, so Dark Ritual is
    /// rejected. Four lands that tap for one make four, and the pair needs
    /// the ritual.
    #[test]
    fn a_set_the_sources_already_pay_does_not_keep_the_ritual() {
        let board = |land_text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Black);
            for name in ["First Waste", "Second Waste"] {
                scenario.add_land_from_oracle(P0, name, land_text);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let creatures = ["First Follow Up", "Second Follow Up"].map(|name| {
                scenario
                    .add_creature_to_hand(P0, name, 2, 2)
                    .with_mana_cost(cost(2, vec![ManaCostShard::Black]))
                    .id()
            });
            let state = scenario.build().state().clone();
            let offers = creatures.map(|creature| offer_cast(&state, creature));
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board("{T}: Add {C}{C}.");
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
        let (state, ritual, offers) = board("{T}: Add {C}.");
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 601.2h: an {R} instant with kicker {G} beside a {G} instant on three
    /// Mountains, a Forest, and a Swamp. Kicked beside the other they need
    /// {G}{G}, which the one Forest does not make and Dark Ritual's {B}{B}{B}
    /// does not add, so the ritual is rejected; so it is without the Swamp
    /// that pays for it. A ritual that adds {G} pays the pair, and is kept.
    #[test]
    fn a_colour_failure_keeps_only_a_ritual_whose_output_pays_it() {
        let board = |swamp: bool, ritual_text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for colour in [
                ManaColor::Red,
                ManaColor::Red,
                ManaColor::Red,
                ManaColor::Green,
            ] {
                scenario.add_basic_land(P0, colour);
            }
            if swamp {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Ritual", true, ritual_text)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let burst = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Burst",
                    true,
                    "Kicker {G}\nBurst deals 2 damage to any target.",
                )
                .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                .id();
            let zap = scenario
                .add_spell_to_hand_from_oracle(P0, "Zap", true, "Zap deals 2 damage to any target.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Green]))
                .id();
            let state = scenario.build().state().clone();
            let offers = [offer_cast(&state, burst), offer_cast(&state, zap)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(true, DARK_RITUAL_TEXT);
        assert!(
            matches!(
                state.objects[&offers_object(&offers)].additional_cost,
                Some(AdditionalCost::Kicker { .. })
            ),
            "reach guard: the kicker parses"
        );
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
        let (state, ritual, offers) = board(false, DARK_RITUAL_TEXT);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
        let (state, ritual, offers) = board(true, "Add {G}.");
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 709.3b + CR 601.2b: a split card of two instants, whose `{1}{G/U}`
    /// counterspell half has nothing to counter on an empty stack and whose
    /// `{1}{G/U}{G/U}` half copies a creature, beside a `{2}` creature. On two Swamps, a
    /// Forest and an Island the live half and the creature cost 5, more than
    /// the lands make, so Dark Ritual is kept. Two more Swamps pay both, and a
    /// card with two idle counterspell halves is no sink.
    #[test]
    fn a_live_split_half_keeps_the_ritual_beside_an_idle_one() {
        use engine::game::game_object::BackFaceData;
        use engine::types::card::LayoutKind;

        let face_abilities = |text: &str| {
            let mut scenario = GameScenario::new();
            let id = scenario
                .add_spell_to_hand_from_oracle(P0, "Face", false, text)
                .id();
            scenario.build().state().objects[&id].abilities.to_vec()
        };
        const COUNTER: &str = "Counter target spell.";
        let board = |swamps: usize, back_text: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            scenario.add_basic_land(P0, ManaColor::Green);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_creature(P0, "Bear", 2, 2);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let split = scenario
                .add_spell_to_hand_from_oracle(P0, "Split Card", true, COUNTER)
                .with_mana_cost(cost(1, vec![ManaCostShard::GreenBlue]))
                .id();
            let two_drop = scenario
                .add_creature_to_hand(P0, "Two Drop", 2, 2)
                .with_mana_cost(cost(2, vec![]))
                .id();
            let mut state = scenario.build().state().clone();
            let mut back = BackFaceData {
                name: "Back Half".to_string(),
                mana_cost: cost(1, vec![ManaCostShard::GreenBlue, ManaCostShard::GreenBlue]),
                layout_kind: Some(LayoutKind::Split),
                ..BackFaceData::default()
            };
            back.card_types.core_types.push(CoreType::Instant);
            back.abilities = face_abilities(back_text);
            state.objects.get_mut(&split).unwrap().back_face = Some(back);
            let offers = [offer_cast(&state, split), offer_cast(&state, two_drop)];
            (state, ritual, split, offers)
        };
        const COPY: &str = "Create a token that's a copy of target creature you control.";
        let (state, ritual, split, offers) = board(2, COPY);
        assert!(
            !display_alternative_spell_casts(&state, P0, split).is_empty(),
            "guard: the engine lists the back half"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, _, offers) = board(4, COPY);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
        let (state, ritual, _, offers) = board(2, COUNTER);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// Opposing permanents and an optional `{2}` creature beside Dark Ritual
    /// and a `{1}{B}` removal spell (`removal_text`) on `swamps` Swamps, with
    /// the engine offering every card.
    fn ward_board(
        swamps: usize,
        removal_text: &str,
        opposing: impl FnOnce(&mut GameScenario),
        two_drop: bool,
    ) -> (GameState, ObjectId, Vec<GameAction>) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let removal = scenario
            .add_spell_to_hand_from_oracle(P0, "Removal", true, removal_text)
            .with_mana_cost(cost(1, vec![ManaCostShard::Black]))
            .id();
        let creature = two_drop.then(|| {
            scenario
                .add_creature_to_hand(P0, "Two Drop", 2, 2)
                .with_mana_cost(cost(2, vec![]))
                .id()
        });
        opposing(&mut scenario);
        let state = scenario.build().state().clone();
        let offers = std::iter::once(removal)
            .chain(creature)
            .map(|id| offer_cast(&state, id))
            .collect();
        (state, ritual, offers)
    }

    const DESTROY: &str = "Destroy target creature.";

    fn mana_ward(generic: u32) -> Keyword {
        Keyword::Ward(WardCost::Mana(cost(generic, vec![])))
    }

    /// CR 702.21a: a `{1}{B}` removal spell aimed at an opponent's creature
    /// with ward {2} costs `{3}{B}` in all. Two Swamps cast the spell but
    /// cannot pay the ward, so Dark Ritual is kept; four Swamps pay both. With
    /// no ward, ward on a permanent the spell cannot target, ward on the AI's
    /// own creature, ward {6} out of the ritual's reach, or a removal spell
    /// that can't be countered (CR 101.2), it is rejected.
    #[test]
    fn a_mana_ward_on_a_target_keeps_the_ritual_that_pays_it() {
        let warded_creature = |generic: u32| {
            move |scenario: &mut GameScenario| {
                scenario
                    .add_creature(P1, "Warded", 2, 2)
                    .with_keyword(mana_ward(generic));
            }
        };
        let verdict_with = |swamps: usize, opposing: &dyn Fn(&mut GameScenario)| {
            let (state, ritual, offers) = ward_board(swamps, DESTROY, opposing, false);
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict_with(2, &warded_creature(2)), "ritual_sink_present");
        assert_rejected(verdict_with(4, &warded_creature(2)), "ritual_sink_unneeded");
        assert_rejected(
            verdict_with(2, &|scenario: &mut GameScenario| {
                scenario.add_creature(P1, "Plain", 2, 2);
            }),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            verdict_with(2, &|scenario: &mut GameScenario| {
                scenario.add_creature(P1, "Plain", 2, 2);
                scenario
                    .add_artifact_from_oracle(P1, "Warded Relic", "")
                    .with_keyword(mana_ward(2));
            }),
            "ritual_sink_unneeded",
        );
        assert_rejected(verdict_with(2, &warded_creature(6)), "ritual_sink_unneeded");
        assert_rejected(
            verdict_with(2, &|scenario: &mut GameScenario| {
                scenario
                    .add_creature(P0, "Own Warded", 2, 2)
                    .with_keyword(mana_ward(2));
            }),
            "ritual_sink_unneeded",
        );
        let (state, ritual, offers) = ward_board(
            2,
            "This spell can't be countered.\nDestroy target creature.",
            warded_creature(2),
            false,
        );
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 602.2b + CR 601.2g: an artifact with "{T}: Add {R}." and "{1}{R},
    /// {T}: This artifact deals 1 damage to target creature." aimed at an
    /// opposing creature with ward {1} needs `{2}{R}` from other sources: the
    /// activation taps the artifact, so it cannot tap for that mana. A
    /// Mountain and a Swamp fall short, so Dark Ritual is kept; two Mountains
    /// and a Swamp pay it.
    #[test]
    fn a_warded_activation_is_not_paid_by_the_source_it_taps() {
        let board = |mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_basic_land(P0, ManaColor::Black);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let pinger = scenario
                .add_artifact_from_oracle(
                    P0,
                    "Pinger",
                    "{T}: Add {R}.\n{1}{R}, {T}: This artifact deals 1 damage to target creature.",
                )
                .id();
            scenario
                .add_creature(P1, "Warded", 2, 2)
                .with_keyword(mana_ward(1));
            let state = scenario.build().state().clone();
            let index = state.objects[&pinger]
                .abilities
                .iter()
                .position(|ability| {
                    collect_chain_effects(ability)
                        .iter()
                        .any(|effect| matches!(effect, Effect::DealDamage { .. }))
                })
                .expect("the damage ability");
            let offers = [offer_activation(pinger, index)];
            (state, ritual, offers)
        };
        let (state, ritual, offers) = board(1);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_activation",
        );
        let (state, ritual, offers) = board(2);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.34a + CR 601.2f: a `{2}{W}` sorcery with flashback `{1}{B}` in
    /// the graveyard is cast for `{1}{B}`. Beside a `{B}` sorcery in hand on
    /// one Swamp, Dark Ritual pays for both, so it is kept; three Swamps pay
    /// both without it. On one Swamp the flashback card alone keeps the
    /// ritual, and a graveyard sorcery with no flashback is no sink. A `{B}`
    /// sorcery with flashback `{4}{B}` is priced at `{4}{B}`, beyond the
    /// ritual's reach, not at its printed `{B}`.
    #[test]
    fn a_spell_castable_from_the_graveyard_is_a_sink() {
        use engine::game::casting::can_cast_object_now;
        use engine::types::keywords::FlashbackCost;

        let verdict_on =
            |swamps: usize, in_hand: bool, printed: ManaCost, flashback: Option<ManaCost>| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                for _ in 0..swamps {
                    scenario.add_basic_land(P0, ManaColor::Black);
                }
                let ritual = scenario
                    .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                    .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                    .id();
                let mut spells = Vec::new();
                if in_hand {
                    spells.push(
                        scenario
                            .add_spell_to_hand_from_oracle(P0, "Hand Spell", false, "Draw a card.")
                            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                            .id(),
                    );
                }
                let mut graveyard = scenario.add_spell_to_graveyard(P0, "Graveyard Spell", false);
                graveyard
                    .with_ability(Effect::Draw {
                        count: QuantityExpr::Fixed { value: 2 },
                        target: TargetFilter::Controller,
                    })
                    .with_mana_cost(printed);
                if let Some(flashback) = flashback {
                    graveyard.with_keyword(Keyword::Flashback(FlashbackCost::Mana(flashback)));
                }
                spells.push(graveyard.id());
                let state = scenario.build().state().clone();
                let offers: Vec<GameAction> = spells
                    .into_iter()
                    .filter(|id| can_cast_object_now(&state, P0, *id))
                    .map(|id| offer_cast(&state, id))
                    .collect();
                verdict_offering(&state, ritual, &offers)
            };
        let printed = || cost(2, vec![ManaCostShard::White]);
        let flashback = || Some(cost(1, vec![ManaCostShard::Black]));
        assert_neutral(
            verdict_on(1, true, printed(), flashback()),
            "ritual_sink_present",
        );
        assert_rejected(
            verdict_on(3, true, printed(), flashback()),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            verdict_on(1, false, printed(), flashback()),
            "ritual_sink_present",
        );
        assert_rejected(verdict_on(1, true, printed(), None), "ritual_sink_unneeded");
        assert_rejected(
            verdict_on(
                1,
                true,
                cost(0, vec![ManaCostShard::Black]),
                Some(cost(4, vec![ManaCostShard::Black])),
            ),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.21a: the warded price joins a set. Four Swamps pay the `{1}{B}`
    /// removal spell with ward {2} on its own, but with a `{2}` creature it
    /// costs 6, more than the lands make and within Dark Ritual's reach, so
    /// the ritual is kept; six Swamps pay both.
    #[test]
    fn a_payable_ward_counts_toward_a_set_the_ritual_funds() {
        let warded = |scenario: &mut GameScenario| {
            scenario
                .add_creature(P1, "Warded", 2, 2)
                .with_keyword(mana_ward(2));
        };
        let (state, ritual, offers) = ward_board(4, DESTROY, warded, true);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
        let (state, ritual, offers) = ward_board(6, DESTROY, warded, true);
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// Dark Ritual and an artifact with `activation` on `swamps` Swamps at
    /// `life`, the engine offering the artifact's activation.
    fn repeat_board(swamps: usize, activation: &str, life: i32) -> PolicyVerdict {
        repeat_board_with(swamps, DARK_RITUAL_TEXT, activation, |state, _| {
            state.players[0].life = life;
        })
    }

    /// A `{B}` ritual with `ritual_text` and an artifact with `activation` on
    /// `swamps` Swamps, the state then adjusted by `adjust` (given the
    /// artifact), the engine offering the artifact's activation.
    fn repeat_board_with(
        swamps: usize,
        ritual_text: &str,
        activation: &str,
        adjust: impl FnOnce(&mut GameState, ObjectId),
    ) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        for _ in 0..3 {
            scenario.add_card_to_library_top(P0, "Filler");
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Ritual", true, ritual_text)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let artifact = scenario
            .add_artifact_from_oracle(P0, "Engine", activation)
            .id();
        let mut state = scenario.build().state().clone();
        adjust(&mut state, artifact);
        verdict_offering(&state, ritual, &[offer_activation(artifact, 0)])
    }

    /// CR 119.4 + CR 602.5b: "{B}, Pay 2 life: Draw a card." on one Swamp at
    /// 20 life is activated once without Dark Ritual and three times with
    /// it, so the ritual is kept. At 3 or 4 life the AI can pay once and keep
    /// some life; a cost that taps the artifact, or "activate only once
    /// each turn", allows one activation too; each rejects the ritual.
    #[test]
    fn an_activation_with_a_repeatable_life_cost_keeps_the_ritual() {
        const DRAW: &str = "{B}, Pay 2 life: Draw a card.";
        assert_neutral(repeat_board(1, DRAW, 20), "ritual_sink_activation");
        assert_rejected(repeat_board(1, DRAW, 3), "ritual_sink_unneeded");
        assert_rejected(repeat_board(1, DRAW, 4), "ritual_sink_unneeded");
        assert_rejected(
            repeat_board(1, "{B}, {T}, Pay 2 life: Draw a card.", 20),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            repeat_board(
                1,
                "{B}, Pay 2 life: Draw a card. Activate only once each turn.",
                20,
            ),
            "ritual_sink_unneeded",
        );
    }

    /// A repeatable activation keeps the ritual only when the ritual buys one
    /// more of it. A `{2}{B}` draw on one Swamp: none without Dark Ritual,
    /// one with it. A `{4}` draw on three Swamps: none without, one with; on
    /// four or five Swamps: one either way, so the ritual is rejected.
    #[test]
    fn a_repeatable_activation_keeps_the_ritual_only_for_one_more_activation() {
        assert_neutral(
            repeat_board(1, "{2}{B}: Draw a card.", 20),
            "ritual_sink_activation",
        );
        const FOUR: &str = "{4}: Draw a card.";
        assert_neutral(repeat_board(3, FOUR, 20), "ritual_sink_activation");
        assert_rejected(repeat_board(4, FOUR, 20), "ritual_sink_unneeded");
        assert_rejected(repeat_board(5, FOUR, 20), "ritual_sink_unneeded");
    }

    /// CR 602.5b: "Activate no more than twice each turn" caps a `{2}` draw
    /// at the uses left this turn. On three Swamps it is activated once
    /// without Dark Ritual and twice with it, so with no use recorded the
    /// ritual is kept; with one use recorded only one is left, so it is
    /// rejected.
    #[test]
    fn a_turn_limit_counts_the_activations_already_used() {
        let with_uses = |used: u32| {
            repeat_board_with(
                3,
                DARK_RITUAL_TEXT,
                "{2}: Draw a card. Activate no more than twice each turn.",
                |state, artifact| {
                    if used > 0 {
                        let key = ability_usage_key(state, artifact, 0).expect("usage key");
                        state.activated_abilities_this_turn.insert(key, used);
                    }
                },
            )
        };
        assert_neutral(with_uses(0), "ritual_sink_activation");
        assert_rejected(with_uses(1), "ritual_sink_unneeded");
    }

    /// CR 107.14 + CR 701.17a + CR 122.1: a non-mana cost paid from energy, by
    /// milling, or with counters on the source allows as many activations as
    /// it can be paid. A `{2}` draw on three Swamps is activated once without
    /// Dark Ritual and twice with it, so the ritual is kept when that cost can
    /// be paid twice and rejected when only once.
    #[test]
    fn a_non_mana_cost_allows_as_many_activations_as_it_can_pay() {
        let verdict = |activation: &str, adjust: &dyn Fn(&mut GameState, ObjectId)| {
            repeat_board_with(3, DARK_RITUAL_TEXT, activation, |state, artifact| {
                adjust(state, artifact)
            })
        };
        const ENERGY: &str = "{2}, Pay {E}: Draw a card.";
        let energy = |amount: u32| {
            move |state: &mut GameState, _: ObjectId| {
                state.players[0].energy = amount;
            }
        };
        assert_neutral(verdict(ENERGY, &energy(2)), "ritual_sink_activation");
        assert_rejected(verdict(ENERGY, &energy(1)), "ritual_sink_unneeded");

        // The board's library holds three cards: one payment of two, not two.
        const MILL_ONE: &str = "{2}, Mill a card: Draw a card.";
        const MILL_TWO: &str = "{2}, Mill two cards: Draw a card.";
        let untouched = |_: &mut GameState, _: ObjectId| {};
        assert_neutral(verdict(MILL_ONE, &untouched), "ritual_sink_activation");
        assert_rejected(verdict(MILL_TWO, &untouched), "ritual_sink_unneeded");

        const COUNTER: &str = "{2}, Remove a charge counter from this artifact: Draw a card.";
        let charged = |amount: u32| {
            move |state: &mut GameState, artifact: ObjectId| {
                state
                    .objects
                    .get_mut(&artifact)
                    .expect("artifact")
                    .counters
                    .insert(
                        engine::types::counter::CounterType::Generic("charge".to_string()),
                        amount,
                    );
            }
        };
        assert_neutral(verdict(COUNTER, &charged(2)), "ritual_sink_activation");
        assert_rejected(verdict(COUNTER, &charged(1)), "ritual_sink_unneeded");
    }

    /// CR 106.4 + CR 601.2h: with its one Swamp spent on a ritual that adds
    /// {R}{R}{B}, that output is all the mana left, so a repeated activation
    /// is counted only as often as its colours allow. A `{B}` draw is then
    /// activated once either way (the Swamp pays one without the ritual), so
    /// the ritual is rejected; an `{R}` draw is activated twice with it and
    /// never without, so it is kept.
    #[test]
    fn a_repeated_activation_counts_only_what_the_rituals_colours_pay() {
        const RED_RITUAL: &str = "Add {R}{R}{B}.";
        let verdict = |activation: &str| repeat_board_with(1, RED_RITUAL, activation, |_, _| {});
        assert_rejected(verdict("{B}: Draw a card."), "ritual_sink_unneeded");
        assert_neutral(verdict("{R}: Draw a card."), "ritual_sink_activation");
    }

    /// CR 602.5b + CR 601.2h: a repeatable activation is priced in a set at
    /// each number of activations too. On six Swamps a `{3}` draw is
    /// activated twice either way and a `{2}` sorcery is castable on its own,
    /// but two draws and the sorcery cost eight, which only Dark Ritual's
    /// mana reaches, so it is kept. "Activate no more than twice each turn"
    /// caps the set at eight: kept on six Swamps, rejected on eight, which
    /// pay it all. Uncapped on eight Swamps the ritual buys a third draw on
    /// its own.
    #[test]
    fn a_repeated_activation_and_a_spell_need_the_ritual_as_a_set() {
        let verdict = |swamps: usize, activation: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let artifact = scenario
                .add_artifact_from_oracle(P0, "Engine", activation)
                .id();
            let sorcery = scenario
                .add_spell_to_hand(P0, "Study", false)
                .with_ability(Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                })
                .with_mana_cost(cost(2, Vec::new()))
                .id();
            let state = scenario.build().state().clone();
            let offers = [offer_activation(artifact, 0), offer_cast(&state, sorcery)];
            verdict_offering(&state, ritual, &offers)
        };
        const DRAW: &str = "{3}: Draw a card.";
        const TWICE: &str = "{3}: Draw a card. Activate no more than twice each turn.";
        assert_neutral(verdict(6, DRAW), "ritual_sink_present");
        assert_neutral(verdict(6, TWICE), "ritual_sink_present");
        assert_rejected(verdict(8, TWICE), "ritual_sink_unneeded");
        assert_neutral(verdict(8, DRAW), "ritual_sink_activation");
    }

    /// The engine's offer of `card`'s ability that functions from its hand
    /// (cycling, CR 702.29a), if it has one.
    fn hand_activation_offer(state: &GameState, card: ObjectId) -> Option<GameAction> {
        activated_ability_definitions(state, card)
            .into_iter()
            .find(|(_, ability)| ability.activation_zone == Some(Zone::Hand))
            .map(|(index, _)| offer_activation(card, index))
    }

    /// Dark Ritual on `swamps` Swamps beside the cards `stage` adds, the
    /// engine offering, when `offered`, their casts and activations.
    fn off_battlefield_board(
        swamps: usize,
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
        offered: bool,
    ) -> PolicyVerdict {
        let (state, ritual, cards) = off_battlefield_state(swamps, stage);
        let offers = if offered {
            off_battlefield_offers(&state, &cards)
        } else {
            Vec::new()
        };
        verdict_offering(&state, ritual, &offers)
    }

    /// Dark Ritual on `swamps` Swamps beside the cards `stage` adds: the
    /// state, the ritual, and those cards.
    fn off_battlefield_state(
        swamps: usize,
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> (GameState, ObjectId, Vec<ObjectId>) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let cards = stage(&mut scenario);
        let state = scenario.build().state().clone();
        (state, ritual, cards)
    }

    /// The engine's offers of `cards`: a hand card's cast unless it is a
    /// land, its hand activation, and a graveyard card's first ability.
    fn off_battlefield_offers(state: &GameState, cards: &[ObjectId]) -> Vec<GameAction> {
        let mut offers = Vec::new();
        for &card in cards {
            let obj = &state.objects[&card];
            if obj.zone == Zone::Hand && !obj.card_types.core_types.contains(&CoreType::Land) {
                offers.push(offer_cast(state, card));
            }
            offers.extend(hand_activation_offer(state, card));
            if obj.zone == Zone::Graveyard {
                offers.push(offer_activation(card, 0));
            }
        }
        offers
    }

    /// CR 702.29a: cycling is an activated ability of a card in hand, so a
    /// land with "Cycling {B}" is a sink like a spell. Beside a `{B}`
    /// sorcery on one Swamp, Dark Ritual pays for both, so it is kept; two
    /// Swamps pay both, and a land without cycling is no sink, so either
    /// rejects it.
    #[test]
    fn a_cycling_land_in_hand_is_a_sink() {
        let verdict = |swamps: usize, cycling: bool| {
            off_battlefield_board(
                swamps,
                |scenario| {
                    let sorcery = scenario
                        .add_spell_to_hand(P0, "Study", false)
                        .with_ability(Effect::Draw {
                            count: QuantityExpr::Fixed { value: 1 },
                            target: TargetFilter::Controller,
                        })
                        .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                        .id();
                    let mut land = scenario.add_land_to_hand(P0, "Moor");
                    if cycling {
                        land.from_oracle_text("Cycling {B}");
                    }
                    vec![sorcery, land.id()]
                },
                true,
            )
        };
        assert_neutral(verdict(1, true), "ritual_sink_present");
        assert_rejected(verdict(2, true), "ritual_sink_unneeded");
        assert_rejected(verdict(1, false), "ritual_sink_unneeded");
    }

    /// CR 702.29a: a lone card with "Cycling {2}{B}" on one Swamp is cycled
    /// only with Dark Ritual's mana, so the ritual is kept; on three Swamps
    /// it is cycled without it, so the ritual is rejected.
    #[test]
    fn a_cycling_cost_only_the_ritual_pays_keeps_it() {
        let verdict = |swamps: usize| {
            off_battlefield_board(
                swamps,
                |scenario| {
                    let mut land = scenario.add_land_to_hand(P0, "Moor");
                    land.from_oracle_text("Cycling {2}{B}");
                    vec![land.id()]
                },
                swamps >= 3,
            )
        };
        assert_neutral(verdict(1), "ritual_sink_activation");
        assert_rejected(verdict(3), "ritual_sink_unneeded");
    }

    /// CR 113.6: an activated ability with no zone named functions only on
    /// the battlefield, so a land in hand with "{2}{B}: You gain 1 life." is
    /// no sink.
    #[test]
    fn a_battlefield_ability_of_a_card_in_hand_is_no_sink() {
        let verdict = off_battlefield_board(
            1,
            |scenario| {
                let mut land = scenario.add_land_to_hand(P0, "Mine");
                land.from_oracle_text("{2}{B}: You gain 1 life.");
                vec![land.id()]
            },
            false,
        );
        assert_rejected(verdict, "ritual_no_sink");
    }

    /// CR 601.2a + CR 702.29a: a `{B}` sorcery with "Cycling {B}" is cast or
    /// cycled, never both, so on one Swamp it is one sink at either price,
    /// not a set of two, and Dark Ritual is rejected.
    #[test]
    fn a_card_cast_or_cycled_is_one_sink() {
        let (state, ritual, cards) = off_battlefield_state(1, |scenario| {
            let card = scenario
                .add_spell_to_hand_from_oracle(P0, "Study", false, "Draw a card.\nCycling {B}")
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            vec![card]
        });
        let offers = off_battlefield_offers(&state, &cards);
        assert!(
            hand_activation_offer(&state, cards[0]).is_some_and(|cycle| offers.contains(&cycle)),
            "the card's cycling is offered beside its cast"
        );
        assert_eq!(offers.len(), 2, "{offers:?}");
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 113.6b + CR 602.2: "{2}{B}, Pay 4 life: Return this card from
    /// your graveyard to the battlefield." is a sink from the graveyard: on
    /// one Swamp at 20 life only Dark Ritual's mana pays it, so the ritual is
    /// kept; on four Swamps it is paid without it, and at 4 life paying would
    /// lose the game (CR 704.5a), so the AI won't, and either rejects it.
    #[test]
    fn a_graveyard_activation_is_a_sink() {
        let verdict = |swamps: usize, life: i32| {
            off_battlefield_board(
                swamps,
                |scenario| {
                    scenario.with_life(P0, life);
                    let card = scenario
                        .add_creature_to_graveyard(P0, "Returner", 2, 2)
                        .from_oracle_text(
                            "{2}{B}, Pay 4 life: Return this card from your graveyard to the battlefield.",
                        )
                        .id();
                    vec![card]
                },
                swamps >= 4,
            )
        };
        assert_neutral(verdict(1, 20), "ritual_sink_activation");
        assert_rejected(verdict(4, 20), "ritual_sink_unneeded");
        assert_rejected(verdict(1, 4), "ritual_no_sink");
    }

    /// Dark Ritual and an artifact with `activation` on `swamps` Swamps,
    /// beside what `stage` adds, the engine offering the activation.
    fn outlet_board(
        swamps: usize,
        activation: &str,
        stage: impl FnOnce(&mut GameScenario),
    ) -> PolicyVerdict {
        let (state, ritual, cards) = off_battlefield_state(swamps, |scenario| {
            stage(scenario);
            vec![scenario
                .add_artifact_from_oracle(P0, "Outlet", activation)
                .id()]
        });
        verdict_offering(&state, ritual, &[offer_activation(cards[0], 0)])
    }

    /// CR 701.9a: "{2}{B}, Discard a card" is paid once per other card in
    /// hand, Dark Ritual not among them once it is cast. On four Swamps it is
    /// activated once without the ritual; with two Swamps in hand to discard,
    /// twice with it, so the ritual is kept. With one card to discard it is
    /// activated once either way, with none never, and on six Swamps twice
    /// either way, so each rejects it.
    #[test]
    fn a_discard_cost_is_paid_once_per_other_card_in_hand() {
        const OUTLET: &str = "{2}{B}, Discard a card: Create a 1/1 black Rat creature token.";
        let verdict = |swamps: usize, in_hand: usize| {
            outlet_board(swamps, OUTLET, |scenario| {
                for _ in 0..in_hand {
                    scenario.add_land_to_hand(P0, "Swamp");
                }
            })
        };
        assert_neutral(verdict(4, 2), "ritual_sink_activation");
        assert_rejected(verdict(4, 1), "ritual_sink_unneeded");
        assert_rejected(verdict(4, 0), "ritual_no_sink");
        assert_rejected(verdict(6, 2), "ritual_sink_unneeded");
    }

    /// CR 701.21a: "{2}{B}, Sacrifice a creature" is paid once per creature
    /// the AI controls. On four Swamps it is activated once without Dark
    /// Ritual; with two creatures, twice with it, so the ritual is kept; with
    /// one, once either way, so it is rejected.
    #[test]
    fn a_sacrifice_cost_is_paid_once_per_creature() {
        let verdict = |creatures: usize| {
            outlet_board(
                4,
                "{2}{B}, Sacrifice a creature: Draw a card.",
                |scenario| {
                    for _ in 0..creatures {
                        scenario.add_creature(P0, "Bear", 2, 2);
                    }
                },
            )
        };
        assert_neutral(verdict(2), "ritual_sink_activation");
        assert_rejected(verdict(1), "ritual_sink_unneeded");
    }

    /// CR 701.9a + CR 121.1: "{1}{R}, Discard a card: Draw a card." gives
    /// back each card it discards, so with one land in hand and two in the
    /// library it is paid three times. On a Swamp and three Mountains it is
    /// activated twice without Dark Ritual and three times with it, so the
    /// ritual is kept. With no other card in hand it is never paid, and on
    /// five Mountains it is activated three times either way.
    #[test]
    fn a_discard_cost_refilled_by_its_draw_is_paid_again() {
        const LOOTER: &str = "{1}{R}, Discard a card: Draw a card.";
        let verdict = |mountains: usize, in_hand: usize| {
            outlet_board(1, LOOTER, |scenario| {
                for _ in 0..mountains {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                for _ in 0..in_hand {
                    scenario.add_land_to_hand(P0, "Swamp");
                }
                for _ in 0..2 {
                    scenario.add_card_to_library_top(P0, "Filler");
                }
            })
        };
        assert_neutral(verdict(3, 1), "ritual_sink_activation");
        assert_rejected(verdict(3, 0), "ritual_no_sink");
        assert_rejected(verdict(5, 1), "ritual_sink_unneeded");
    }

    /// CR 119.4: "{1}{B}, Pay 2 life: You gain 2 life." gives back the life
    /// it pays, so at 3 life it is paid as often as there is mana: once on
    /// two Swamps without Dark Ritual, twice with it, so the ritual is kept.
    #[test]
    fn a_life_cost_refilled_by_its_life_gain_is_paid_again() {
        assert_neutral(
            repeat_board(2, "{1}{B}, Pay 2 life: You gain 2 life.", 3),
            "ritual_sink_activation",
        );
    }

    /// CR 701.21a + CR 603.2: a permanent whose trigger answers a creature
    /// dying with a token gives back what "{2}{B}, Sacrifice a creature"
    /// spends, so with one creature the outlet is activated once on four
    /// Swamps without Dark Ritual and twice with it, and the ritual is kept.
    /// A death trigger that gains life gives no creature back: the outlet is
    /// activated once either way, so the ritual is rejected.
    #[test]
    fn a_sacrifice_cost_refilled_by_a_death_trigger_is_paid_again() {
        let verdict = |trigger: &str| {
            outlet_board(
                4,
                "{2}{B}, Sacrifice a creature: Draw a card.",
                |scenario| {
                    scenario.add_creature(P0, "Bear", 2, 2);
                    scenario.add_artifact_from_oracle(P0, "Nest", trigger);
                },
            )
        };
        assert_neutral(
            verdict("Whenever a creature you control dies, create a 1/1 black Rat creature token."),
            "ritual_sink_activation",
        );
        assert_rejected(
            verdict("Whenever a creature you control dies, you gain 1 life."),
            "ritual_sink_unneeded",
        );
    }

    /// CR 122.1 + CR 601.2b + CR 602.2b: removing X, all, or any number of
    /// counters is a count chosen on payment, so it is no limit. "{B},
    /// Remove ... charge counters from this artifact: Draw a card." with two
    /// charge counters on one Swamp is activated once without Dark Ritual and
    /// three times with it, so each keeps the ritual.
    #[test]
    fn a_counter_count_chosen_on_payment_is_no_limit() {
        for count in ["X", "all", "any number of"] {
            let activation =
                format!("{{B}}, Remove {count} charge counters from this artifact: Draw a card.");
            let verdict = repeat_board_with(1, DARK_RITUAL_TEXT, &activation, |state, artifact| {
                state
                    .objects
                    .get_mut(&artifact)
                    .expect("artifact")
                    .counters
                    .insert(CounterType::Generic("charge".to_string()), 2);
            });
            assert_neutral(verdict, "ritual_sink_activation");
        }
    }

    /// CR 601.3: "{5}: Shuffle your library, then exile the top card. Until
    /// end of turn, you may play that card without paying its mana cost."
    /// exiles and plays one more card each time. On eight Swamps it is
    /// activated once without Dark Ritual and twice with it, so the ritual is
    /// kept; on ten Swamps it is activated twice either way.
    #[test]
    fn an_activation_that_exiles_a_card_to_play_is_repeatable() {
        const EXILE_TO_PLAY: &str = "{5}: Shuffle your library, then exile the top card. Until end of turn, you may play that card without paying its mana cost.";
        assert_neutral(repeat_board(8, EXILE_TO_PLAY, 20), "ritual_sink_activation");
        assert_rejected(repeat_board(10, EXILE_TO_PLAY, 20), "ritual_sink_unneeded");
    }

    /// CR 702.29a: cycling discards the card, so a card the seat holds for
    /// a combo is not cycled for what the ritual makes. A lone card with
    /// "Cycling {2}{B}" on one Swamp keeps Dark Ritual, and not once a combo
    /// the seat pursues holds it.
    #[test]
    fn a_held_combo_card_is_not_cycled() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;

        let (mut state, ritual, _) = off_battlefield_state(1, |scenario| {
            let mut card = scenario.add_land_to_hand(P0, "Moor");
            card.from_oracle_text("Cycling {2}{B}");
            vec![card.id()]
        });
        create_object(
            &mut state,
            CardId(900),
            P0,
            "Other Piece".to_string(),
            Zone::Library,
        );
        crate::test_support::register_deck_lists(&mut state, None);
        assert_neutral(
            verdict_offering(&state, ritual, &[]),
            "ritual_sink_activation",
        );
        let session = AiSession::from_game(&state)
            .with_combos(
                P0,
                vec![CatalogCombo {
                    id: "loop".to_string(),
                    cards: vec!["Moor".to_string(), "Other Piece".to_string()],
                }],
            )
            .with_rehearsals(
                P0,
                [(
                    "loop".to_string(),
                    Rehearsal::Wins {
                        with: Vec::new(),
                        cast: vec!["Moor".to_string()],
                        setup: Vec::new(),
                        makes: Vec::new(),
                        finish: Vec::new(),
                    },
                )],
            );
        let config = AiConfig::default();
        let mut context = AiContext::empty(&config.weights);
        context.pursuit = Arc::new(PursuitView::of(&session, P0));
        assert!(context.pursuit.holds(&state, P0, "Moor"), "reach guard");
        assert_rejected(
            verdict_offering_in(&state, ritual, &[], &context),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.29a: a card's cycling is a sink even when its own face has
    /// nothing to answer. A `{1}{B}` counterspell with "Cycling {B}" on an
    /// empty stack beside a `{B}` sorcery keeps Dark Ritual on one Swamp,
    /// which casts the sorcery or cycles, not both; two Swamps do both, so
    /// they reject it.
    #[test]
    fn an_idle_spell_is_still_cycled() {
        let verdict = |swamps: usize| {
            let (state, ritual, cards) = off_battlefield_state(swamps, |scenario| {
                let counter = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Denial",
                        true,
                        "Counter target spell.\nCycling {B}",
                    )
                    .with_mana_cost(cost(1, vec![ManaCostShard::Black]))
                    .id();
                let sorcery = scenario
                    .add_spell_to_hand(P0, "Study", false)
                    .with_ability(Effect::Draw {
                        count: QuantityExpr::Fixed { value: 1 },
                        target: TargetFilter::Controller,
                    })
                    .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                    .id();
                vec![counter, sorcery]
            });
            let cycle = hand_activation_offer(&state, cards[0]).expect("cycling");
            verdict_offering(&state, ritual, &[cycle, offer_cast(&state, cards[1])])
        };
        assert_neutral(verdict(1), "ritual_sink_present");
        assert_rejected(verdict(2), "ritual_sink_unneeded");
    }

    /// CR 107.3a: an activation costing only `{X}` spends any amount, so
    /// "{X}: You gain X life." keeps Dark Ritual on one Swamp.
    #[test]
    fn an_x_only_activation_is_open_ended() {
        assert_neutral(
            repeat_board(1, "{X}: You gain X life.", 20),
            "ritual_sink_activation",
        );
    }

    /// CR 107.3b + CR 702.34a: an `{X}{B}` sorcery with flashback `{1}{B}` in
    /// the graveyard is cast for `{1}{B}` with X = 0, so it takes no more
    /// mana than that: three Swamps pay it and Dark Ritual is rejected. The
    /// same card in hand keeps the ritual for a larger X.
    #[test]
    fn an_x_spell_cast_for_a_cost_without_x_is_not_open_ended() {
        use engine::types::keywords::FlashbackCost;

        let x_cost = || cost(0, vec![ManaCostShard::X, ManaCostShard::Black]);
        let verdict_with = |in_graveyard: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let mut card = if in_graveyard {
                scenario.add_spell_to_graveyard(P0, "X Spell", false)
            } else {
                scenario.add_spell_to_hand(P0, "X Spell", false)
            };
            card.with_ability(Effect::Draw {
                count: QuantityExpr::Fixed { value: 2 },
                target: TargetFilter::Controller,
            })
            .with_mana_cost(x_cost())
            .with_keyword(Keyword::Flashback(FlashbackCost::Mana(cost(
                1,
                vec![ManaCostShard::Black],
            ))));
            let spell = card.id();
            let state = scenario.build().state().clone();
            let offers = [offer_cast(&state, spell)];
            verdict_offering(&state, ritual, &offers)
        };
        assert_rejected(verdict_with(true), "ritual_sink_unneeded");
        assert_neutral(verdict_with(false), "ritual_sink_present");
    }

    /// Pyretic Ritual ({1}{R}: add {R}{R}{R}) on `mountains` Mountains, with
    /// the spells `add` puts in hand offered as casts.
    fn red_ritual_board(
        mountains: usize,
        add: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..mountains {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Pyretic Ritual", true, "Add {R}{R}{R}.")
            .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
            .id();
        let offered = add(&mut scenario);
        let state = scenario.build().state().clone();
        let offers: Vec<GameAction> = offered
            .iter()
            .map(|&spell| offer_cast(&state, spell))
            .collect();
        verdict_offering(&state, ritual, &offers)
    }

    /// An {R} instant from `oracle` in hand.
    fn red_instant(scenario: &mut GameScenario, name: &str, oracle: &str) -> ObjectId {
        scenario
            .add_spell_to_hand_from_oracle(P0, name, true, oracle)
            .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
            .id()
    }

    /// CR 702.42a + CR 601.2f: a {5}{G}{G} sorcery with two modes and entwine
    /// {2} on five Swamps and two Forests. One mode is offered, but both cost
    /// nine, which only Dark Ritual reaches, so the ritual is kept. Nine lands
    /// pay the entwined cast; and a second mode with no legal target cannot
    /// be chosen (CR 601.2c), so there is nothing to entwine: each rejects it.
    #[test]
    fn an_entwine_cost_the_lands_cannot_pay_keeps_the_ritual() {
        const PUT: &str = "• You may put a creature card from your hand onto the battlefield.";
        let board = |swamps: usize, second_mode: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Green);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let oracle = format!(
                "Choose one —\n• Search your library for a creature card, reveal it, put it into your hand, then shuffle.\n{second_mode}\nEntwine {{2}}"
            );
            let spell = scenario
                .add_spell_to_hand_from_oracle(P0, "Both Ways", false, &oracle)
                .with_mana_cost(cost(5, vec![ManaCostShard::Green, ManaCostShard::Green]))
                .id();
            let state = scenario.build().state().clone();
            assert!(
                state.objects[&spell]
                    .modal
                    .as_ref()
                    .is_some_and(|modal| modal.entwine_cost.is_some()),
                "reach guard: entwine parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(board(5, PUT), "ritual_sink_present");
        assert_rejected(board(7, PUT), "ritual_sink_unneeded");
        assert_rejected(
            board(5, "• Destroy target artifact."),
            "ritual_sink_unneeded",
        );
    }

    const SPREE_TEXT: &str = "Spree\n+ {1} — Volley deals 2 damage to any target.\n+ {2}{R} — Volley deals 4 damage to any target.";

    /// CR 702.172a + CR 601.2f: an {R} spree instant with modes costing {1}
    /// and {2}{R}. On three Mountains its {1} mode is offered, but its {2}{R}
    /// mode costs four, which only Pyretic Ritual reaches, so the ritual is
    /// kept. Five Mountains pay every fitting choice, so it is rejected.
    #[test]
    fn a_spree_mode_the_lands_cannot_pay_keeps_the_ritual() {
        let board = |mountains: usize| {
            red_ritual_board(mountains, |scenario| {
                vec![red_instant(scenario, "Volley", SPREE_TEXT)]
            })
        };
        assert_neutral(board(3), "ritual_sink_present");
        assert_rejected(board(5), "ritual_sink_unneeded");
    }

    /// CR 702.172a: a spree spell is cast with at least one mode, so beside
    /// an {R} instant on two Mountains it costs at least {1}{R}, not its bare
    /// {R}: the pair costs three, which only Pyretic Ritual reaches, so the
    /// ritual is kept. Six Mountains pay any choice beside the instant.
    #[test]
    fn a_spree_spell_joins_a_set_at_its_cheapest_mode() {
        let board = |mountains: usize| {
            red_ritual_board(mountains, |scenario| {
                vec![
                    red_instant(scenario, "Volley", SPREE_TEXT),
                    red_instant(scenario, "Zap", "Zap deals 2 damage to any target."),
                ]
            })
        };
        assert_neutral(board(2), "ritual_sink_present");
        assert_rejected(board(6), "ritual_sink_unneeded");
    }

    /// CR 702.172a: an {R} spree instant whose cheapest mode costs {4} is out
    /// of reach of Pyretic Ritual on two Mountains, so nothing can use the
    /// mana; on four Mountains the ritual reaches it and the lands do not.
    #[test]
    fn a_spree_spell_is_in_reach_only_with_a_mode() {
        let board = |mountains: usize| {
            red_ritual_board(mountains, |scenario| {
                vec![red_instant(
                    scenario,
                    "Volley",
                    "Spree\n+ {4} — Volley deals 2 damage to any target.\n+ {5} — Volley deals 4 damage to any target.",
                )]
            })
        };
        assert_rejected(board(2), "ritual_no_sink");
        assert_neutral(board(4), "ritual_sink_present");
    }

    /// CR 702.120a: an {R} instant with three modes and escalate {2}. On four
    /// Mountains one mode is offered, but all three cost five, which only
    /// Pyretic Ritual reaches, so the ritual is kept. Five Mountains pay all
    /// three.
    #[test]
    fn an_escalate_cost_the_lands_cannot_pay_keeps_the_ritual() {
        let board = |mountains: usize| {
            red_ritual_board(mountains, |scenario| {
                vec![red_instant(
                    scenario,
                    "Spark",
                    "Escalate {2}\nChoose one or more —\n• Spark deals 1 damage to any target.\n• You gain 2 life.\n• Draw a card.",
                )]
            })
        };
        assert_neutral(board(4), "ritual_sink_present");
        assert_rejected(board(5), "ritual_sink_unneeded");
    }

    /// CR 702.157a + CR 702.175a: squad may be paid any number of times, so a
    /// {1}{B} creature with squad {2} and offspring {1}, offered on three
    /// Swamps, takes whatever Dark Ritual adds, and the ritual is kept. With
    /// offspring alone, the lands pay it either way and it is rejected.
    #[test]
    fn a_squad_cost_takes_any_amount_of_mana() {
        let board = |oracle: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let soldier = scenario
                .add_creature_to_hand(P0, "Soldier", 2, 2)
                .from_oracle_text(oracle)
                .with_mana_cost(cost(1, vec![ManaCostShard::Black]))
                .id();
            let state = scenario.build().state().clone();
            verdict_offering(&state, ritual, &[offer_cast(&state, soldier)])
        };
        assert_neutral(board("Squad {2}\nOffspring {1}"), "ritual_sink_present");
        assert_rejected(board("Offspring {1}"), "ritual_sink_unneeded");
    }

    /// CR 702.47a: a {1}{R} Arcane instant beside a card in hand with "splice
    /// onto Arcane {1}{R}", on three Mountains. The instant is offered, but
    /// spliced it costs four, which only Pyretic Ritual reaches, so the ritual
    /// is kept. When the instant is not Arcane, nothing can be spliced onto
    /// it and it is rejected.
    #[test]
    fn a_splice_cost_the_lands_cannot_pay_keeps_the_ritual() {
        let board = |subtypes: Vec<&'static str>| {
            red_ritual_board(3, |scenario| {
                let bolt = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Glacier Bolt",
                        true,
                        "Glacier Bolt deals 2 damage to any target.",
                    )
                    .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                    .with_subtypes(subtypes)
                    .id();
                scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Splash",
                        true,
                        "Splice onto Arcane {1}{R}\nSplash deals 1 damage to any target.",
                    )
                    .with_mana_cost(cost(6, vec![ManaCostShard::Red]));
                vec![bolt]
            })
        };
        assert_neutral(board(vec!["Arcane"]), "ritual_sink_present");
        assert_rejected(board(Vec::new()), "ritual_sink_unneeded");
    }

    /// CR 601.2f: the subset-sum, repeat and pool bounds hold at an
    /// `i32::MAX` reach and capacity. Two {0} instants offered beside Dark
    /// Ritual leave its mana spare, so it is unneeded; a "{1}: You gain 1
    /// life." activation is paid once more with it, so it is needed. Each
    /// answer comes at once.
    #[test]
    fn a_huge_reach_is_assessed_in_bounded_time() {
        let huge = i32::MAX as u32;
        let assess = |with_activation: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let mut offers = Vec::new();
            let spells: Vec<ObjectId> = ["Zap", "Ping"]
                .into_iter()
                .map(|name| {
                    scenario
                        .add_spell_to_hand_from_oracle(
                            P0,
                            name,
                            true,
                            "Deal 1 damage to any target.",
                        )
                        .with_mana_cost(ManaCost::zero())
                        .id()
                })
                .collect();
            let engine = with_activation.then(|| {
                scenario
                    .add_artifact_from_oracle(P0, "Engine", "{1}: You gain 1 life.")
                    .id()
            });
            let state = scenario.build().state().clone();
            offers.extend(spells.iter().map(|&spell| offer_cast(&state, spell)));
            offers.extend(engine.map(|engine| offer_activation(engine, 0)));
            let candidate = CandidateAction {
                action: offer_cast(&state, ritual),
                metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
            };
            let decision = AiDecisionContext {
                waiting_for: WaitingFor::Priority { player: AI },
                candidates: offers
                    .into_iter()
                    .map(|action| CandidateAction {
                        action,
                        metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
                    })
                    .collect(),
            };
            let config = AiConfig::default();
            let context = AiContext::empty(&config.weights);
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            let ritual_obj = &state.objects[&ritual];
            let mut output = ManaSupply::default();
            output.add(ManaType::Black, huge);
            let cast = RitualCast {
                id: ritual,
                cost: ritual_obj.mana_cost.clone(),
                output,
                combat: OnceCell::new(),
                capacity: OnceCell::from(huge),
                clones: CloneBudget::new(MAX_STATE_CLONES),
                probes: ProbeBudget::new(MAX_AUTO_PAY_PROBES),
                board_reductions: OnceCell::new(),
                after_ritual: OnceCell::new(),
                activation_board: OnceCell::new(),
                cost_cards: OnceCell::new(),
                action_costs: OnceCell::new(),
            };
            let started = std::time::Instant::now();
            let assessment = assess_sinks(&ctx, &cast, huge, None);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "bounded: {:?}",
                started.elapsed()
            );
            assessment
        };
        assert!(matches!(assess(false), RitualAssessment::Unneeded { .. }));
        assert!(matches!(
            assess(true),
            RitualAssessment::Needed("ritual_sink_activation")
        ));
    }

    fn priced(costs: &[u32]) -> PricedSink {
        PricedSink {
            object: ObjectId(1),
            costs: costs
                .iter()
                .map(|&mana| SinkPrice::unchanged(ManaCost::generic(mana)))
                .collect(),
            graveyard: GraveyardUse::Untouched,
            feeds_graveyard: false,
        }
    }

    /// The largest set total up to reach, each sink at one of its prices.
    #[test]
    fn max_set_total_takes_the_largest_total_within_reach() {
        assert_eq!(max_set_total(&[priced(&[2]), priced(&[3])], 4), 3);
        assert_eq!(max_set_total(&[priced(&[1, 4]), priced(&[2])], 5), 4);
        assert_eq!(max_set_total(&[priced(&[1]), priced(&[2])], 10), 3);
        let huge = i32::MAX as u32;
        assert_eq!(
            max_set_total(&[priced(&[huge]), priced(&[huge])], u32::MAX),
            2 * huge
        );
        assert_eq!(
            max_set_total(&[priced(&[u32::MAX]), priced(&[u32::MAX])], u32::MAX),
            u32::MAX
        );
    }

    /// Past [`SUBSET_TOTAL_LIMIT`] distinct totals, `u32::MAX` stands in
    /// for the largest: fourteen sinks costing 2, 4, …, 16384 make every
    /// even total up to 16000, more than the limit.
    #[test]
    fn max_set_total_stops_at_the_total_limit() {
        let sinks: Vec<PricedSink> = (1..=14).map(|power| priced(&[1 << power])).collect();
        assert_eq!(max_set_total(&sinks, 16_001), u32::MAX);
        assert_eq!(max_set_total(&sinks[..11], 4_001), 4_000);
    }

    /// `probe` given the context of casting `ritual` in `state` with `offers`
    /// issued, and the ritual's cast adding `black` {B} beside `capacity`.
    fn with_ritual_cast<R>(
        state: &GameState,
        ritual: ObjectId,
        offers: &[GameAction],
        black: u32,
        capacity: u32,
        probe: impl FnOnce(&PolicyContext<'_>, &RitualCast) -> R,
    ) -> R {
        let candidate = CandidateAction {
            action: offer_cast(state, ritual),
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority { player: AI },
            candidates: offers
                .iter()
                .map(|action| CandidateAction {
                    action: action.clone(),
                    metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
                })
                .collect(),
        };
        let config = AiConfig::default();
        let context = AiContext::empty(&config.weights);
        let ctx = PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };
        let ritual_obj = &state.objects[&ritual];
        let mut output = ManaSupply::default();
        output.add(ManaType::Black, black);
        let cast = RitualCast {
            id: ritual,
            cost: ritual_obj.mana_cost.clone(),
            output,
            combat: OnceCell::new(),
            capacity: OnceCell::from(capacity),
            clones: CloneBudget::new(MAX_STATE_CLONES),
            probes: ProbeBudget::new(MAX_AUTO_PAY_PROBES),
            board_reductions: OnceCell::new(),
            after_ritual: OnceCell::new(),
            activation_board: OnceCell::new(),
            cost_cards: OnceCell::new(),
            action_costs: OnceCell::new(),
        };
        probe(&ctx, &cast)
    }

    /// A `{1}` activation of `object` repeatable without limit.
    fn unlimited_generic_activation(object: ObjectId) -> Sink {
        Sink {
            kind: "ritual_sink_activation",
            object,
            source: SinkSource::Activation {
                index: 0,
                mana: ManaCost::generic(1),
            },
            mana_value: 1,
            demand: SinkDemand::Repeatable { limit: u32::MAX },
            extra_prices: Vec::new(),
            own_prices: None,
            graveyard: GraveyardUse::Untouched,
        }
    }

    /// CR 602.5b: an unlimited `{1}` activation within a reach of 100 is
    /// priced twice through 32 times: 31 prices.
    #[test]
    fn repeated_activation_prices_stop_at_the_price_limit() {
        let prices =
            repeated_activation_prices(&unlimited_generic_activation(ObjectId(1)), 100, None);
        let values: Vec<u32> = prices.iter().map(ManaCost::mana_value).collect();
        assert_eq!(
            values,
            (2..=MAX_REPEATED_ACTIVATION_PRICES).collect::<Vec<_>>()
        );
    }

    /// An unlimited `{1}: You gain 1 life.` on seventy Swamps: the ritual
    /// buys no activation by count. With 64 mana before and after it, the
    /// auto-pay probe of 64 activations, which the Swamps pay, settles that
    /// it buys none; with 100, more than the probe builds, the ritual is kept
    /// unprobed.
    #[test]
    fn the_repeat_probe_stops_at_the_probe_limit() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..70 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let engine = scenario
            .add_artifact_from_oracle(P0, "Engine", "{1}: You gain 1 life.")
            .id();
        let state = scenario.build().state().clone();
        let bought = |mana: u32| {
            with_ritual_cast(&state, ritual, &[], 3, mana, |ctx, cast| {
                ritual_buys_another_activation(
                    ctx,
                    cast,
                    &unlimited_generic_activation(engine),
                    mana,
                    mana,
                    None,
                )
            })
        };
        assert!(!bought(MAX_REPEATED_PROBE_TIMES));
        assert!(bought(100));
    }

    /// CR 106.4 + CR 601.2h: a ritual adding `i32::MAX` {B} puts at most 256
    /// in the pool, so with no lands a `{200}` cost beside its `{B}` is
    /// payable and a `{300}` one is not.
    #[test]
    fn the_ritual_pool_stops_at_the_unit_limit() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let state = scenario.build().state().clone();
        let payable = |generic: u32| {
            with_ritual_cast(&state, ritual, &[], i32::MAX as u32, 0, |ctx, cast| {
                payable_with_the_ritual(ctx, cast, ritual, &ManaCost::generic(generic))
            })
        };
        assert!(payable(200));
        assert!(!payable(300));
    }

    /// CR 118.9d: a {5}{G} creature with evoke {G} and kicker {4}, evoked and
    /// kicked for {4}{G}. On a Forest and two Swamps the evoked cast is
    /// offered, and only Dark Ritual pays it kicked, so the ritual is kept;
    /// on a Forest and five Swamps the lands pay it kicked, and the {5}{G}
    /// cast too, so it is rejected. A face-down cast has no text (CR 708.2 +
    /// CR 702.37c), so a morph creature's {3} face-down cast takes no
    /// kicker: on three Swamps it is paid without the ritual, which is
    /// rejected.
    #[test]
    fn an_own_face_alternative_takes_its_surcharge_and_a_face_down_cast_does_not() {
        let board = |forests: usize, swamps: usize, oracle: &str, shards: Vec<ManaCostShard>| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..forests {
                scenario.add_basic_land(P0, ManaColor::Green);
            }
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let creature = scenario
                .add_creature_to_hand_from_oracle(P0, "Elemental", 4, 4, oracle)
                .with_mana_cost(cost(5, shards))
                .id();
            let state = scenario.build().state().clone();
            let obj = &state.objects[&creature];
            assert!(
                matches!(obj.additional_cost, Some(AdditionalCost::Kicker { .. })),
                "reach guard: the kicker parses"
            );
            assert!(
                obj.keywords
                    .iter()
                    .any(|keyword| matches!(keyword, Keyword::Evoke(_) | Keyword::Morph(_))),
                "reach guard: the alternative parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, creature)])
        };
        const EVOKE: &str = "Kicker {4}\nEvoke {G}";
        assert_neutral(
            board(1, 2, EVOKE, vec![ManaCostShard::Green]),
            "ritual_sink_present",
        );
        assert_rejected(
            board(1, 5, EVOKE, vec![ManaCostShard::Green]),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            board(
                0,
                3,
                "Kicker {1}\nMorph {3}",
                vec![ManaCostShard::Green, ManaCostShard::Green],
            ),
            "ritual_sink_unneeded",
        );
    }

    /// More than 256 offers, more than 128 castable cards and permanents, or
    /// more than 128 cards in the graveyard with an activated ability the AI
    /// may activate, leave the ritual unassessed, and kept, with no state
    /// copied. Cards there with no activated ability are not counted. Twenty
    /// kicked morph creatures in hand use up the eight state copies, and the
    /// casts the copies can't tell apart keep the ritual.
    #[test]
    fn a_crowded_window_is_weighed_within_bounds() {
        let board = |cards: usize, oracle: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let creatures: Vec<ObjectId> = (0..cards)
                .map(|index| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            &format!("Card {index}"),
                            2,
                            2,
                            oracle,
                        )
                        .with_mana_cost(ManaCost::generic(9))
                        .id()
                })
                .collect();
            let state = scenario.build().state().clone();
            (state, ritual, creatures)
        };
        let copies_during = |verdict: &dyn Fn() -> PolicyVerdict| {
            let before = STATE_COPIES.with(std::cell::Cell::get);
            let started = std::time::Instant::now();
            let verdict = verdict();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "bounded: {:?}",
                started.elapsed()
            );
            (verdict, STATE_COPIES.with(std::cell::Cell::get) - before)
        };

        let (state, ritual, creatures) = board(1, "Trample");
        let offers = vec![offer_cast(&state, creatures[0]); MAX_RITUAL_CANDIDATES + 1];
        let (verdict, copies) = copies_during(&|| verdict_offering(&state, ritual, &offers));
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(copies, 0);

        let (state, ritual, _) = board(MAX_SINK_SCAN_OBJECTS, "Trample");
        let (verdict, copies) = copies_during(&|| verdict_offering(&state, ritual, &[]));
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(copies, 0);

        let (mut state, ritual, _) = board(0, "Trample");
        let filler: Vec<ObjectId> = (0..=MAX_SINK_SCAN_OBJECTS)
            .map(|index| {
                create_object(
                    &mut state,
                    CardId(5000 + index as u64),
                    AI,
                    format!("Filler {index}"),
                    Zone::Graveyard,
                )
            })
            .collect();
        assert_eq!(filler.len(), MAX_SINK_SCAN_OBJECTS + 1);
        for id in &filler {
            let spell = AbilityDefinition::new(AbilityKind::Spell, Effect::Proliferate);
            Arc::make_mut(&mut state.objects.get_mut(id).unwrap().abilities).push(spell);
        }
        assert_rejected(verdict_offering(&state, ritual, &[]), "ritual_no_sink");
        for id in &filler {
            let mut ability = AbilityDefinition::new(AbilityKind::Activated, Effect::Proliferate);
            ability.cost = Some(AbilityCost::Mana {
                cost: generic_cost(9),
            });
            Arc::make_mut(&mut state.objects.get_mut(id).unwrap().abilities).push(ability);
        }
        let (verdict, copies) = copies_during(&|| verdict_offering(&state, ritual, &[]));
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(copies, 0);

        let (state, ritual, _) = board(20, "Kicker {1}\nMorph {3}");
        let (verdict, copies) = copies_during(&|| verdict_offering(&state, ritual, &[]));
        assert_neutral(verdict, "ritual_sink_present");
        assert_eq!(copies, MAX_STATE_CLONES);
    }

    /// An exhausted probe budget keeps the ritual both ways: a set is taken
    /// as payable only with the ritual, and one more activation as bought.
    #[test]
    fn an_exhausted_probe_budget_keeps_the_ritual() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let engine = scenario
            .add_artifact_from_oracle(P0, "Engine", "{1}: You gain 1 life.")
            .id();
        let state = scenario.build().state().clone();
        with_ritual_cast(&state, ritual, &[], 3, 3, |ctx, cast| {
            while cast.probes.take(ctx) {}
            assert!(payable_with_the_ritual(
                ctx,
                cast,
                ritual,
                &ManaCost::generic(300)
            ));
            assert!(ritual_buys_another_activation(
                ctx,
                cast,
                &unlimited_generic_activation(engine),
                3,
                3,
                None,
            ));
        });
    }

    /// A kicked price the engine has no state copy left to give, under a
    /// reduction, takes any amount of mana: the sink is open-ended, which
    /// keeps the ritual, though three Swamps and a Mountain pay it.
    #[test]
    fn a_surcharge_with_no_copy_left_to_price_it_is_open_ended() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        scenario.add_basic_land(P0, ManaColor::Red);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let burst = red_instant(
            &mut scenario,
            "Burst",
            "Kicker {4}\nBurst deals 2 damage to any target. If this spell was kicked, it deals 4 damage instead.",
        );
        scenario.add_artifact_from_oracle(
            P0,
            "Reducer",
            "Red spells you cast cost {1} less to cast.",
        );
        let state = scenario.build().state().clone();
        let offers = [offer_cast(&state, burst)];
        let demand = |exhaust: bool| {
            with_ritual_cast(&state, ritual, &offers, 3, 6, |ctx, cast| {
                if exhaust {
                    while cast.clones.copy(ctx.state).is_some() {}
                }
                let obj = &state.objects[&burst];
                spell_sink(
                    ctx,
                    obj,
                    obj.mana_cost.mana_value(),
                    6,
                    None,
                    cast,
                    "ritual_sink_present",
                )
                .expect("the card is a sink")
                .demand
            })
        };
        assert_eq!(demand(false), SinkDemand::Fixed);
        assert_eq!(demand(true), SinkDemand::OpenEnded);
    }

    /// `swamps` Swamps and a Mountain, Dark Ritual, a `{R}` instant with
    /// kicker {4} offered, and an artifact making red spells cost {1} less.
    fn reduced_kicker_board(swamps: usize) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        scenario.add_basic_land(P0, ManaColor::Red);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let burst = red_instant(
            &mut scenario,
            "Burst",
            "Kicker {4}\nBurst deals 2 damage to any target. If this spell was kicked, it deals 4 damage instead.",
        );
        let reducer = scenario
            .add_artifact_from_oracle(P0, "Reducer", "Red spells you cast cost {1} less to cast.")
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&reducer]
                .static_definitions
                .iter_all()
                .any(|definition| matches!(
                    definition.mode,
                    StaticMode::ModifyCost {
                        mode: CostModifyMode::Reduce,
                        ..
                    }
                )),
            "reach guard: the reduction parses"
        );
        verdict_offering(&state, ritual, &[offer_cast(&state, burst)])
    }

    /// CR 601.2f: the kicker is added before the reduction, so `{R}` kicked
    /// with `{4}` under a `{1}` reduction costs `{3}{R}`. On a Swamp and a
    /// Mountain only Dark Ritual reaches four, so it is kept; on three Swamps
    /// and a Mountain the lands pay it, so it is rejected.
    #[test]
    fn a_surcharge_is_priced_before_cost_reductions() {
        assert_neutral(reduced_kicker_board(1), "ritual_sink_present");
        assert_rejected(reduced_kicker_board(3), "ritual_sink_unneeded");
    }

    /// CR 611.2a + CR 601.2f: a reduction an effect grants the AI for the
    /// turn applies like a permanent's, so `{R}` kicked with `{4}` costs
    /// `{3}{R}`. On a Swamp and a Mountain only Dark Ritual reaches four, so
    /// it is kept.
    #[test]
    fn a_reduction_granted_for_the_turn_prices_the_surcharge() {
        let mut reducer = GameScenario::new();
        let source = reducer
            .add_artifact_from_oracle(P0, "Reducer", "Red spells you cast cost {1} less to cast.")
            .id();
        let reducer = reducer.build().state().clone();
        let definition = reducer.objects[&source]
            .static_definitions
            .iter_all()
            .find(|definition| reduces_or_floors_costs(definition))
            .expect("reach guard: the reduction parses")
            .clone();

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Red);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let burst = red_instant(
            &mut scenario,
            "Burst",
            "Kicker {4}\nBurst deals 2 damage to any target. If this spell was kicked, it deals 4 damage instead.",
        );
        let mut state = scenario.build().state().clone();
        assert_rejected(
            verdict_offering(&state, ritual, &[offer_cast(&state, burst)]),
            "ritual_sink_unneeded",
        );
        state.add_transient_continuous_effect(
            ritual,
            P0,
            Duration::UntilEndOfTurn,
            TargetFilter::SpecificPlayer { id: P0 },
            vec![ContinuousModification::GrantStaticAbility {
                definition: Box::new(definition),
            }],
            None,
        );
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_cast(&state, burst)]),
            "ritual_sink_present",
        );
    }

    /// CR 601.2f: a reduction printed on the spell itself applies after the
    /// kicker too, so `{R}` kicked with `{4}` that costs `{1}` less costs
    /// `{3}{R}`. On a Swamp and a Mountain only Dark Ritual reaches four, so
    /// it is kept.
    #[test]
    fn a_reduction_on_the_spell_itself_prices_the_surcharge() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Red);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let burst = red_instant(
            &mut scenario,
            "Burst",
            "This spell costs {1} less to cast.\nKicker {4}\nBurst deals 2 damage to any target. If this spell was kicked, it deals 4 damage instead.",
        );
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&burst]
                .static_definitions
                .iter_all()
                .any(reduces_or_floors_costs),
            "reach guard: the reduction parses"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_cast(&state, burst)]),
            "ritual_sink_present",
        );
    }

    /// CR 608.2n + CR 702.34a: a `{2}{W}` sorcery with flashback `{1}{B}` is
    /// cast from hand and then from the graveyard for `{3}{W}{B}`. On a
    /// Swamp and two Plains the lands pay the first cast and only Dark Ritual
    /// pays both, so it is kept; on three Swamps and two Plains the lands pay
    /// both, so it is rejected. A flashback whose life payment the AI cannot
    /// make is no follow-up, so the ritual is rejected. CR 601.2f: with
    /// spells costing `{1}` less, the flashback from the graveyard costs
    /// `{B}` and both casts `{1}{W}{B}`, which a Swamp and two Plains pay, so
    /// it is rejected; a Swamp and a Plains need Dark Ritual for it.
    #[test]
    fn a_flashback_after_the_cast_from_hand_counts_toward_the_ritual() {
        let reduced_board = |swamps: usize, plains: usize, flashback: &str, reduced: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            for _ in 0..plains {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            if reduced {
                scenario.add_artifact_from_oracle(
                    P0,
                    "Reducer",
                    "Spells you cast cost {1} less to cast.",
                );
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let souls = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Lingering Souls",
                    false,
                    &format!(
                        "Create two 1/1 white Spirit creature tokens with flying.\n{flashback}"
                    ),
                )
                .with_mana_cost(cost(2, vec![ManaCostShard::White]))
                .id();
            let state = scenario.build().state().clone();
            assert!(
                effective_flashback_cost(&state, souls).is_some(),
                "reach guard: {flashback} parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, souls)])
        };
        let board = |swamps: usize, flashback: &str| reduced_board(swamps, 2, flashback, false);
        assert_neutral(board(1, "Flashback {1}{B}"), "ritual_sink_present");
        assert_rejected(board(3, "Flashback {1}{B}"), "ritual_sink_unneeded");
        assert_rejected(
            board(1, "Flashback—{1}{B}, Pay 30 life."),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            reduced_board(1, 2, "Flashback {1}{B}", true),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            reduced_board(1, 1, "Flashback {1}{B}", true),
            "ritual_sink_present",
        );
    }

    /// CR 715.3d: a `{W}` creature with a `{2}{W}` Adventure is cast as the
    /// Adventure and then as the creature from exile for `{2}{W}{W}`. On a
    /// Swamp and two Plains the lands pay either half and only Dark Ritual
    /// pays both, so it is kept; on a Swamp and three Plains the lands pay
    /// both, so it is rejected.
    #[test]
    fn an_adventure_then_its_creature_counts_toward_the_ritual() {
        let board = |plains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..plains {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let adventurer = scenario
                .add_creature_to_hand(P0, "Adventurer", 1, 1)
                .with_mana_cost(cost(0, vec![ManaCostShard::White]))
                .id();
            let mut state = scenario.build().state().clone();
            give_adventure(
                &mut state,
                adventurer,
                cost(2, vec![ManaCostShard::White]),
                CoreType::Sorcery,
            );
            assert!(
                can_pay_cost_after_auto_tap(
                    &state,
                    P0,
                    adventurer,
                    &cost(2, vec![ManaCostShard::White])
                ),
                "reach guard: the Adventure is payable now"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, adventurer)])
        };
        assert_neutral(board(2), "ritual_sink_present");
        assert_rejected(board(3), "ritual_sink_unneeded");
    }

    /// CR 702.133a: a `{1}{B}` sorcery with jump-start is cast from hand and
    /// again from the graveyard by discarding another card, for `{2}{B}{B}`.
    /// On two Swamps with a land card in hand only Dark Ritual pays both, so
    /// it is kept; with no other card to discard, or on four Swamps, it is
    /// rejected.
    #[test]
    fn a_jump_start_recast_counts_toward_the_ritual() {
        let board = |swamps: usize, other_card: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let drain = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Drain",
                    false,
                    "Target player loses 2 life.\nJump-start",
                )
                .with_mana_cost(cost(1, vec![ManaCostShard::Black]))
                .id();
            if other_card {
                scenario.add_land_to_hand(P0, "Swamp");
            }
            let state = scenario.build().state().clone();
            assert!(
                object_has_effective_keyword_kind(&state, drain, KeywordKind::JumpStart),
                "reach guard: jump-start parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, drain)])
        };
        assert_neutral(board(2, true), "ritual_sink_present");
        assert_rejected(board(2, false), "ritual_sink_unneeded");
        assert_rejected(board(4, true), "ritual_sink_unneeded");
    }

    /// Dark Ritual and a black sorcery "Drain" with `text`, costing
    /// `spell_cost`, in hand in the AI's precombat main phase on `swamps`
    /// Swamps, with `setup` run on the scenario first; with spells costing
    /// `{1}` less when `reduced`.
    fn black_sorcery_board(
        swamps: usize,
        spell_cost: ManaCost,
        text: &str,
        reduced: bool,
        setup: impl FnOnce(&mut GameScenario),
    ) -> (GameState, ObjectId, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        if reduced {
            scenario.add_artifact_from_oracle(
                P0,
                "Reducer",
                "Spells you cast cost {1} less to cast.",
            );
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let spell = scenario
            .add_spell_to_hand_from_oracle(P0, "Drain", false, text)
            .with_mana_cost(spell_cost)
            .id();
        setup(&mut scenario);
        (scenario.build().state().clone(), ritual, spell)
    }

    /// Gives `card` an aftermath half, a sorcery costing `mana_cost`
    /// (CR 702.127a).
    fn give_aftermath(state: &mut GameState, card: ObjectId, mana_cost: ManaCost) {
        let mut back = BackFaceData {
            name: "Aftermath Half".to_string(),
            mana_cost,
            layout_kind: Some(LayoutKind::Split),
            ..BackFaceData::default()
        };
        back.card_types.core_types.push(CoreType::Sorcery);
        back.keywords.push(Keyword::Aftermath);
        back.abilities.push(AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::DealDamage {
                amount: QuantityExpr::Fixed { value: 2 },
                target: TargetFilter::Any,
                damage_source: None,
                excess: None,
            },
        ));
        state.objects.get_mut(&card).unwrap().back_face = Some(back);
    }

    /// The scan for activated abilities off the battlefield looks at no more
    /// than [`MAX_OFF_BATTLEFIELD_SCAN`] cards: with Dark Ritual and a
    /// `{1}{B}` sorcery in hand and a graveyard that fills the scan, two
    /// Swamps pay the sorcery and the ritual is rejected; one more card in
    /// the graveyard leaves it unassessed.
    #[test]
    fn too_many_cards_off_the_battlefield_leave_the_ritual_unassessed() {
        let board = |graveyard: usize| {
            let spell_cost = cost(1, vec![ManaCostShard::Black]);
            let text = "Target player loses 2 life.";
            let (state, ritual, spell) =
                black_sorcery_board(2, spell_cost, text, false, |scenario| {
                    for _ in 0..graveyard {
                        scenario.add_spell_to_graveyard(P0, "Spent", false);
                    }
                });
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        let filling = MAX_OFF_BATTLEFIELD_SCAN - 2;
        assert_rejected(board(filling), "ritual_sink_unneeded");
        assert_neutral(board(filling + 1), "ritual_sink_unassessed");
    }

    /// CR 601.2f: a reduction of `{2}` for the next spell the AI casts is
    /// used up by the cast from hand, so a `{2}{W}` sorcery with flashback
    /// `{1}{B}` costs `{W}` and then `{1}{B}` from the graveyard. A Plains
    /// and a Swamp pay the first cast and only Dark Ritual pays both, so it
    /// is kept; a Plains and two Swamps pay both, so it is rejected.
    #[test]
    fn a_reduction_for_the_next_spell_does_not_price_the_follow_up() {
        let board = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let souls = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Lingering Souls",
                    false,
                    "Create two 1/1 white Spirit creature tokens with flying.\nFlashback {1}{B}",
                )
                .with_mana_cost(cost(2, vec![ManaCostShard::White]))
                .id();
            let mut state = scenario.build().state().clone();
            state
                .pending_spell_cost_reductions
                .push(PendingSpellCostReduction {
                    player: P0,
                    amount: 2,
                    spell_filter: None,
                });
            assert_eq!(
                display_spell_cost(&state, P0, souls),
                Some(cost(0, vec![ManaCostShard::White])),
                "reach guard: the reduction prices the cast from hand"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, souls)])
        };
        assert_neutral(board(1), "ritual_sink_present");
        assert_rejected(board(2), "ritual_sink_unneeded");
    }

    /// CR 702.127a + CR 608.2n: a `{1}{B}` sorcery with a `{1}{B}` aftermath
    /// half is cast from hand and then its aftermath half from the
    /// graveyard, for `{2}{B}{B}`. Two Swamps pay the first cast and only
    /// Dark Ritual pays both, so it is kept; four Swamps pay both, so it is
    /// rejected. CR 601.2f: with spells costing `{1}` less, the engine
    /// prices each half at `{B}`, which two Swamps pay, so it is rejected;
    /// one Swamp needs Dark Ritual.
    #[test]
    fn an_aftermath_half_after_the_cast_from_hand_counts_toward_the_ritual() {
        let board = |swamps: usize, reduced: bool| {
            let half = cost(1, vec![ManaCostShard::Black]);
            let text = "Target player loses 2 life.";
            let (mut state, ritual, spell) =
                black_sorcery_board(swamps, half.clone(), text, reduced, |_| {});
            give_aftermath(&mut state, spell, half);
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(board(2, false), "ritual_sink_present");
        assert_rejected(board(4, false), "ritual_sink_unneeded");
        assert_rejected(board(2, true), "ritual_sink_unneeded");
        assert_neutral(board(1, true), "ritual_sink_present");
    }

    /// CR 702.27a: a `{B}` sorcery with buyback `{3}` returns to hand to be
    /// cast again, with or without buyback: bought back and then cast plain
    /// it costs `{3}{B}` and `{B}`, five, and bought back twice, eight.
    /// Four Swamps don't pay five and Dark Ritual does, so it is kept; five
    /// Swamps do, and eight is beyond the ritual's reach of seven, so it is
    /// rejected. CR 601.2f: a reduction of `{1}` for the next spell is used
    /// up by the first cast, so the two casts cost `{2}{B}` and `{B}`, and
    /// bought back twice seven; three Swamps need Dark Ritual, and four
    /// don't.
    #[test]
    fn a_buyback_cast_and_the_cast_after_it_count_toward_the_ritual() {
        let board = |swamps: usize, one_shot: bool| {
            let text = "Buyback {3}\nTarget player loses 1 life.";
            let spell_cost = cost(0, vec![ManaCostShard::Black]);
            let (mut state, ritual, spell) =
                black_sorcery_board(swamps, spell_cost, text, false, |_| {});
            assert!(
                effective_keyword_instances(&state, spell, KeywordKind::Unknown)
                    .iter()
                    .any(|keyword| matches!(keyword, Keyword::Buyback(_))),
                "reach guard: buyback parses"
            );
            if one_shot {
                state
                    .pending_spell_cost_reductions
                    .push(PendingSpellCostReduction {
                        player: P0,
                        amount: 1,
                        spell_filter: None,
                    });
            }
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(board(4, false), "ritual_sink_present");
        assert_rejected(board(5, false), "ritual_sink_unneeded");
        assert_neutral(board(3, true), "ritual_sink_present");
        assert_rejected(board(4, true), "ritual_sink_unneeded");
    }

    /// CR 702.138a: a `{B}` sorcery with escape `{1}{B}` and two other cards
    /// to exile is cast from hand and then escapes for `{1}{B}{B}`, with
    /// Dark Ritual in the graveyard as one of the two (CR 608.2n). Two
    /// Swamps don't pay that and Dark Ritual does, so it is kept; three
    /// Swamps do, so it is rejected. With no other card in the graveyard
    /// it can't escape, so the ritual is rejected.
    #[test]
    fn an_escape_after_the_cast_from_hand_counts_toward_the_ritual() {
        let board = |swamps: usize, graveyard: usize| {
            let text = "Target player loses 1 life.\nEscape—{1}{B}, Exile two other cards from your graveyard.";
            let spell_cost = cost(0, vec![ManaCostShard::Black]);
            let (state, ritual, spell) =
                black_sorcery_board(swamps, spell_cost, text, false, |scenario| {
                    for _ in 0..graveyard {
                        scenario.add_spell_to_graveyard(P0, "Spent", false);
                    }
                });
            assert!(
                effective_escape_data(&state, spell).is_some(),
                "reach guard: escape parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(board(2, 1), "ritual_sink_present");
        assert_rejected(board(3, 1), "ritual_sink_unneeded");
        assert_rejected(board(2, 0), "ritual_sink_unneeded");
    }

    /// CR 702.180a: a `{B}` sorcery with harmonize `{1}{B}` is cast from
    /// hand and then from the graveyard for `{1}{B}{B}`. Two Swamps don't
    /// pay that and Dark Ritual does, so it is kept; three Swamps do, so it
    /// is rejected.
    #[test]
    fn a_harmonize_after_the_cast_from_hand_counts_toward_the_ritual() {
        let board = |swamps: usize| {
            let text = "Target player loses 1 life.\nHarmonize {1}{B}";
            let spell_cost = cost(0, vec![ManaCostShard::Black]);
            let (state, ritual, spell) =
                black_sorcery_board(swamps, spell_cost, text, false, |_| {});
            assert!(
                effective_harmonize_cost(&state, spell).is_some(),
                "reach guard: harmonize parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(board(2), "ritual_sink_present");
        assert_rejected(board(3), "ritual_sink_unneeded");
    }

    /// CR 702.81a: a `{B}` sorcery with retrace is cast from hand and again
    /// from the graveyard once for each land card in hand to discard. With
    /// two land cards, three casts cost `{B}{B}{B}`: two Swamps need Dark
    /// Ritual for that and three do not. At most eight casts are counted:
    /// with seven land cards, seven Swamps need Dark Ritual for eight casts,
    /// and eight Swamps pay them, so it is rejected. With ten land cards a
    /// ninth cast is left uncounted within the ritual's reach of ten, so
    /// its price is not known and the ritual is kept.
    #[test]
    fn retrace_recasts_count_toward_the_ritual_up_to_eight_casts() {
        let board = |swamps: usize, land_cards: usize| {
            let text = "Target player loses 1 life.\nRetrace";
            let spell_cost = cost(0, vec![ManaCostShard::Black]);
            let (state, ritual, spell) =
                black_sorcery_board(swamps, spell_cost, text, false, |scenario| {
                    for _ in 0..land_cards {
                        scenario.add_land_to_hand(P0, "Swamp");
                    }
                });
            assert!(
                object_has_effective_keyword_kind(&state, spell, KeywordKind::Retrace),
                "reach guard: retrace parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(board(2, 2), "ritual_sink_present");
        assert_rejected(board(3, 2), "ritual_sink_unneeded");
        assert_neutral(board(7, 7), "ritual_sink_present");
        assert_rejected(board(8, 7), "ritual_sink_unneeded");
        assert_neutral(board(8, 10), "ritual_sink_present");
    }

    /// CR 715.3d + CR 601.2f: with `{1}` off the AI's next spell, a `{1}{W}`
    /// creature's `{2}{W}` Adventure costs `{1}{W}`, and the creature cast
    /// from exile after it costs `{1}{W}`: the Adventure used the reduction
    /// up. A Swamp and two Plains pay the Adventure and only Dark Ritual pays
    /// both, so it is kept; a Swamp and three Plains pay both, so it is
    /// rejected.
    #[test]
    fn an_adventure_s_creature_is_priced_after_the_adventure_is_cast() {
        let board = |plains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..plains {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let adventurer = scenario
                .add_creature_to_hand(P0, "Adventurer", 2, 2)
                .with_mana_cost(cost(1, vec![ManaCostShard::White]))
                .id();
            let mut state = scenario.build().state().clone();
            give_adventure(
                &mut state,
                adventurer,
                cost(2, vec![ManaCostShard::White]),
                CoreType::Sorcery,
            );
            state
                .pending_spell_cost_reductions
                .push(PendingSpellCostReduction {
                    player: P0,
                    amount: 1,
                    spell_filter: None,
                });
            verdict_offering(&state, ritual, &[offer_cast(&state, adventurer)])
        };
        assert_neutral(board(2), "ritual_sink_present");
        assert_rejected(board(3), "ritual_sink_unneeded");
    }

    /// CR 715.3d: a `{1}{W}` creature with evoke `{W}` and a `{2}{W}`
    /// Adventure, with spells costing `{1}` less, is cast as the Adventure
    /// for `{1}{W}` and then as the creature from exile for `{W}`. Of the
    /// two alternative casts the engine lists, only the Adventure casts the
    /// back face; the evoke casts the card itself. A Swamp and two Plains
    /// pay both casts, so the ritual is rejected; a Swamp and a Plains need
    /// it. The reach guard checks only that two alternative casts are
    /// listed, not which.
    #[test]
    fn an_adventure_is_priced_apart_from_the_card_s_own_alternative_casts() {
        let board = |plains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..plains {
                scenario.add_basic_land(P0, ManaColor::White);
            }
            scenario.add_artifact_from_oracle(
                P0,
                "Reducer",
                "Spells you cast cost {1} less to cast.",
            );
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let adventurer = scenario
                .add_creature_to_hand_from_oracle(P0, "Adventurer", 2, 2, "Evoke {W}")
                .with_mana_cost(cost(1, vec![ManaCostShard::White]))
                .id();
            let mut state = scenario.build().state().clone();
            give_adventure(
                &mut state,
                adventurer,
                cost(2, vec![ManaCostShard::White]),
                CoreType::Sorcery,
            );
            assert_eq!(
                display_alternative_spell_casts(&state, P0, adventurer).len(),
                2,
                "reach guard: the evoke and the Adventure are both listed"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, adventurer)])
        };
        assert_rejected(board(2), "ritual_sink_unneeded");
        assert_neutral(board(1), "ritual_sink_present");
    }

    /// CR 118.9d + CR 601.2f: a `{7}{G}` creature with evoke `{G}` and kicker
    /// `{4}`, with creature spells costing `{1}` less, is evoked and kicked
    /// for `{3}{G}`: the kicker is added before the reduction. On a Forest and
    /// two Swamps only Dark Ritual pays that, so it is kept; on a Forest and
    /// three Swamps the lands do, and the `{6}{G}` cast is out of reach, so it
    /// is rejected.
    #[test]
    fn an_alternative_surcharge_is_priced_before_cost_reductions() {
        let board = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Green);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario.add_artifact_from_oracle(
                P0,
                "Reducer",
                "Creature spells you cast cost {1} less to cast.",
            );
            let creature = scenario
                .add_creature_to_hand_from_oracle(P0, "Elemental", 4, 4, "Kicker {4}\nEvoke {G}")
                .with_mana_cost(cost(7, vec![ManaCostShard::Green]))
                .id();
            let state = scenario.build().state().clone();
            verdict_offering(&state, ritual, &[offer_cast(&state, creature)])
        };
        assert_neutral(board(2), "ritual_sink_present");
        assert_rejected(board(3), "ritual_sink_unneeded");
    }

    /// CR 601.2f + CR 702.172a: a `{R}` spree instant's chosen mode costs are
    /// added before a `{1}` reduction, so both its `{1}` and `{2}{R}` modes
    /// cost `{2}{R}{R}`. Three Mountains don't pay that, so Pyretic Ritual is
    /// kept; four do, so it is rejected.
    #[test]
    fn spree_mode_costs_are_priced_before_cost_reductions() {
        let board = |mountains: usize| {
            red_ritual_board(mountains, |scenario| {
                scenario.add_artifact_from_oracle(
                    P0,
                    "Reducer",
                    "Red spells you cast cost {1} less to cast.",
                );
                vec![red_instant(scenario, "Volley", SPREE_TEXT)]
            })
        };
        assert_neutral(board(3), "ritual_sink_present");
        assert_rejected(board(4), "ritual_sink_unneeded");
    }

    /// CR 702.21a: twenty opposing creatures with ward {2} are each found by
    /// identity, and two Swamps keep Dark Ritual for the removal spell's
    /// `{3}{B}`. Twenty wards of {1} through {20} on thirty Swamps make more
    /// than sixteen totals, and more than 256 permanents on the battlefield
    /// are not scanned: each leaves the ritual unassessed, as does running
    /// out of time.
    #[test]
    fn a_crowded_ward_board_is_weighed_within_bounds() {
        let warded = |count: usize, ward: fn(usize) -> u32| {
            move |scenario: &mut GameScenario| {
                for index in 0..count {
                    scenario
                        .add_creature(P1, &format!("Warded {index}"), 2, 2)
                        .with_keyword(mana_ward(ward(index)));
                }
            }
        };
        let timed = |swamps: usize, count: usize, ward: fn(usize) -> u32| {
            let (state, ritual, offers) = ward_board(swamps, DESTROY, warded(count, ward), false);
            let started = std::time::Instant::now();
            let verdict = verdict_offering(&state, ritual, &offers);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "bounded: {:?}",
                started.elapsed()
            );
            verdict
        };
        assert_neutral(timed(2, 20, |_| 2), "ritual_sink_present");
        assert_neutral(
            timed(30, 20, |index| index as u32 + 1),
            "ritual_sink_unassessed",
        );
        assert_neutral(
            timed(2, MAX_BATTLEFIELD_SCAN, |_| 2),
            "ritual_sink_unassessed",
        );

        let (state, ritual, offers) = ward_board(2, DESTROY, warded(20, |_| 2), false);
        let config = AiConfig::default();
        let mut context = AiContext::empty(&config.weights);
        context.deadline = engine::util::Deadline::after(0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_neutral(
            verdict_offering_in(&state, ritual, &offers, &context),
            "ritual_sink_unassessed",
        );
    }

    const GRAVEYARD_REDUCED_TEXT: &str =
        "This spell costs {1} less to cast for each instant and sorcery card in your graveyard.";

    /// Dark Ritual and a `{6}{U}` creature that costs `{1}` less for each
    /// instant and sorcery card in the AI's graveyard, on `swamps` Swamps and
    /// `islands` Islands, with `spent` instants in the graveyard. `others` adds more
    /// cards to the hand and returns the ones payable now; the creature is
    /// offered as well when `creature_offered`.
    fn graveyard_reduced_board(
        swamps: usize,
        islands: usize,
        spent: usize,
        creature_offered: bool,
        others: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        for _ in 0..islands {
            scenario.add_basic_land(P0, ManaColor::Blue);
        }
        for _ in 0..spent {
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let terror = graveyard_reduced_creature(&mut scenario);
        let mut offered = others(&mut scenario);
        let state = scenario.build().state().clone();
        assert_eq!(
            display_spell_cost(&state, P0, terror),
            Some(cost(6 - spent as u32, vec![ManaCostShard::Blue])),
            "reach guard: the graveyard reduces the creature"
        );
        if creature_offered {
            offered.push(terror);
        }
        let offers: Vec<GameAction> = offered.iter().map(|id| offer_cast(&state, *id)).collect();
        verdict_offering(&state, ritual, &offers)
    }

    fn graveyard_reduced_creature(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_creature_to_hand_from_oracle(P0, "Tolarian Terror", 5, 5, GRAVEYARD_REDUCED_TEXT)
            .with_mana_cost(cost(6, vec![ManaCostShard::Blue]))
            .id()
    }

    fn black_one_drop(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_creature_to_hand(P0, "Black One-Drop", 1, 1)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id()
    }

    /// CR 601.2f + CR 608.2n: Dark Ritual goes to the graveyard as it
    /// resolves, so a creature costing `{1}` less for each instant and
    /// sorcery card there costs `{3}{U}` after it, not `{4}{U}`. On a Swamp
    /// and an Island with two instants in the graveyard, only Dark Ritual
    /// pays that, so it is kept though Duress is payable now.
    #[test]
    fn the_ritual_in_the_graveyard_reduces_a_follow_up_that_counts_it() {
        let verdict = graveyard_reduced_board(1, 1, 2, false, |scenario| {
            vec![scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Duress",
                    false,
                    "Target opponent discards a card.",
                )
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id()]
        });
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// CR 601.2f + CR 608.2n: with three instants in the graveyard the
    /// creature costs `{3}{U}` now and `{2}{U}` after Dark Ritual. Three
    /// Swamps and an Island pay it now, so Dark Ritual is rejected; with a
    /// `{B}` creature as well the lands pay only one of the two, so it is
    /// kept; four Swamps and an Island pay both, so it is rejected. Two
    /// Swamps and two Islands pay one copy of the creature now and, at
    /// `{2}{U}` each after Dark Ritual, two with it, so it is kept.
    #[test]
    fn a_follow_up_payable_now_is_priced_before_the_ritual_reduces_it() {
        assert_rejected(
            graveyard_reduced_board(3, 1, 3, true, |_| Vec::new()),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            graveyard_reduced_board(3, 1, 3, true, |scenario| vec![black_one_drop(scenario)]),
            "ritual_sink_present",
        );
        assert_rejected(
            graveyard_reduced_board(4, 1, 3, true, |scenario| vec![black_one_drop(scenario)]),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            graveyard_reduced_board(2, 2, 3, true, |scenario| {
                vec![graveyard_reduced_creature(scenario)]
            }),
            "ritual_sink_present",
        );
    }

    /// CR 702.117a: surge needs another spell cast this turn, and Dark
    /// Ritual is one. A `{4}{R}` sorcery with surge `{1}{R}` is out of reach
    /// on a Swamp and a Mountain, and surged after Dark Ritual for `{1}{R}`,
    /// so the ritual is kept.
    #[test]
    fn a_surge_cost_the_ritual_unlocks_keeps_it() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Red);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let surger = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Surger",
                false,
                "Surge {1}{R}\nTarget player loses 3 life.",
            )
            .with_mana_cost(cost(4, vec![ManaCostShard::Red]))
            .id();
        let state = scenario.build().state().clone();
        assert!(
            effective_keyword_instances(&state, surger, KeywordKind::Unknown)
                .iter()
                .any(|keyword| matches!(keyword, Keyword::Surge(_))),
            "reach guard: surge parses"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 702.138a + CR 608.2n: a card in the graveyard with escape `{1}{B}`
    /// and three other cards to exile can't escape with two others there,
    /// and can once Dark Ritual joins them. On one Swamp Dark Ritual pays
    /// the escape, so it is kept; with one other card the escape stays out
    /// of reach, so it is rejected.
    #[test]
    fn an_escape_the_ritual_s_card_completes_keeps_it() {
        let board = |spent: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..spent {
                scenario.add_spell_to_graveyard(P0, "Spent", false);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let escaper = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Escaper",
                    false,
                    "Target player loses 2 life.\nEscape—{1}{B}, Exile three other cards from your graveyard.",
                )
                .with_mana_cost(cost(2, vec![ManaCostShard::Black]))
                .id();
            let mut state = scenario.build().state().clone();
            engine::game::zones::remove_from_zone(&mut state, escaper, Zone::Hand, P0);
            engine::game::zones::add_to_zone(&mut state, escaper, Zone::Graveyard, P0);
            state.objects.get_mut(&escaper).unwrap().zone = Zone::Graveyard;
            assert!(
                effective_escape_data(&state, escaper).is_some(),
                "reach guard: escape parses"
            );
            verdict_offering(&state, ritual, &[])
        };
        assert_neutral(board(2), "ritual_sink_present");
        assert_rejected(board(1), "ritual_no_sink");
    }

    /// CR 702.66a + CR 608.2n: delve exiles graveyard cards to pay generic
    /// mana, and Dark Ritual is one more. A `{7}{U}` instant with delve and
    /// three cards in the graveyard costs `{4}{U}` now and `{3}{U}` after
    /// Dark Ritual, which a Swamp and an Island pay only with the ritual, so
    /// it is kept; with two cards it costs `{4}{U}` after the ritual, out of
    /// reach, so it is rejected.
    #[test]
    fn a_delve_card_counts_the_ritual_in_the_graveyard() {
        let board = |spent: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Blue);
            for _ in 0..spent {
                scenario.add_spell_to_graveyard(P0, "Spent", false);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let delver = scenario
                .add_spell_to_hand_from_oracle(P0, "Delver", true, "Delve\nDraw two cards.")
                .with_mana_cost(cost(7, vec![ManaCostShard::Blue]))
                .id();
            let state = scenario.build().state().clone();
            assert!(
                object_has_effective_keyword_kind(&state, delver, KeywordKind::Delve),
                "reach guard: delve parses"
            );
            verdict_offering(&state, ritual, &[])
        };
        assert_neutral(board(3), "ritual_sink_present");
        assert_rejected(board(2), "ritual_no_sink");
    }

    /// CR 601.2f: a cost increase that counts something, such as the cards
    /// in the AI's hand, can change once the ritual has resolved, so it
    /// varies spell costs; a fixed one does not.
    #[test]
    fn a_counted_cost_increase_varies_spell_costs() {
        let text = "This spell costs {1} more to cast for each card in your hand.\nTarget player loses 3 life.";
        let (state, _, spell) =
            black_sorcery_board(2, cost(2, vec![ManaCostShard::Black]), text, false, |_| {});
        assert!(state.objects[&spell]
            .static_definitions
            .iter_all()
            .any(varies_spell_costs));
        let fixed = StaticDefinition::new(StaticMode::ModifyCost {
            mode: CostModifyMode::Raise,
            amount: ManaCost::generic(1),
            spell_filter: None,
            dynamic_count: None,
            reach: CostReductionReach::SpillsToGeneric,
        });
        assert!(!varies_spell_costs(&fixed));
    }

    /// CR 601.2f + CR 715.3d: a pending `{2}` reduction for the AI's next
    /// creature spell names some spells, and whether a cast matches it is
    /// the engine's test, which pricing cannot reach. So the `{2}{B}`
    /// creature cast from exile after its `{2}{B}` Adventure is not priced,
    /// and Dark Ritual is kept on three Swamps rather than rejected for the
    /// reduction used up on the Adventure.
    #[test]
    fn a_filtered_one_shot_reduction_is_not_used_up_by_a_spell_it_skips() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let adventurer = scenario
            .add_creature_to_hand(P0, "Adventurer", 3, 3)
            .with_mana_cost(cost(2, vec![ManaCostShard::Black]))
            .id();
        let mut state = scenario.build().state().clone();
        give_adventure(
            &mut state,
            adventurer,
            cost(2, vec![ManaCostShard::Black]),
            CoreType::Sorcery,
        );
        state
            .pending_spell_cost_reductions
            .push(PendingSpellCostReduction {
                player: P0,
                amount: 2,
                spell_filter: Some(TargetFilter::Typed(
                    engine::types::ability::TypedFilter::creature(),
                )),
            });
        assert_eq!(
            display_spell_cost(&state, P0, adventurer),
            Some(cost(0, vec![ManaCostShard::Black])),
            "reach guard: the reduction prices the creature"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_cast(&state, adventurer)]),
            "ritual_sink_present",
        );
    }

    /// A stack of more than [`MAX_STACK_SCAN`] objects leaves the ritual
    /// unassessed before any board walk; a stack of that many is assessed.
    #[test]
    fn too_many_objects_on_the_stack_leave_the_ritual_unassessed() {
        use engine::types::ability::ResolvedAbility;
        use engine::types::game_state::{StackEntry, StackEntryKind};

        let board = |triggers: usize| {
            let spell_cost = cost(1, vec![ManaCostShard::Black]);
            let (mut state, ritual, spell) =
                black_sorcery_board(2, spell_cost, "Target player loses 2 life.", false, |_| {});
            let source = create_object(
                &mut state,
                CardId(78),
                OPPONENT,
                "Their Source".to_string(),
                Zone::Battlefield,
            );
            for _ in 0..triggers {
                let id = ObjectId(state.next_object_id);
                state.next_object_id += 1;
                let draw = Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                };
                state.stack.push_back(StackEntry {
                    id,
                    source_id: source,
                    controller: OPPONENT,
                    kind: StackEntryKind::TriggeredAbility {
                        source_id: source,
                        ability: Box::new(ResolvedAbility::new(draw, Vec::new(), source, OPPONENT)),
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
            let walks = BOARD_WALKS.with(std::cell::Cell::get);
            let verdict = verdict_offering(&state, ritual, &[offer_cast(&state, spell)]);
            (verdict, BOARD_WALKS.with(std::cell::Cell::get) - walks)
        };
        let (verdict, walks) = board(MAX_STACK_SCAN + 1);
        assert_neutral(verdict, "ritual_sink_unassessed");
        assert_eq!(walks, 0, "no board walk past the stack bound");
        let (verdict, _) = board(MAX_STACK_SCAN);
        assert_rejected(verdict, "ritual_sink_unneeded");
    }

    /// Dark Ritual and two `{6}{B}` delve creatures, both offered, on
    /// `swamps` Swamps with `spent` cards in the graveyard.
    fn delve_pair_board(swamps: usize, spent: usize) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        for _ in 0..spent {
            scenario.add_spell_to_graveyard(P0, "Spent", false);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let delvers: Vec<ObjectId> = (0..2)
            .map(|index| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, &format!("Delver {index}"), 5, 5, "Delve")
                    .with_mana_cost(cost(6, vec![ManaCostShard::Black]))
                    .id()
            })
            .collect();
        let state = scenario.build().state().clone();
        assert!(
            object_has_effective_keyword_kind(&state, delvers[0], KeywordKind::Delve),
            "reach guard: delve parses"
        );
        let offers: Vec<GameAction> = delvers.iter().map(|id| offer_cast(&state, *id)).collect();
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 702.66a: two delve cards share the graveyard's cards. Two `{6}{B}`
    /// creatures with delve cost fourteen together. Five Swamps and six cards
    /// in the graveyard make eleven, not fourteen; Dark Ritual leaves four
    /// Swamps and `{B}{B}{B}`, seven, and puts a seventh card in the
    /// graveyard, fourteen, so it is kept. Eight Swamps and the six cards pay
    /// both, and with five Swamps and two cards there both cost eleven after
    /// Dark Ritual (fourteen less three), beyond its reach of seven: each is
    /// rejected.
    #[test]
    fn delve_cards_in_a_set_share_the_graveyard() {
        assert_neutral(delve_pair_board(5, 6), "ritual_sink_present");
        assert_rejected(delve_pair_board(8, 6), "ritual_sink_unneeded");
        assert_rejected(delve_pair_board(5, 2), "ritual_sink_unneeded");
    }

    /// CR 702.66a + CR 601.2f: a delve card may exile the graveyard's cards
    /// that a creature costing `{1}` less for each instant and sorcery card
    /// there counts. With six instants there and eight Swamps and an Island,
    /// each is priced as if it had all six, `{B}` and `{U}`. The two aren't
    /// priced together, so Dark Ritual is kept: a stand-down, not a finding
    /// that the lands can't pay both.
    #[test]
    fn a_delve_card_beside_one_counting_the_graveyard_keeps_the_ritual() {
        let verdict = graveyard_reduced_board(8, 1, 6, true, |scenario| {
            vec![scenario
                .add_creature_to_hand_from_oracle(P0, "Delver", 5, 5, "Delve")
                .with_mana_cost(cost(6, vec![ManaCostShard::Black]))
                .id()]
        });
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// Dark Ritual on a Swamp and three lands that each tap for `{C}{C}`,
    /// with an instant in the graveyard, beside `other` and a `{6}{B}`
    /// creature costing `{1}` less for each instant and sorcery card there:
    /// `{5}{B}` now, `{4}{B}` after the ritual. Both are offered.
    fn colourless_lands_board(other: ManaCost) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        for index in 0..3 {
            scenario.add_land_from_oracle(P0, &format!("Pair Land {index}"), "{T}: Add {C}{C}.");
        }
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let reduced = scenario
            .add_creature_to_hand_from_oracle(P0, "Reduced", 5, 5, GRAVEYARD_REDUCED_TEXT)
            .with_mana_cost(cost(6, vec![ManaCostShard::Black]))
            .id();
        let other = scenario
            .add_spell_to_hand_from_oracle(P0, "Other", false, "Target player loses 1 life.")
            .with_mana_cost(other)
            .id();
        let state = scenario.build().state().clone();
        assert_eq!(
            display_spell_cost(&state, P0, reduced),
            Some(cost(5, vec![ManaCostShard::Black])),
            "reach guard: the graveyard reduces the creature"
        );
        let offers = [offer_cast(&state, reduced), offer_cast(&state, other)];
        verdict_offering(&state, ritual, &offers)
    }

    /// The sources make seven, and the ritual's reach by count is six. With
    /// a `{1}` sorcery the two cost seven now, more than that reach, and six
    /// after Dark Ritual; the lands pay the seven, so it is rejected. With a
    /// `{B}` sorcery instead the lands make only one `{B}`, so only Dark
    /// Ritual pays the two, and it is kept.
    #[test]
    fn a_set_costing_more_than_reach_before_the_ritual_is_probed_against_the_sources() {
        assert_rejected(
            colourless_lands_board(ManaCost::generic(1)),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            colourless_lands_board(cost(0, vec![ManaCostShard::Black])),
            "ritual_sink_present",
        );
    }

    /// CR 702.172a + CR 702.66a: every cast of a spree sorcery adds a mode's
    /// cost. A `{5}{B}` spree sorcery with delve and modes costing `{1}` and
    /// `{2}`, with four cards in the graveyard, costs `{B}` and a mode after
    /// Dark Ritual, which one Swamp reaches only with the ritual, so it is
    /// kept; with an empty graveyard it is out of reach, so it is rejected.
    #[test]
    fn a_spree_card_s_cost_after_the_ritual_keeps_it() {
        let board = |spent: usize| {
            let text = "Delve\nSpree\n+ {1} — Target player loses 1 life.\n+ {2} — Target player loses 2 life.";
            let (state, ritual, spell) = black_sorcery_board(
                1,
                cost(5, vec![ManaCostShard::Black]),
                text,
                false,
                |scenario| {
                    for _ in 0..spent {
                        scenario.add_spell_to_graveyard(P0, "Spent", false);
                    }
                },
            );
            assert!(
                object_has_effective_keyword_kind(&state, spell, KeywordKind::Delve)
                    && state.objects[&spell].has_keyword(&Keyword::Spree),
                "reach guard: delve and spree parse"
            );
            verdict_offering(&state, ritual, &[])
        };
        assert_neutral(board(4), "ritual_sink_present");
        assert_rejected(board(0), "ritual_no_sink");
    }

    /// CR 601.2f: a reduction an opponent has pending for their next
    /// creature spell is theirs, so it neither prices the AI's casts nor
    /// stands the pricing down; the AI's own `{2}` reduction for its next
    /// spell is used up by its first cast. A `{2}{W}` sorcery with
    /// flashback `{1}{B}` costs `{W}` and then `{1}{B}`: a Plains and a
    /// Swamp need Dark Ritual for both, and a Plains and two Swamps don't.
    #[test]
    fn an_opponent_s_filtered_reduction_does_not_stand_the_pricing_down() {
        let board = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::White);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let souls = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Lingering Souls",
                    false,
                    "Create two 1/1 white Spirit creature tokens with flying.\nFlashback {1}{B}",
                )
                .with_mana_cost(cost(2, vec![ManaCostShard::White]))
                .id();
            let mut state = scenario.build().state().clone();
            state.pending_spell_cost_reductions.extend([
                PendingSpellCostReduction {
                    player: OPPONENT,
                    amount: 2,
                    spell_filter: Some(TargetFilter::Typed(
                        engine::types::ability::TypedFilter::creature(),
                    )),
                },
                PendingSpellCostReduction {
                    player: P0,
                    amount: 2,
                    spell_filter: None,
                },
            ]);
            verdict_offering(&state, ritual, &[offer_cast(&state, souls)])
        };
        assert_neutral(board(1), "ritual_sink_present");
        assert_rejected(board(2), "ritual_sink_unneeded");
    }

    /// CR 601.2f: pricing a follow-up cast uses up the AI's one-shot
    /// reduction on the copy it reads, and puts it back after. With spells
    /// costing `{1}` less and `{1}` off the AI's next spell, a `{1}{B}`
    /// sorcery with kicker `{2}` and flashback `{1}{B}` costs `{B}`, kicked
    /// `{1}{B}`, and `{B}` then `{B}` cast again from the graveyard: two
    /// Swamps pay each, so Dark Ritual is rejected.
    #[test]
    fn a_one_shot_reduction_a_follow_up_uses_up_still_prices_the_card_s_other_casts() {
        let text = "Kicker {2}\nTarget player loses 1 life.\nFlashback {1}{B}";
        let (mut state, ritual, spell) =
            black_sorcery_board(2, cost(1, vec![ManaCostShard::Black]), text, true, |_| {});
        state
            .pending_spell_cost_reductions
            .push(PendingSpellCostReduction {
                player: P0,
                amount: 1,
                spell_filter: None,
            });
        assert_eq!(
            display_spell_cost(&state, P0, spell),
            Some(cost(0, vec![ManaCostShard::Black])),
            "reach guard: both reductions price the cast"
        );
        assert_rejected(
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)]),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.14a: the AI's own spell on the stack has its creature fight
    /// an opponent's, and a `{3}{G}` pump answers that. On a Swamp and a
    /// Forest only Dark Ritual pays the pump, so it is kept.
    #[test]
    fn a_pump_that_answers_the_ai_s_own_fight_keeps_the_ritual() {
        use engine::types::ability::{ResolvedAbility, TargetRef, TypedFilter};
        use engine::types::game_state::{StackEntry, StackEntryKind};

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Green);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Pump",
                true,
                "Target creature gets +3/+3 until end of turn.",
            )
            .with_mana_cost(cost(3, vec![ManaCostShard::Green]));
        let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
        let foe = scenario.add_creature(P1, "Foe", 3, 3).id();
        let mut state = scenario.build().state().clone();
        let fight = create_object(
            &mut state,
            CardId(79),
            AI,
            "Our Fight".to_string(),
            Zone::Stack,
        );
        let creature = TargetFilter::Typed(TypedFilter::creature());
        state.stack.push_back(StackEntry {
            id: fight,
            source_id: fight,
            controller: AI,
            kind: StackEntryKind::Spell {
                ability: Some(Box::new(ResolvedAbility::new(
                    Effect::Fight {
                        target: creature.clone(),
                        subject: creature,
                    },
                    vec![TargetRef::Object(bear), TargetRef::Object(foe)],
                    fight,
                    AI,
                ))),
                card_id: CardId(79),
                casting_variant: Default::default(),
                actual_mana_spent: 0,
            },
        });
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// A `{B}` sorcery with flashback `{B}` in the AI's graveyard. Casting it
    /// moves it, so a delve card cast beside it can't exile it.
    fn flashback_in_graveyard(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Flashback Spell",
                false,
                "Target player loses 1 life.\nFlashback {B}",
            )
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .with_keyword(Keyword::Flashback(FlashbackCost::Mana(cost(
                0,
                vec![ManaCostShard::Black],
            ))))
            .id()
    }

    /// Dark Ritual on `swamps` Swamps beside `delvers` `{6}{B}` delve
    /// creatures and a `{B}` flashback sorcery that is one of six cards in
    /// the graveyard, all offered.
    fn delve_beside_flashback_board(swamps: usize, delvers: usize) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        for _ in 0..5 {
            scenario.add_spell_to_graveyard(P0, "Spent", false);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let flashback = flashback_in_graveyard(&mut scenario);
        let mut offered: Vec<ObjectId> = (0..delvers)
            .map(|index| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, &format!("Delver {index}"), 5, 5, "Delve")
                    .with_mana_cost(cost(6, vec![ManaCostShard::Black]))
                    .id()
            })
            .collect();
        let mut state = scenario.build().state().clone();
        engine::game::zones::remove_from_zone(&mut state, flashback, Zone::Hand, P0);
        engine::game::zones::add_to_zone(&mut state, flashback, Zone::Graveyard, P0);
        state.objects.get_mut(&flashback).unwrap().zone = Zone::Graveyard;
        assert_eq!(
            state.graveyard_of(P0).len(),
            6,
            "reach guard: six cards there"
        );
        offered.push(flashback);
        let offers: Vec<GameAction> = offered.iter().map(|id| offer_cast(&state, *id)).collect();
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 702.66a + CR 702.34a: a flashback sorcery cast from the graveyard
    /// leaves it, so the delve cards cast beside it have five cards there,
    /// not six. Two `{6}{B}` delve creatures and the `{B}` flashback cost
    /// fifteen, ten with five cards delved: nine Swamps don't pay that, and
    /// with Dark Ritual's card one more is delved and the ritual pays the
    /// nine, so it is kept. One delve creature and the flashback cost eight,
    /// three with five delved: two Swamps don't pay that, and Dark Ritual
    /// does, so it is kept.
    #[test]
    fn a_set_s_card_in_the_graveyard_is_not_delve_fuel() {
        assert_neutral(delve_beside_flashback_board(9, 2), "ritual_sink_present");
        assert_neutral(delve_beside_flashback_board(2, 1), "ritual_sink_present");
    }

    /// CR 702.66a + CR 608.2n: a delve instant cast first resolves into the
    /// graveyard, where the second can exile it. Two `{7}{U}` delve instants
    /// cost sixteen; with six cards in the graveyard, Dark Ritual's card and
    /// the first instant, eight are delved, and the eight left fit the
    /// ritual's reach on two Islands and four Swamps, while the lands pay
    /// six: it is kept.
    #[test]
    fn a_delve_instant_cast_first_feeds_the_next() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Blue);
        }
        for _ in 0..4 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        for _ in 0..6 {
            scenario.add_spell_to_graveyard(P0, "Spent", false);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let instants: Vec<ObjectId> = (0..2)
            .map(|index| {
                scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        &format!("Delve Instant {index}"),
                        true,
                        "Delve\nDraw two cards.",
                    )
                    .with_mana_cost(cost(7, vec![ManaCostShard::Blue]))
                    .id()
            })
            .collect();
        let state = scenario.build().state().clone();
        let offers: Vec<GameAction> = instants.iter().map(|id| offer_cast(&state, *id)).collect();
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 702.172a + CR 702.66a: delve pays a spree mode's generic mana too.
    /// A `{1}{B}` spree sorcery with delve and one `{4}` mode costs `{5}{B}`
    /// with the mode; with two cards in the graveyard and Dark Ritual's card,
    /// three are delved, and the `{2}{B}` left is what Dark Ritual makes on
    /// one Swamp, so it is kept.
    #[test]
    fn delve_pays_a_spree_mode_s_generic_mana() {
        let text = "Delve\nSpree\n+ {4} — Target player loses 2 life.";
        let (state, ritual, spell) = black_sorcery_board(
            1,
            cost(1, vec![ManaCostShard::Black]),
            text,
            false,
            |scenario| {
                for _ in 0..2 {
                    scenario.add_spell_to_graveyard(P0, "Spent", false);
                }
            },
        );
        assert!(
            state.objects[&spell].has_keyword(&Keyword::Spree),
            "reach guard: spree parses"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 702.172a + CR 601.2f: a reduction applies to the total cost, a
    /// spree mode's included. A `{1}{B}` spree sorcery costing `{2}` less
    /// for each instant and sorcery card in the graveyard, with one `{3}`
    /// mode and none there, costs `{4}{B}`; once Dark Ritual is there it
    /// costs `{2}{B}`, which Dark Ritual makes on one Swamp. The reduction
    /// leaves the card's own cost at `{B}` with some to spare, so the mode's
    /// price is not known, and Dark Ritual is kept.
    #[test]
    fn a_spree_mode_a_reduction_may_also_take_keeps_the_ritual() {
        let text = "This spell costs {2} less to cast for each instant and sorcery card in your graveyard.\nSpree\n+ {3} — Target player loses 2 life.";
        let (state, ritual, spell) =
            black_sorcery_board(1, cost(1, vec![ManaCostShard::Black]), text, false, |_| {});
        assert!(
            state.objects[&spell].has_keyword(&Keyword::Spree),
            "reach guard: spree parses"
        );
        assert_eq!(
            display_spell_cost(&state, P0, spell),
            Some(cost(1, vec![ManaCostShard::Black])),
            "reach guard: nothing reduces it yet"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    const SAILOR_TEXT: &str = "Flying\nFlash\n{3}{U}: Draw a card.";

    /// Dark Ritual in the AI's precombat main phase on `swamps` Swamps and
    /// `islands` Islands beside the cards `stage` adds, each offered as a
    /// cast: the state, the ritual, and those offers.
    fn mixed_land_board(
        swamps: usize,
        islands: usize,
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> (GameState, ObjectId, Vec<GameAction>) {
        land_board(
            &[(ManaColor::Black, swamps), (ManaColor::Blue, islands)],
            stage,
        )
    }

    /// [`mixed_land_board`] on `lands`, so many basic lands of each colour.
    fn land_board(
        lands: &[(ManaColor, usize)],
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> (GameState, ObjectId, Vec<GameAction>) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for &(color, count) in lands {
            for _ in 0..count {
                scenario.add_basic_land(P0, color);
            }
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let cards = stage(&mut scenario);
        let state = scenario.build().state().clone();
        let offers = cards.iter().map(|card| offer_cast(&state, *card)).collect();
        (state, ritual, offers)
    }

    fn has_activated_ability(state: &GameState, card: ObjectId) -> bool {
        state.objects[&card]
            .abilities
            .iter()
            .any(|ability| ability.kind == AbilityKind::Activated)
    }

    /// Spectral Sailor, a `{U}` creature with "`{3}{U}`: Draw a card.", on
    /// `swamps` Swamps and `islands` Islands beside Dark Ritual.
    fn sailor_verdict(swamps: usize, islands: usize) -> PolicyVerdict {
        let mut sailor = None;
        let (state, ritual, offers) = mixed_land_board(swamps, islands, |scenario| {
            let id = scenario
                .add_creature_to_hand_from_oracle(P0, "Spectral Sailor", 1, 1, SAILOR_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Blue]))
                .id();
            sailor = Some(id);
            vec![id]
        });
        assert!(
            has_activated_ability(&state, sailor.unwrap()),
            "reach guard: the draw ability parses"
        );
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 602.2 + CR 113.6: a permanent's ability can be paid for once it
    /// is on the battlefield, beside its cast. Spectral Sailor and its
    /// ability cost `{3}{U}{U}`. On two Swamps and two Islands only Dark
    /// Ritual pays that, so it is kept. On a Swamp and an Island it is
    /// beyond the ritual's reach of four. On three Swamps and two Islands
    /// the lands pay it, and two activations cost nine, beyond seven. On
    /// five Swamps and three Islands two activations cost nine, within ten,
    /// which only Dark Ritual pays.
    #[test]
    fn a_permanent_s_ability_after_its_cast_keeps_the_ritual() {
        assert_neutral(sailor_verdict(2, 2), "ritual_sink_present");
        assert_rejected(sailor_verdict(1, 1), "ritual_sink_unneeded");
        assert_rejected(sailor_verdict(3, 2), "ritual_sink_unneeded");
        assert_neutral(sailor_verdict(5, 3), "ritual_sink_present");
    }

    /// CR 302.6 + CR 702.10c: a creature's `{T}` ability can't be activated
    /// the turn it comes under the AI's control unless it has haste, and a
    /// noncreature permanent has no summoning sickness. A `{U}` creature
    /// with "`{3}{U}`, `{T}`: Draw a card." on two Swamps and two Islands
    /// doesn't keep Dark Ritual; with haste, or as an artifact, it does.
    #[test]
    fn a_tap_ability_after_the_cast_needs_haste_on_a_creature() {
        const TAP_DRAW: &str = "{3}{U}, {T}: Draw a card.";
        let verdict = |make: &dyn Fn(&mut GameScenario) -> ObjectId| {
            let mut card = None;
            let (state, ritual, offers) = mixed_land_board(2, 2, |scenario| {
                let id = make(scenario);
                card = Some(id);
                vec![id]
            });
            assert!(
                has_activated_ability(&state, card.unwrap()),
                "reach guard: the tap ability parses"
            );
            verdict_offering(&state, ritual, &offers)
        };
        let blue = || cost(0, vec![ManaCostShard::Blue]);
        assert_rejected(
            verdict(&|scenario| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, "Seer", 1, 1, TAP_DRAW)
                    .with_mana_cost(blue())
                    .id()
            }),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            verdict(&|scenario| {
                scenario
                    .add_creature_to_hand_from_oracle(
                        P0,
                        "Seer",
                        1,
                        1,
                        &format!("Haste\n{TAP_DRAW}"),
                    )
                    .with_mana_cost(blue())
                    .id()
            }),
            "ritual_sink_present",
        );
        assert_neutral(
            verdict(&|scenario| {
                scenario
                    .add_artifact_to_hand_from_oracle(P0, "Lens", TAP_DRAW)
                    .with_mana_cost(blue())
                    .id()
            }),
            "ritual_sink_present",
        );
    }

    /// CR 118.7: an activation cost reduction may bring Spectral Sailor's
    /// ability within reach, so beside one Dark Ritual is kept on a Swamp
    /// and an Island, where it is otherwise rejected.
    #[test]
    fn an_activation_cost_reduction_keeps_the_ritual() {
        let mut sailor = None;
        let (state, ritual, offers) = mixed_land_board(1, 1, |scenario| {
            scenario.add_artifact_from_oracle(
                P0,
                "Reducer",
                "Activated abilities of creatures you control cost {1} less to activate.",
            );
            let id = scenario
                .add_creature_to_hand_from_oracle(P0, "Spectral Sailor", 1, 1, SAILOR_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Blue]))
                .id();
            sailor = Some(id);
            vec![id]
        });
        assert!(
            state
                .battlefield
                .iter()
                .any(|id| state.objects[id].static_definitions.iter_all().any(
                    |definition| matches!(
                        definition.mode,
                        StaticMode::ReduceAbilityCost {
                            mode: CostModifyMode::Reduce,
                            ..
                        }
                    )
                )),
            "reach guard: the reduction parses"
        );
        assert!(has_activated_ability(&state, sailor.unwrap()));
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 702.29a + CR 702.66a: a card cycled from hand goes to the
    /// graveyard, where a delve creature cast after it can exile it. With
    /// one card there and six Swamps, a `{6}{B}` delve creature and a land
    /// with "Cycling {4}" cost ten before Dark Ritual; after it, with the
    /// ritual and the cycled land there, they cost eight, its reach, so it
    /// is kept.
    #[test]
    fn a_card_cycled_before_a_delve_spell_is_fuel() {
        let verdict = off_battlefield_board(
            6,
            |scenario| {
                scenario.add_spell_to_graveyard(P0, "Spent", false);
                let delver = scenario
                    .add_creature_to_hand_from_oracle(P0, "Delver", 5, 5, "Delve")
                    .with_mana_cost(cost(6, vec![ManaCostShard::Black]))
                    .id();
                let mut land = scenario.add_land_to_hand(P0, "Moor");
                land.from_oracle_text("Cycling {4}");
                vec![delver, land.id()]
            },
            true,
        );
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// CR 404.1 + CR 702.66a: a card cast from an opponent's graveyard
    /// leaves theirs, not the AI's. A `{6}{B}` delve creature with two cards
    /// in the AI's graveyard and a `{3}` instant the AI may cast from its
    /// opponent's graveyard cost eight together, which eight Swamps pay, so
    /// Dark Ritual is rejected. Taking the opponent's card from the AI's
    /// graveyard would leave one card to delve, and nine to pay.
    #[test]
    fn a_card_in_an_opponent_s_graveyard_takes_no_delve_fuel() {
        use engine::types::ability::{CardPlayMode, PlayFromExileProvenance};
        use engine::types::statics::CastFrequency;
        use engine::types::zones::EtbTapState;

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..8 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        for _ in 0..2 {
            scenario.add_spell_to_graveyard(P0, "Spent", false);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let delver = scenario
            .add_creature_to_hand_from_oracle(P0, "Delver", 5, 5, "Delve")
            .with_mana_cost(cost(6, vec![ManaCostShard::Black]))
            .id();
        let borrowed = scenario
            .add_spell_to_graveyard(P1, "Borrowed", true)
            .with_ability(Effect::Draw {
                count: QuantityExpr::Fixed { value: 1 },
                target: TargetFilter::Controller,
            })
            .with_mana_cost(generic_cost(3))
            .id();
        let mut state = scenario.build().state().clone();
        state
            .objects
            .get_mut(&borrowed)
            .unwrap()
            .casting_permissions
            .push(CastingPermission::PlayFromExile {
                graveyard_replacement: None,
                provenance: PlayFromExileProvenance::Impulse,
                mode: CardPlayMode::Cast,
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
        assert!(
            spell_objects_available_to_cast(&state, P0).contains(&borrowed),
            "reach guard: the AI may cast the opponent's card"
        );
        let offers = [offer_cast(&state, delver), offer_cast(&state, borrowed)];
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.172a + CR 702.66a: delve pays only generic mana, so a dearer
    /// spree mode may cost less once delved. A `{1}{B}` spree sorcery with
    /// delve and modes costing `{B}{B}{B}` and `{4}`, with two cards in the
    /// graveyard and Dark Ritual's card, costs `{B}{B}{B}{B}` with the first,
    /// beyond Dark Ritual's reach of three on one Swamp, and `{2}{B}` with
    /// the second, within it, so it is kept.
    #[test]
    fn a_spree_mode_with_more_generic_mana_may_delve_cheaper() {
        let text = "Delve\nSpree\n+ {B}{B}{B} — Target player loses 1 life.\n+ {4} — Target player loses 2 life.";
        let (state, ritual, spell) = black_sorcery_board(
            1,
            cost(1, vec![ManaCostShard::Black]),
            text,
            false,
            |scenario| {
                for _ in 0..2 {
                    scenario.add_spell_to_graveyard(P0, "Spent", false);
                }
            },
        );
        assert!(
            state.objects[&spell].has_keyword(&Keyword::Spree),
            "reach guard: spree parses"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 701.21a + CR 702.66a: a creature the ritual sacrifices goes to the
    /// graveyard, where a delve creature cast after it can exile it. A ritual
    /// that sacrifices a creature for `{B}{B}{B}`, on three Swamps beside a
    /// `{6}{B}` delve creature with an empty graveyard, leaves it costing
    /// five with the ritual and the creature there, its reach, so it is kept.
    #[test]
    fn a_creature_the_ritual_sacrifices_is_delve_fuel() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Offering",
                true,
                "As an additional cost to cast this spell, sacrifice a creature.\nAdd {B}{B}{B}.",
            )
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_creature(P0, "Fodder", 1, 1);
        scenario
            .add_creature_to_hand_from_oracle(P0, "Delver", 5, 5, "Delve")
            .with_mana_cost(cost(6, vec![ManaCostShard::Black]));
        let state = scenario.build().state().clone();
        assert!(
            matches!(
                state.objects[&ritual].additional_cost,
                Some(AdditionalCost::Required(_))
            ),
            "reach guard: the sacrifice parses"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 702.74a + CR 602.2: an evoked creature is on the battlefield until
    /// its sacrifice trigger resolves, so its abilities can be paid for
    /// beside the evoke cost, which is priced without them. A creature with
    /// "Evoke `{U}`" and "`{3}{U}`: Draw a card." keeps Dark Ritual on two
    /// Swamps and two Islands, whether its own `{6}{U}{U}` is beyond reach
    /// or its own `{3}{U}` is payable and too dear beside the ability.
    #[test]
    fn an_alternative_cast_of_a_permanent_with_an_ability_keeps_the_ritual() {
        let verdict = |own: ManaCost| {
            let mut evoker = None;
            let (state, ritual, offers) = mixed_land_board(2, 2, |scenario| {
                let id = scenario
                    .add_creature_to_hand_from_oracle(
                        P0,
                        "Evoker",
                        2,
                        2,
                        "Evoke {U}\n{3}{U}: Draw a card.",
                    )
                    .with_mana_cost(own)
                    .id();
                evoker = Some(id);
                vec![id]
            });
            assert!(
                !display_alternative_spell_casts(&state, P0, evoker.unwrap()).is_empty(),
                "reach guard: evoke is listed"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(
            verdict(cost(6, vec![ManaCostShard::Blue, ManaCostShard::Blue])),
            "ritual_sink_present",
        );
        assert_neutral(
            verdict(cost(3, vec![ManaCostShard::Blue])),
            "ritual_sink_present",
        );
    }

    /// CR 603.6a + CR 118.12: an enters trigger's "you may pay" is paid
    /// beside the cast. A `{U}` creature with "When this creature enters,
    /// you may pay `{3}{U}`. If you do, draw a card." costs `{3}{U}{U}` with
    /// the payment, which only Dark Ritual pays on two Swamps and two
    /// Islands, so it is kept.
    #[test]
    fn an_enters_payment_after_the_cast_keeps_the_ritual() {
        let (state, ritual, offers) = mixed_land_board(2, 2, |scenario| {
            vec![scenario
                .add_creature_to_hand_from_oracle(
                    P0,
                    "Payer",
                    1,
                    1,
                    "When this creature enters, you may pay {3}{U}. If you do, draw a card.",
                )
                .with_mana_cost(cost(0, vec![ManaCostShard::Blue]))
                .id()]
        });
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 702.6a: equip attaches to a creature the AI controls. A `{U}`
    /// Equipment with "Equip `{3}{U}`" keeps Dark Ritual on two Swamps and
    /// two Islands beside a creature, and not with none to equip.
    #[test]
    fn equip_after_the_cast_needs_a_creature() {
        let verdict = |creature: bool| {
            let (state, ritual, offers) = mixed_land_board(2, 2, |scenario| {
                if creature {
                    scenario.add_creature(P0, "Bearer", 2, 2);
                }
                vec![scenario
                    .add_artifact_to_hand_from_oracle(
                        P0,
                        "Blade",
                        "Equipped creature gets +1/+1.\nEquip {3}{U}",
                    )
                    .with_mana_cost(cost(0, vec![ManaCostShard::Blue]))
                    .id()]
            });
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_present");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// A creature with `text` cast for `mana_cost` on `lands` beside Dark
    /// Ritual, after `setup` and with `adjust` applied to the built state.
    fn activation_verdict(
        lands: &[(ManaColor, usize)],
        mana_cost: ManaCost,
        text: &str,
        setup: impl FnOnce(&mut GameScenario),
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        let mut card = None;
        let (mut state, ritual, offers) = land_board(lands, |scenario| {
            setup(scenario);
            let id = scenario
                .add_creature_to_hand_from_oracle(P0, "Activator", 1, 1, text)
                .with_mana_cost(mana_cost)
                .id();
            card = Some(id);
            vec![id]
        });
        assert!(
            has_activated_ability(&state, card.unwrap()),
            "reach guard: the ability parses"
        );
        adjust(&mut state);
        verdict_offering(&state, ritual, &offers)
    }

    const SPIKE_FEEDER_TEXT: &str = "This creature enters with two +1/+1 counters on it.\n{2}, Remove a +1/+1 counter from this creature: Put a +1/+1 counter on target creature.";

    /// CR 602.2 + CR 614.1c: a permanent's non-mana costs are paid from what
    /// it has once on the battlefield, not from the card in hand. Spike
    /// Feeder enters with two +1/+1 counters, and its `{2}` ability removes
    /// one; on a Swamp and two Forests beside an attack-ready Grizzly Bears,
    /// its cast and ability cost five, which only Dark Ritual pays, so it is
    /// kept. So does a `{1}{G}{G}` creature with "`{2}`, Sacrifice a
    /// creature", with no other creature to sacrifice.
    #[test]
    fn a_cost_the_entering_permanent_pays_doesn_t_stop_its_ability() {
        let lands = [(ManaColor::Black, 1), (ManaColor::Green, 2)];
        let green = || cost(1, vec![ManaCostShard::Green, ManaCostShard::Green]);
        let feeder = activation_verdict(
            &lands,
            green(),
            SPIKE_FEEDER_TEXT,
            |scenario| {
                scenario.add_creature(P0, "Grizzly Bears", 2, 2);
            },
            |state| {
                let battlefield = state.battlefield.clone();
                for id in battlefield {
                    state.objects.get_mut(&id).unwrap().summoning_sick = false;
                }
            },
        );
        assert_neutral(feeder, "ritual_sink_present");
        let sacrifice = activation_verdict(
            &lands,
            green(),
            "{2}, Sacrifice a creature: You gain 2 life.",
            |_| {},
            |_| {},
        );
        assert_neutral(sacrifice, "ritual_sink_present");
    }

    /// CR 118.7: an activation cost increase makes Spectral Sailor's cast
    /// and ability cost seven on three Swamps and two Islands, which the
    /// lands don't pay, so Dark Ritual is kept; without it they pay five.
    #[test]
    fn an_activation_cost_increase_keeps_the_ritual() {
        let raised = activation_verdict(
            &[(ManaColor::Black, 3), (ManaColor::Blue, 2)],
            cost(0, vec![ManaCostShard::Blue]),
            SAILOR_TEXT,
            |scenario| {
                scenario.add_artifact_from_oracle(
                    P0,
                    "Tax",
                    "Activated abilities cost {2} more to activate unless they're mana abilities.",
                );
            },
            |state| {
                assert!(
                    state.battlefield.iter().any(|id| state.objects[id]
                        .static_definitions
                        .iter_all()
                        .any(|definition| matches!(
                            definition.mode,
                            StaticMode::ReduceAbilityCost {
                                mode: CostModifyMode::Raise,
                                ..
                            }
                        ))),
                    "reach guard: the increase parses"
                );
            },
        );
        assert_neutral(raised, "ritual_sink_present");
        assert_rejected(sailor_verdict(3, 2), "ritual_sink_unneeded");
    }

    /// CR 702.66a: a delve permanent's cast is priced as it will be after
    /// the ritual. A `{5}{B}` delve creature with "`{2}{U}{U}`: Draw a card."
    /// and four cards in the graveyard costs `{1}{B}` on a Swamp and two
    /// Islands, six with the ability, beyond Dark Ritual's reach of five;
    /// with Dark Ritual's card there it costs `{B}`, five with the ability,
    /// which only Dark Ritual pays, so it is kept.
    #[test]
    fn a_delve_permanent_s_ability_is_priced_after_the_ritual() {
        let verdict = activation_verdict(
            &[(ManaColor::Black, 1), (ManaColor::Blue, 2)],
            cost(5, vec![ManaCostShard::Black]),
            "Delve\n{2}{U}{U}: Draw a card.",
            |scenario| {
                for _ in 0..4 {
                    scenario.add_spell_to_graveyard(P0, "Spent", false);
                }
            },
            |_| {},
        );
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// CR 602.5d + CR 307.5: a sorcery-speed ability isn't activated on an
    /// opponent's end step, so a flash creature with "`{3}{U}`: Draw a card.
    /// Activate only as a sorcery." doesn't keep Dark Ritual on two Swamps
    /// and two Islands there, unless the board lets abilities be activated
    /// as an instant; in the AI's own main phase it does.
    #[test]
    fn a_sorcery_speed_ability_waits_for_the_main_phase() {
        const TEXT: &str = "Flash\n{3}{U}: Draw a card. Activate only as a sorcery.";
        let verdict = |end_step: bool, as_instant: bool| {
            activation_verdict(
                &[(ManaColor::Black, 2), (ManaColor::Blue, 2)],
                cost(0, vec![ManaCostShard::Blue]),
                TEXT,
                |scenario| {
                    if as_instant {
                        scenario
                            .add_artifact_from_oracle(P0, "Permission", "")
                            .with_static(StaticMode::ActivateAsInstant {
                                cost_category: CostCategory::ManaOnly,
                                keyword: None,
                            });
                    }
                },
                |state| {
                    if end_step {
                        opponent_end_step(state);
                    }
                },
            )
        };
        assert_rejected(verdict(true, false), "ritual_sink_unneeded");
        assert_neutral(verdict(true, true), "ritual_sink_present");
        assert_neutral(verdict(false, false), "ritual_sink_present");
    }

    /// CR 702.10c: a board that gives creatures haste lets a creature's
    /// "`{3}{U}`, `{T}`: Draw a card." be activated the turn it is cast, so
    /// it keeps Dark Ritual on two Swamps and two Islands.
    #[test]
    fn a_haste_grant_lets_a_tap_ability_follow_the_cast() {
        let verdict = activation_verdict(
            &[(ManaColor::Black, 2), (ManaColor::Blue, 2)],
            cost(0, vec![ManaCostShard::Blue]),
            "{3}{U}, {T}: Draw a card.",
            |scenario| {
                scenario.add_artifact_from_oracle(
                    P0,
                    "Banner",
                    "Creatures you control have haste.",
                );
            },
            |state| {
                assert!(
                    state.battlefield.iter().any(|id| state.objects[id]
                        .static_definitions
                        .iter_all()
                        .any(grants_haste)),
                    "reach guard: the haste grant parses"
                );
            },
        );
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// CR 107.3a: an `{X}` ability takes whatever the ritual adds, so a `{U}`
    /// creature with "`{X}`: This creature gets +X/+0 until end of turn."
    /// keeps Dark Ritual on a Swamp and an Island.
    #[test]
    fn an_x_ability_after_the_cast_keeps_the_ritual() {
        let verdict = activation_verdict(
            &[(ManaColor::Black, 1), (ManaColor::Blue, 1)],
            cost(0, vec![ManaCostShard::Blue]),
            "{X}: This creature gets +X/+0 until end of turn.",
            |_| {},
            |_| {},
        );
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// CR 602.5b: a `{U}` creature with "`{1}{U}`: Draw a card." on a Swamp
    /// and five Islands costs seven with three draws, which only Dark Ritual
    /// pays, so it is kept; activated no more than twice each turn, it costs
    /// five at most, which the lands pay.
    #[test]
    fn an_activation_limit_bounds_the_uses_after_the_cast() {
        let verdict = |text: &str| {
            activation_verdict(
                &[(ManaColor::Black, 1), (ManaColor::Blue, 5)],
                cost(0, vec![ManaCostShard::Blue]),
                text,
                |_| {},
                |_| {},
            )
        };
        assert_neutral(verdict("{1}{U}: Draw a card."), "ritual_sink_present");
        assert_rejected(
            verdict("{1}{U}: Draw a card. Activate no more than twice each turn."),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.9a + CR 702.66a: a card the ritual discards goes to the
    /// graveyard, where a delve creature cast after it can exile it. A
    /// ritual that discards a card for `{B}{B}{B}`, on three Swamps beside a
    /// `{6}{B}` delve creature, another card in hand and an empty graveyard,
    /// leaves it costing five with the ritual and the discarded card there,
    /// its reach, so it is kept.
    #[test]
    fn a_card_the_ritual_discards_is_delve_fuel() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Offering",
                true,
                "As an additional cost to cast this spell, discard a card.\nAdd {B}{B}{B}.",
            )
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_land_to_hand(P0, "Spare");
        scenario
            .add_creature_to_hand_from_oracle(P0, "Delver", 5, 5, "Delve")
            .with_mana_cost(cost(6, vec![ManaCostShard::Black]));
        let state = scenario.build().state().clone();
        assert!(
            matches!(
                state.objects[&ritual].additional_cost,
                Some(AdditionalCost::Required(_))
            ),
            "reach guard: the discard parses"
        );
        assert_neutral(verdict_offering(&state, ritual, &[]), "ritual_sink_present");
    }

    /// CR 702.27a: Capsize, `{1}{U}{U}` with buyback `{3}`, is cast bought
    /// back, then again: bought back twice and then plain it costs fifteen,
    /// with six blue. Six Islands and eight Swamps don't pay that and Dark
    /// Ritual does, so it is kept; seven Islands and eight Swamps do, and a
    /// third buyback is beyond the ritual's reach of seventeen, so it is
    /// rejected.
    #[test]
    fn every_buyback_cast_counts_toward_the_ritual() {
        let verdict = |islands: usize| {
            let (state, ritual, offers) = mixed_land_board(8, islands, |scenario| {
                let capsize = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Capsize",
                        true,
                        "Buyback {3}\nReturn target permanent to its owner's hand.",
                    )
                    .with_mana_cost(cost(1, vec![ManaCostShard::Blue, ManaCostShard::Blue]))
                    .id();
                vec![capsize]
            });
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(6), "ritual_sink_present");
        assert_rejected(verdict(7), "ritual_sink_unneeded");
    }

    /// CR 702.27a: a `{3}` sorcery with buyback `{1}` bought back eight
    /// times costs thirty-two, which thirty-three Swamps pay; a ninth cast
    /// for three more is left uncounted within the ritual's reach of
    /// thirty-five, so its price is not known and the ritual is kept. On
    /// thirty-two Swamps the ninth cast is beyond the reach of thirty-four,
    /// and the Swamps pay every counted total, so it is rejected.
    #[test]
    fn a_buyback_chain_past_eight_casts_keeps_the_ritual() {
        let verdict = |swamps: usize| {
            let text = "Buyback {1}\nTarget player loses 1 life.";
            let (state, ritual, spell) =
                black_sorcery_board(swamps, generic_cost(3), text, false, |_| {});
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(verdict(33), "ritual_sink_present");
        assert_rejected(verdict(32), "ritual_sink_unneeded");
    }

    /// CR 702.138a + CR 608.2n: an escaped instant goes back to the
    /// graveyard as it resolves and escapes again while there are two other
    /// cards to exile. A `{1}{B}` instant with escape `{1}{B}` and three
    /// cards in the graveyard, four with Dark Ritual's, is cast and escapes
    /// twice for six, which only Dark Ritual pays on four Swamps, so it is
    /// kept. With one card there it escapes once, four, so it is rejected.
    #[test]
    fn an_escaped_instant_escapes_again_while_there_is_fuel() {
        let verdict = |graveyard: usize| {
            let mut spell = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 4)], |scenario| {
                for _ in 0..graveyard {
                    scenario.add_spell_to_graveyard(P0, "Spent", false);
                }
                let id = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Drain",
                        true,
                        "Target player loses 1 life.\nEscape—{1}{B}, Exile two other cards from your graveyard.",
                    )
                    .with_mana_cost(cost(1, vec![ManaCostShard::Black]))
                    .id();
                spell = Some(id);
                vec![id]
            });
            assert!(
                effective_escape_data(&state, spell.unwrap()).is_some(),
                "reach guard: escape parses"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(3), "ritual_sink_present");
        assert_rejected(verdict(1), "ritual_sink_unneeded");
    }

    /// The static mode `text` parses to on an artifact.
    fn parsed_static_mode(text: &str) -> StaticMode {
        let mut scenario = GameScenario::new();
        let id = scenario.add_artifact_from_oracle(P0, "Source", text).id();
        let state = scenario.build().state().clone();
        let mode = state.objects[&id]
            .static_definitions
            .iter_all()
            .next()
            .map(|definition| definition.mode.clone());
        mode.expect("reach guard: the static parses")
    }

    /// Gives the AI `mode` until end of turn, as a resolved effect does.
    fn grant_static_mode_until_end_of_turn(state: &mut GameState, mode: StaticMode) {
        let source = *state.battlefield.front().expect("a land to grant from");
        state.add_transient_continuous_effect(
            source,
            P0,
            Duration::UntilEndOfTurn,
            TargetFilter::SpecificPlayer { id: P0 },
            vec![ContinuousModification::AddStaticMode { mode }],
            None,
        );
    }

    /// CR 611.2a + CR 118.7: an activation cost reduction an effect adds
    /// until end of turn may bring Spectral Sailor's ability within reach,
    /// so beside one Dark Ritual is kept on a Swamp and an Island, where it
    /// is otherwise rejected.
    #[test]
    fn an_activation_cost_reduction_an_effect_adds_keeps_the_ritual() {
        let mode = parsed_static_mode(
            "Activated abilities of creatures you control cost {1} less to activate.",
        );
        assert!(
            matches!(
                mode,
                StaticMode::ReduceAbilityCost {
                    mode: CostModifyMode::Reduce,
                    ..
                }
            ),
            "reach guard: the reduction parses"
        );
        let verdict = |granted: bool| {
            let mode = mode.clone();
            activation_verdict(
                &[(ManaColor::Black, 1), (ManaColor::Blue, 1)],
                cost(0, vec![ManaCostShard::Blue]),
                SAILOR_TEXT,
                |_| {},
                |state| {
                    if granted {
                        grant_static_mode_until_end_of_turn(state, mode);
                    }
                },
            )
        };
        assert_rejected(verdict(false), "ritual_sink_unneeded");
        assert_neutral(verdict(true), "ritual_sink_present");
    }

    /// CR 611.2a + CR 602.5d: an effect that lets abilities be activated
    /// as an instant until end of turn lets a sorcery-speed "`{3}{U}`: Draw
    /// a card." follow a flash creature's cast on an opponent's end step,
    /// so it keeps Dark Ritual on two Swamps and two Islands.
    #[test]
    fn an_effect_letting_abilities_be_activated_as_an_instant_keeps_the_ritual() {
        let verdict = |granted: bool| {
            activation_verdict(
                &[(ManaColor::Black, 2), (ManaColor::Blue, 2)],
                cost(0, vec![ManaCostShard::Blue]),
                "Flash\n{3}{U}: Draw a card. Activate only as a sorcery.",
                |_| {},
                |state| {
                    opponent_end_step(state);
                    if granted {
                        grant_static_mode_until_end_of_turn(
                            state,
                            StaticMode::ActivateAsInstant {
                                cost_category: CostCategory::ManaOnly,
                                keyword: None,
                            },
                        );
                    }
                },
            )
        };
        assert_rejected(verdict(false), "ritual_sink_unneeded");
        assert_neutral(verdict(true), "ritual_sink_present");
    }

    /// CR 118.7: an ability's own rider may change its cost. A `{3}`
    /// artifact with "`{3}`, `{T}`: Draw three cards. This ability costs
    /// `{1}` more to activate for each card in your hand." costs six with
    /// its ability before the rider, which six Swamps pay; the rider's price
    /// is not known, so Dark Ritual is kept. So it is with a rider that
    /// lowers the cost. Without a rider the six Swamps pay both, so it is
    /// rejected.
    #[test]
    fn an_ability_s_own_cost_rider_keeps_the_ritual() {
        let verdict = |text: &str, rider: Option<CostModifyMode>| {
            let mut stone = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 6)], |scenario| {
                let id = scenario
                    .add_artifact_to_hand_from_oracle(P0, "Stone", text)
                    .with_mana_cost(generic_cost(3))
                    .id();
                stone = Some(id);
                vec![id]
            });
            assert!(
                state.objects[&stone.unwrap()]
                    .abilities
                    .iter()
                    .any(|ability| ability.kind == AbilityKind::Activated
                        && ability
                            .cost_reduction
                            .as_ref()
                            .map(|reduction| &reduction.mode)
                            == rider.as_ref()),
                "reach guard: the ability and its rider parse"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(
            verdict(
                "{3}, {T}: Draw three cards. This ability costs {1} more to activate for each card in your hand.",
                Some(CostModifyMode::Raise),
            ),
            "ritual_sink_present",
        );
        assert_neutral(
            verdict(
                "{3}, {T}: Draw a card. This ability costs {1} less to activate for each legendary creature you control.",
                Some(CostModifyMode::Reduce),
            ),
            "ritual_sink_present",
        );
        assert_rejected(
            verdict("{3}, {T}: Draw three cards.", None),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.81a: Raven's Crime, a `{B}` sorcery with retrace, is cast from
    /// the graveyard by discarding a land card, and again for each land card
    /// left. With a Swamp out and two Swamps in hand it is cast twice, for
    /// `{B}{B}`, which only Dark Ritual pays, so it is kept; with one Swamp
    /// in hand it is cast once, which the Swamp out pays, so it is rejected.
    #[test]
    fn retrace_from_the_graveyard_recasts_toward_the_ritual() {
        let verdict = |land_cards: usize| {
            let mut crime = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                for _ in 0..land_cards {
                    scenario.add_land_to_hand(P0, "Swamp");
                }
                for _ in 0..2 {
                    scenario.add_card_to_hand(P1, "Held");
                }
                let mut card = scenario.add_spell_to_graveyard(P0, "Raven's Crime", false);
                card.from_oracle_text("Target player discards a card.\nRetrace");
                card.with_mana_cost(cost(0, vec![ManaCostShard::Black]));
                crime = Some(card.id());
                vec![card.id()]
            });
            assert!(
                object_has_effective_keyword_kind(&state, crime.unwrap(), KeywordKind::Retrace),
                "reach guard: retrace parses"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(2), "ritual_sink_present");
        assert_rejected(verdict(1), "ritual_sink_unneeded");
    }

    /// CR 702.138a + CR 608.2n: a `{1}{B}` instant with escape `{1}{B}`
    /// in the graveyard escapes, goes back there, and escapes again while
    /// there are two other cards to exile. With three other cards there,
    /// four with Dark Ritual's, it escapes twice for four, which only Dark
    /// Ritual pays on three Swamps, so it is kept; with two, three with
    /// Dark Ritual's, it escapes once, which the Swamps pay, so it is
    /// rejected.
    #[test]
    fn an_escaped_instant_in_the_graveyard_escapes_again() {
        let verdict = |others: usize| {
            let mut spell = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 3)], |scenario| {
                for _ in 0..others {
                    scenario.add_spell_to_graveyard(P0, "Spent", false);
                }
                let mut card = scenario.add_spell_to_graveyard(P0, "Drain", true);
                card.from_oracle_text(
                    "Target player loses 1 life.\nEscape—{1}{B}, Exile two other cards from your graveyard.",
                );
                card.with_mana_cost(cost(1, vec![ManaCostShard::Black]));
                spell = Some(card.id());
                vec![card.id()]
            });
            assert!(
                effective_escape_data(&state, spell.unwrap()).is_some(),
                "reach guard: escape parses"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(3), "ritual_sink_present");
        assert_rejected(verdict(2), "ritual_sink_unneeded");
    }

    /// CR 608.2n + CR 702.34a: a `{B}` sorcery cast from exile with an
    /// impulse permission goes to the graveyard as it resolves, and its
    /// flashback `{1}{B}` casts it again: three in all, which only Dark
    /// Ritual pays on two Swamps, so it is kept; three Swamps pay it, so it
    /// is rejected.
    #[test]
    fn a_card_cast_from_exile_is_recast_from_the_graveyard() {
        use engine::types::ability::{CardPlayMode, PlayFromExileProvenance};
        use engine::types::statics::CastFrequency;
        use engine::types::zones::EtbTapState;

        let verdict = |swamps: usize| {
            let mut spell = None;
            let (mut state, ritual, _) = land_board(&[(ManaColor::Black, swamps)], |scenario| {
                let mut card = scenario.add_spell_to_exile(P0, "Drain", false);
                card.from_oracle_text("Target player loses 1 life.\nFlashback {1}{B}");
                card.with_mana_cost(cost(0, vec![ManaCostShard::Black]));
                spell = Some(card.id());
                Vec::new()
            });
            let spell = spell.unwrap();
            state
                .objects
                .get_mut(&spell)
                .unwrap()
                .casting_permissions
                .push(CastingPermission::PlayFromExile {
                    graveyard_replacement: None,
                    provenance: PlayFromExileProvenance::Impulse,
                    mode: CardPlayMode::Cast,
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
            assert!(
                spell_objects_available_to_cast(&state, P0).contains(&spell),
                "reach guard: the AI may cast the exiled card"
            );
            assert!(
                matches!(
                    effective_flashback_cost(&state, spell),
                    Some(FlashbackCost::Mana(_))
                ),
                "reach guard: flashback parses"
            );
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(verdict(2), "ritual_sink_present");
        assert_rejected(verdict(3), "ritual_sink_unneeded");
    }

    /// CR 702.138a: an instant in the graveyard is cast from there for its
    /// escape cost, not its mana cost, each time it escapes. A `{6}{B}`
    /// instant with escape `{B}` and five other cards to exile, six with
    /// Dark Ritual's, escapes three times for `{B}{B}{B}`, which one Swamp
    /// doesn't pay, so the ritual is kept; with two other cards there it
    /// escapes once, which the Swamp pays, so it is rejected.
    #[test]
    fn each_escape_from_the_graveyard_costs_the_escape_cost() {
        let verdict = |others: usize| {
            let mut spell = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                for _ in 0..others {
                    scenario.add_spell_to_graveyard(P0, "Spent", false);
                }
                let mut card = scenario.add_spell_to_graveyard(P0, "Drain", true);
                card.from_oracle_text(
                    "Target player loses 1 life.\nEscape—{B}, Exile two other cards from your graveyard.",
                );
                card.with_mana_cost(cost(6, vec![ManaCostShard::Black]));
                spell = Some(card.id());
                vec![card.id()]
            });
            assert!(
                effective_escape_data(&state, spell.unwrap()).is_some(),
                "reach guard: escape parses"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(5), "ritual_sink_present");
        assert_rejected(verdict(2), "ritual_sink_unneeded");
    }

    /// CR 702.81a: a `{2}{B}` sorcery with retrace and ten land cards in
    /// hand is cast eight times for twenty-four, which twenty-five Swamps
    /// pay; a ninth cast for three more fits the ritual's reach of
    /// twenty-seven, so its price is not known and the ritual is kept. On
    /// twenty-four Swamps the ninth cast is beyond the reach of twenty-six,
    /// so it is rejected.
    #[test]
    fn a_retrace_chain_past_eight_casts_keeps_the_ritual_within_reach() {
        let verdict = |swamps: usize| {
            let text = "Target player loses 1 life.\nRetrace";
            let spell_cost = cost(2, vec![ManaCostShard::Black]);
            let (state, ritual, spell) =
                black_sorcery_board(swamps, spell_cost, text, false, |scenario| {
                    for _ in 0..10 {
                        scenario.add_land_to_hand(P0, "Swamp");
                    }
                });
            verdict_offering(&state, ritual, &[offer_cast(&state, spell)])
        };
        assert_neutral(verdict(25), "ritual_sink_present");
        assert_rejected(verdict(24), "ritual_sink_unneeded");
    }

    const THASSA_TEXT: &str = "Indestructible\nAs long as your devotion to blue is less than five, Thassa isn't a creature.\nAt the beginning of your end step, exile up to one other target creature you control, then return that card to the battlefield under your control.\n{3}{U}: Tap another target creature.";

    /// CR 115.1c + CR 701.26a: Thassa, Deep-Dwelling's "`{3}{U}`: Tap
    /// another target creature." taps another creature each time, so a
    /// second activation buys one more. Facing two creatures on four Swamps
    /// and two Islands, the lands pay one activation and Dark Ritual two, so
    /// it is kept; on six Swamps and two Islands the lands pay two, and a
    /// third costs twelve, beyond the ritual's reach of ten, and needs a
    /// third blue mana the two Islands and the ritual's black don't make, so
    /// it is rejected.
    #[test]
    fn a_tap_ability_on_another_target_keeps_the_ritual_for_one_more_use() {
        let verdict = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Blue);
                scenario.add_creature(P1, "Bear", 2, 2);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let thassa = scenario
                .add_creature_from_oracle(P0, "Thassa, Deep-Dwelling", 6, 5, THASSA_TEXT)
                .with_mana_cost(cost(3, vec![ManaCostShard::Blue]))
                .id();
            let state = scenario.build().state().clone();
            let abilities = &state.objects[&thassa].abilities;
            let index = abilities
                .iter()
                .position(|ability| {
                    ability.kind == AbilityKind::Activated
                        && collect_chain_effects(ability)
                            .into_iter()
                            .any(|effect| matches!(effect, Effect::SetTapState { .. }))
                })
                .expect("reach guard: the tap ability parses");
            verdict_offering(&state, ritual, &[offer_activation(thassa, index)])
        };
        assert_neutral(verdict(4), "ritual_sink_activation");
        assert_rejected(verdict(6), "ritual_sink_unneeded");
    }

    /// CR 115.1c: an effect that names a target may name another one each
    /// time, so its repeat adds to the first; one on its own source names
    /// the same permanent again. A keyword grant, a tap and a land becoming
    /// a creature add up on a target and not on the source; an equip moves
    /// its Equipment to one creature (CR 301.5c).
    #[test]
    fn an_effect_on_another_target_adds_up_and_one_on_its_source_does_not() {
        let adds_up = |text: &str| {
            let mut scenario = GameScenario::new();
            let id = scenario
                .add_creature_from_oracle(P0, "Source", 1, 1, text)
                .id();
            let state = scenario.build().state().clone();
            let ability = state.objects[&id]
                .abilities
                .iter()
                .find(|ability| ability.kind == AbilityKind::Activated && !is_mana_ability(ability))
                .cloned()
                .expect("reach guard: the ability parses");
            collect_chain_effects(&ability)
                .into_iter()
                .any(repeat_adds_to)
        };
        let cases = [
            (
                "{1}{W}: Target creature gains flying until end of turn.",
                true,
            ),
            (
                "{W}: This creature gains first strike until end of turn.",
                false,
            ),
            ("{3}{U}: Tap another target creature.", true),
            ("{1}: Untap this creature.", false),
            (
                "{2}: Target land becomes a 3/3 creature until end of turn. It's still a land.",
                true,
            ),
            (
                "{1}{U}: This creature becomes a 3/3 Elemental until end of turn.",
                false,
            ),
            ("Equip {1}", false),
        ];
        for (text, expected) in cases {
            assert_eq!(adds_up(text), expected, "{text}");
        }
    }

    const DURESS_TEXT: &str = "Target opponent reveals their hand. You choose a noncreature, nonland card from it. That player discards that card.";

    /// Dark Ritual on `swamps` Swamps beside a second Dark Ritual and the
    /// cards `stage` adds, the second ritual and the cards `stage` returns
    /// offered as casts.
    fn two_ritual_verdict(
        swamps: usize,
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> PolicyVerdict {
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, swamps)], |scenario| {
            let second = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let mut cards = vec![second];
            cards.extend(stage(scenario));
            cards
        });
        verdict_offering(&state, ritual, &offers)
    }

    fn add_duress(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_spell_to_hand_from_oracle(P0, "Duress", false, DURESS_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id()
    }

    /// A six-mana creature, which the engine doesn't offer on the lands.
    fn add_six_drop(scenario: &mut GameScenario, pips: ManaCostShard) -> ObjectId {
        scenario
            .add_creature_to_hand(P0, "Grave Titan", 6, 6)
            .with_mana_cost(cost(4, vec![pips, pips]))
            .id()
    }

    /// CR 106.4: the first Dark Ritual's mana pays for the second, and both
    /// together make six on two Swamps, which Grave Titan (`{4}{B}{B}`)
    /// costs: the first is kept beside Duress, and beside Grave Titan alone.
    /// With only Duress, which the Swamps pay, it is rejected; on a Swamp
    /// with nothing else in hand there is no sink.
    #[test]
    fn a_second_ritual_chains_into_a_sink_beyond_one() {
        assert_neutral(
            two_ritual_verdict(2, |scenario| {
                add_six_drop(scenario, ManaCostShard::Black);
                vec![add_duress(scenario)]
            }),
            "ritual_sink_present",
        );
        assert_neutral(
            two_ritual_verdict(2, |scenario| {
                add_six_drop(scenario, ManaCostShard::Black);
                Vec::new()
            }),
            "ritual_sink_present",
        );
        assert_rejected(
            two_ritual_verdict(2, |scenario| vec![add_duress(scenario)]),
            "ritual_sink_unneeded",
        );
        assert_rejected(two_ritual_verdict(1, |_| Vec::new()), "ritual_no_sink");
    }

    /// CR 106.4 + CR 601.2h: two Dark Rituals paid with both Swamps leave
    /// only black mana, so a `{4}{U}{U}` creature is no sink for them. On
    /// one Swamp the second is paid out of the first's `{B}{B}{B}`, which
    /// still leaves only black for a `{3}{U}{U}` creature.
    #[test]
    fn chained_rituals_pay_only_their_own_colours() {
        assert_rejected_at(
            two_ritual_verdict(2, |scenario| {
                add_six_drop(scenario, ManaCostShard::Blue);
                Vec::new()
            }),
            "ritual_no_sink",
            6,
        );
        assert_rejected_at(
            two_ritual_verdict(1, |scenario| {
                scenario
                    .add_creature_to_hand(P0, "Sphinx", 5, 5)
                    .with_mana_cost(cost(3, vec![ManaCostShard::Blue, ManaCostShard::Blue]));
                Vec::new()
            }),
            "ritual_no_sink",
            5,
        );
    }

    /// CR 605.3a + CR 113.6m: a card exiled from hand for `{B}` adds to Dark
    /// Ritual's mana. On two Swamps the pair reaches five, which a
    /// `{3}{B}{B}` creature costs, so the ritual is kept; beside Duress
    /// alone, which the Swamps pay, it is rejected.
    #[test]
    fn mana_from_a_card_exiled_from_hand_chains_with_the_ritual() {
        let verdict = |big: bool| {
            let mut guide = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 2)], |scenario| {
                let id = scenario
                    .add_creature_to_hand_from_oracle(
                        P0,
                        "Guide",
                        2,
                        2,
                        "Exile this card from your hand: Add {B}.",
                    )
                    .with_mana_cost(cost(5, vec![ManaCostShard::Black, ManaCostShard::Black]))
                    .id();
                guide = Some(id);
                // The engine offers Duress, not the five-mana creature.
                if big {
                    scenario
                        .add_creature_to_hand(P0, "Horror", 5, 5)
                        .with_mana_cost(cost(3, vec![ManaCostShard::Black, ManaCostShard::Black]));
                    Vec::new()
                } else {
                    vec![add_duress(scenario)]
                }
            });
            assert!(
                state.objects[&guide.unwrap()]
                    .abilities
                    .iter()
                    .any(is_hand_exile_mana_ability),
                "reach guard: the exile ability parses"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_present");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// A ritual whose output the card doesn't fix, castable with Dark
    /// Ritual's mana, may buy a `{4}{B}{B}` creature on a Swamp, so Dark
    /// Ritual is left unassessed; with nothing else to cast or activate
    /// there is no sink.
    #[test]
    fn a_chained_ritual_of_unknown_output_stands_the_veto_down() {
        let verdict = |creature: bool| {
            let mut other = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                let id = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Swell",
                        true,
                        "Add {B} for each Swamp you control.",
                    )
                    .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                    .id();
                other = Some(id);
                if creature {
                    add_six_drop(scenario, ManaCostShard::Black);
                }
                vec![id]
            });
            let other = &state.objects[&other.unwrap()];
            assert!(
                is_mana_producer_spell(other) && fixed_mana_output(&other.abilities).is_none(),
                "reach guard: the other ritual's output is not fixed"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_unassessed");
        assert_rejected(verdict(false), "ritual_no_sink");
    }

    /// CR 607.2a: an effect on a card exiled with its source names another
    /// card each time, so moving, casting, removing or moving counters from,
    /// exchanging control of or turning face up one adds up, alone or with a
    /// type beside it.
    #[test]
    fn an_effect_on_cards_exiled_with_the_source_adds_up() {
        use engine::types::ability::TypedFilter;

        let effect = |json: serde_json::Value| -> Effect {
            serde_json::from_value(json).expect("the effect deserializes")
        };
        let exiled = TargetFilter::ExiledBySource;
        let typed_exiled = TargetFilter::And {
            filters: vec![
                TargetFilter::Typed(TypedFilter::card()),
                TargetFilter::ExiledBySource,
            ],
        };
        for target in [exiled, typed_exiled] {
            assert!(target.is_context_ref() && target.references_exiled_by_source());
            let target = serde_json::to_value(&target).unwrap();
            let zone = serde_json::to_value(Zone::Hand).unwrap();
            let moved = effect(serde_json::json!({
                "type": "ChangeZone",
                "destination": zone,
                "target": target.clone(),
            }));
            let cast = effect(serde_json::json!({
                "type": "CastFromZone",
                "target": target.clone(),
            }));
            assert!(
                repeat_adds_to(&moved),
                "a card exiled with the source moved"
            );
            assert!(repeat_adds_to(&cast), "a card exiled with the source cast");
            let self_ref = serde_json::to_value(TargetFilter::SelfRef).unwrap();
            let removed = effect(serde_json::json!({
                "type": "RemoveCounter",
                "target": target.clone(),
            }));
            let exchanged = effect(serde_json::json!({
                "type": "ExchangeControl",
                "target_a": self_ref.clone(),
                "target_b": target.clone(),
            }));
            assert!(
                repeat_adds_to(&removed),
                "counters removed from a card exiled with the source"
            );
            assert!(
                repeat_adds_to(&exchanged),
                "control exchanged for a card exiled with the source"
            );
            let moved_off = effect(serde_json::json!({
                "type": "MoveCounters",
                "source": target.clone(),
                "target": self_ref.clone(),
            }));
            assert!(
                repeat_adds_to(&moved_off),
                "counters moved off a card exiled with the source"
            );
            let turned = effect(serde_json::json!({
                "type": "TurnFaceUp",
                "target": target,
            }));
            assert!(
                repeat_adds_to(&turned),
                "a card exiled with the source turned face up"
            );
        }
    }

    /// CR 601.2h: a ritual is chained only when the mana before it pays for
    /// it. On a Swamp, Dark Ritual reaches three, short of a `{3}{B}` ritual
    /// that adds six black, so a `{4}{B}` creature is beyond reach and
    /// there is no sink.
    #[test]
    fn a_ritual_beyond_what_the_mana_before_it_reaches_is_not_chained() {
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            scenario
                .add_creature_to_hand(P0, "Horror", 5, 5)
                .with_mana_cost(cost(4, vec![ManaCostShard::Black]));
            let big = scenario
                .add_spell_to_hand_from_oracle(P0, "Big Ritual", true, "Add {B}{B}{B}{B}{B}{B}.")
                .with_mana_cost(cost(3, vec![ManaCostShard::Black]))
                .id();
            vec![big]
        });
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            3,
        );
    }

    const DARK_PETITION_TEXT: &str = "Search your library for a card, put that card into your hand, then shuffle.\nSpell mastery — If there are two or more instant and/or sorcery cards in your graveyard, add {B}{B}{B}.";

    fn add_dark_petition(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Petition", false, DARK_PETITION_TEXT)
            .with_mana_cost(cost(3, vec![ManaCostShard::Black, ManaCostShard::Black]))
            .id()
    }

    /// CR 106.1 + CR 608.2c: a ritual whose spell also searches is cast for
    /// the card it finds, so Dark Petition on five Swamps beside Duress,
    /// which the Swamps pay, is no ritual to veto. Beside Dark Ritual on
    /// three Swamps it is a sink the ritual's mana reaches.
    #[test]
    fn a_ritual_that_also_does_something_else_is_no_pure_ritual() {
        let mut petition = None;
        let (state, _, offers) = land_board(&[(ManaColor::Black, 5)], |scenario| {
            let id = add_dark_petition(scenario);
            petition = Some(id);
            vec![add_duress(scenario)]
        });
        let petition = petition.unwrap();
        let card = &state.objects[&petition];
        assert!(
            is_ritual_parts(&card.card_types.core_types, &card.abilities)
                && !spell_only_adds_mana(card)
                && !is_mana_producer_spell(card),
            "reach guard: a ritual shape with a search"
        );
        assert_neutral(
            verdict_offering(&state, petition, &offers),
            "ritual_sink_na",
        );

        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 3)], |scenario| {
            add_dark_petition(scenario);
            Vec::new()
        });
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    /// CR 106.1: a spell that adds mana of any colours and draws a card is
    /// cast for the card too, so it is no ritual to veto.
    #[test]
    fn mana_with_a_draw_is_no_pure_ritual() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::End);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_basic_land(P0, ManaColor::Green);
        let spell = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Manamorphose",
                true,
                "Add two mana in any combination of colors.\nDraw a card.",
            )
            .with_mana_cost(cost(1, vec![ManaCostShard::RedGreen]))
            .id();
        let state = scenario.build().state().clone();
        let card = &state.objects[&spell];
        assert!(
            is_ritual_parts(&card.card_types.core_types, &card.abilities)
                && !spell_only_adds_mana(card),
            "reach guard: a ritual shape with a draw"
        );
        assert_neutral(verdict_offering(&state, spell, &[]), "ritual_sink_na");
    }

    /// What is on the stack beside Dark Ritual and Lightning Bolt on a Swamp
    /// and a Mountain.
    enum Pending {
        /// Mana Leak cast by the first player, targeting a spell of the
        /// second's.
        Leak(PlayerId, PlayerId),
        /// The AI's own trigger asking it to pay `{2}` as it resolves.
        PayTwo,
        /// A trigger of `controller`'s that draws a card unless its `tax`
        /// is paid.
        Unless {
            controller: PlayerId,
            tax: Box<engine::types::ability::UnlessPayModifier>,
        },
    }

    fn stack_payment_verdict(pending: Pending) -> PolicyVerdict {
        use engine::game::ability_utils::build_resolved_from_def_with_targets;
        use engine::types::ability::UnlessPayModifier;
        use engine::types::game_state::{StackEntry, StackEntryKind};

        let mut leak = None;
        let (mut state, ritual, offers) =
            land_board(&[(ManaColor::Black, 1), (ManaColor::Red, 1)], |scenario| {
                if let Pending::Leak(caster, _) = pending {
                    leak = Some(
                        scenario
                            .add_spell_to_hand_from_oracle(
                                caster,
                                "Mana Leak",
                                true,
                                "Counter target spell unless its controller pays {3}.",
                            )
                            .with_mana_cost(cost(1, vec![ManaCostShard::Blue]))
                            .id(),
                    );
                }
                let bolt = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Lightning Bolt",
                        true,
                        "Lightning Bolt deals 3 damage to any target.",
                    )
                    .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                    .id();
                vec![bolt]
            });
        let spell_entry = |id: ObjectId, controller: PlayerId, ability| StackEntry {
            id,
            source_id: id,
            controller,
            kind: StackEntryKind::Spell {
                ability,
                card_id: CardId(77),
                casting_variant: Default::default(),
                actual_mana_spent: 0,
            },
        };
        match pending {
            Pending::Leak(caster, target_controller) => {
                let target = create_object(
                    &mut state,
                    CardId(77),
                    target_controller,
                    "Target Spell".to_string(),
                    Zone::Stack,
                );
                state
                    .stack
                    .push_back(spell_entry(target, target_controller, None));
                let leak = leak.unwrap();
                state.players[caster.0 as usize]
                    .hand
                    .retain(|&id| id != leak);
                state.objects.get_mut(&leak).unwrap().zone = Zone::Stack;
                let definition = state.objects[&leak]
                    .abilities
                    .iter()
                    .find(|ability| ability.kind == AbilityKind::Spell)
                    .cloned()
                    .unwrap();
                let resolved = build_resolved_from_def_with_targets(
                    &definition,
                    leak,
                    caster,
                    vec![TargetRef::Object(target)],
                );
                assert!(
                    matches!(
                        &resolved.unless_pay,
                        Some(UnlessPayModifier {
                            cost: AbilityCost::Mana { .. },
                            payer: TargetFilter::ParentTargetController,
                        })
                    ),
                    "reach guard: the counter taxes its target's controller {:?}",
                    resolved.unless_pay
                );
                state
                    .stack
                    .push_back(spell_entry(leak, caster, Some(Box::new(resolved))));
            }
            Pending::PayTwo | Pending::Unless { .. } => {
                let controller = match &pending {
                    Pending::Unless { controller, .. } => *controller,
                    _ => AI,
                };
                let source = create_object(
                    &mut state,
                    CardId(78),
                    controller,
                    "Taxing Relic".to_string(),
                    Zone::Battlefield,
                );
                let trigger = match pending {
                    Pending::Unless { tax, .. } => {
                        let mut draw = ResolvedAbility::new(
                            Effect::Draw {
                                count: QuantityExpr::Fixed { value: 1 },
                                target: TargetFilter::Controller,
                            },
                            Vec::new(),
                            source,
                            controller,
                        );
                        draw.unless_pay = Some(*tax);
                        draw
                    }
                    _ => ResolvedAbility::new(
                        Effect::PayCost {
                            cost: AbilityCost::Mana {
                                cost: generic_cost(2),
                            },
                            scale: None,
                            payer: TargetFilter::Controller,
                        },
                        Vec::new(),
                        source,
                        AI,
                    ),
                };
                state.stack.push_back(StackEntry {
                    id: ObjectId(9_000),
                    source_id: source,
                    controller,
                    kind: StackEntryKind::TriggeredAbility {
                        source_id: source,
                        ability: Box::new(trigger),
                        condition: None,
                        trigger_event: None,
                        description: None,
                        source_name: "Taxing Relic".to_string(),
                        subject_match_count: None,
                        damage_total: None,
                        die_result: None,
                        provenance: None,
                    },
                });
            }
        }
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 117.1a + CR 608.2g + CR 118.12a: Lightning Bolt is castable on the
    /// lands, so Dark Ritual buys nothing for it, but an opponent's Mana
    /// Leak on a spell of the AI's, or a trigger of its own asking it to pay
    /// `{2}`, may take the ritual's mana as it resolves: the ritual is left
    /// unassessed. The AI's own Mana Leak on an opponent's spell asks the
    /// opponent, and the ritual is rejected.
    #[test]
    fn a_payment_the_stack_may_ask_of_the_ai_stands_the_veto_down() {
        assert_neutral(
            stack_payment_verdict(Pending::Leak(OPPONENT, AI)),
            "ritual_sink_unassessed",
        );
        assert_neutral(
            stack_payment_verdict(Pending::PayTwo),
            "ritual_sink_unassessed",
        );
        assert_rejected(
            stack_payment_verdict(Pending::Leak(AI, OPPONENT)),
            "ritual_sink_unneeded",
        );
    }

    /// CR 118.12a + CR 701.67a: "draw a card unless you waterbend {2}" may
    /// be paid with mana, and an opponent's "unless an opponent pays {2}"
    /// asks the AI, so either leaves Dark Ritual unassessed beside a
    /// Lightning Bolt the lands pay. The AI's own "unless an opponent pays"
    /// asks the opponent, and the ritual is rejected.
    #[test]
    fn a_waterbend_or_an_opponents_tax_on_the_stack_stands_the_veto_down() {
        let two = || AbilityCost::Mana {
            cost: generic_cost(2),
        };
        let unless =
            |controller: PlayerId, payer: TargetFilter, cost: AbilityCost| Pending::Unless {
                controller,
                tax: Box::new(engine::types::ability::UnlessPayModifier { cost, payer }),
            };
        assert_neutral(
            stack_payment_verdict(unless(
                AI,
                TargetFilter::Controller,
                AbilityCost::Waterbend {
                    cost: generic_cost(2),
                },
            )),
            "ritual_sink_unassessed",
        );
        assert_neutral(
            stack_payment_verdict(unless(OPPONENT, TargetFilter::Opponent, two())),
            "ritual_sink_unassessed",
        );
        assert_rejected(
            stack_payment_verdict(unless(AI, TargetFilter::Opponent, two())),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            stack_payment_verdict(unless(
                AI,
                TargetFilter::Controller,
                AbilityCost::Waterbend {
                    cost: ManaCost::NoCost,
                },
            )),
            "ritual_sink_unneeded",
        );
    }

    /// CR 106.4 + CR 601.2h: two Dark Rituals on a Swamp and an Island, the
    /// second paid with the first's mana, leave the Island untapped, so a
    /// `{4}{U}` creature is a sink at six and the first is kept. A
    /// `{4}{U}{U}` one needs a second blue the lands don't make.
    #[test]
    fn a_chain_spending_the_last_source_keeps_the_board_colours() {
        let verdict = |pips: Vec<ManaCostShard>| {
            let (state, ritual, offers) =
                land_board(&[(ManaColor::Black, 1), (ManaColor::Blue, 1)], |scenario| {
                    let second = scenario
                        .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                        .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                        .id();
                    scenario
                        .add_creature_to_hand(P0, "Sphinx", 5, 5)
                        .with_mana_cost(cost(4, pips));
                    vec![second]
                });
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(vec![ManaCostShard::Blue]), "ritual_sink_present");
        assert_rejected_at(
            verdict(vec![ManaCostShard::Blue, ManaCostShard::Blue]),
            "ritual_no_sink",
            6,
        );
    }

    /// CR 107.4e: a hybrid pip is paid only with a type it names. Out of
    /// `{B}{B}{B}`, a `{1}{B/R}` cost leaves `{B}`; `{1}{W/U}` can't be paid
    /// from it; `{B}{B/G}` and `{B/G}{B/R}` take two of it. A Phyrexian pip
    /// and an `{X}` aren't paid with exactly one mana, so neither is spent.
    #[test]
    fn spending_exactly_pays_hybrid_pips_only_with_a_type_they_name() {
        let spend = |pips: Vec<ManaCostShard>, generic: u32| {
            let mut supply = ManaSupply::default();
            supply.add(ManaType::Black, 3);
            let spent = supply.spend_exact(&cost(generic, pips));
            (spent, supply.0[ManaType::Black as usize])
        };
        assert_eq!(spend(vec![ManaCostShard::BlackRed], 1), (true, 1));
        assert_eq!(spend(vec![ManaCostShard::WhiteBlue], 1), (false, 3));
        assert_eq!(
            spend(vec![ManaCostShard::Black, ManaCostShard::BlackGreen], 0),
            (true, 1)
        );
        assert_eq!(
            spend(vec![ManaCostShard::BlackGreen, ManaCostShard::BlackRed], 0),
            (true, 1)
        );
        assert_eq!(spend(vec![ManaCostShard::PhyrexianBlack], 0), (false, 3));
        assert_eq!(spend(vec![ManaCostShard::X], 1), (false, 3));
        let mut mixed = ManaSupply::default();
        mixed.add(ManaType::Black, 1);
        mixed.add(ManaType::Red, 1);
        assert!(
            !mixed.spend_exact(&cost(
                0,
                vec![ManaCostShard::WhiteBlue, ManaCostShard::BlackRed]
            )),
            "{{W/U}} can't take what is left"
        );
        assert!(
            mixed.spend_exact(&cost(
                0,
                vec![ManaCostShard::BlackRed, ManaCostShard::BlackRed]
            )),
            "{{B/R}}{{B/R}} takes both"
        );
        assert_eq!(mixed, ManaSupply::default());
    }

    /// Den Protector, `{1}{G}` megamorph, turned face down onto the
    /// battlefield beside Dark Ritual on `lands`, with Duress when `duress`;
    /// the turn-face-up action and Duress are offered when the lands pay
    /// them.
    fn face_down_verdict(lands: &[(ManaColor, usize)], duress: bool) -> PolicyVerdict {
        let mut protector = None;
        let (mut state, ritual, mut offers) = land_board(lands, |scenario| {
            protector = Some(
                scenario
                    .add_creature_to_hand_from_oracle(P0, "Den Protector", 2, 1, "Megamorph {1}{G}")
                    .with_mana_cost(cost(1, vec![ManaCostShard::Green]))
                    .id(),
            );
            if duress {
                vec![add_duress(scenario)]
            } else {
                Vec::new()
            }
        });
        let protector = protector.unwrap();
        engine::game::morph::play_face_down(&mut state, AI, protector, &mut Vec::new())
            .expect("reach guard: it is played face down");
        let face_down = &state.objects[&protector];
        assert!(
            face_down.face_down
                && matches!(
                    turn_face_up_price(face_down),
                    ActionPrice::Mana(ref mana) if *mana == cost(1, vec![ManaCostShard::Green])
                ),
            "reach guard: face down, turned up for {{1}}{{G}}"
        );
        let forests = lands
            .iter()
            .any(|&(color, count)| color == ManaColor::Green && count > 0);
        if forests && lands.iter().map(|&(_, count)| count).sum::<usize>() >= 2 {
            offers.push(GameAction::TurnFaceUp {
                object_id: protector,
                x: 0,
            });
        }
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 116.2b + CR 702.37e: turning a face-down permanent face up is a
    /// sink. On a Swamp and a Forest, Duress and Den Protector's `{1}{G}`
    /// megamorph cost three together, beyond the lands and within Dark
    /// Ritual's four, so it is kept. On four Swamps and a Forest the lands
    /// pay both, and it is rejected. On a Swamp alone the ritual's
    /// `{B}{B}{B}` has no `{G}`, so there is no sink.
    #[test]
    fn turning_a_face_down_permanent_face_up_is_a_sink() {
        assert_neutral(
            face_down_verdict(&[(ManaColor::Black, 1), (ManaColor::Green, 1)], true),
            "ritual_sink_present",
        );
        assert_rejected(
            face_down_verdict(&[(ManaColor::Black, 4), (ManaColor::Green, 1)], true),
            "ritual_sink_unneeded",
        );
        assert_rejected_at(
            face_down_verdict(&[(ManaColor::Black, 1)], false),
            "ritual_no_sink",
            3,
        );
    }

    /// CR 116.2h + CR 702.143a: foretelling a card from hand costs `{2}`,
    /// which Dark Ritual's mana pays on a Swamp in the AI's own turn, though
    /// the card itself costs six: it is kept. Without foretell, or on an
    /// opponent's turn, when no card can be foretold, there is no sink.
    #[test]
    fn foretelling_a_card_in_the_ais_turn_is_a_sink() {
        let verdict = |foretell: bool, own_turn: bool| {
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                let text = if foretell {
                    "Foretell {1}{U}\nDraw three cards."
                } else {
                    "Draw three cards."
                };
                scenario
                    .add_spell_to_hand_from_oracle(P0, "Saw It Coming", true, text)
                    .with_mana_cost(cost(5, vec![ManaCostShard::Blue]));
                Vec::new()
            });
            if !own_turn {
                state.active_player = OPPONENT;
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true, true), "ritual_sink_special_action");
        assert_rejected_at(verdict(false, true), "ritual_no_sink", 3);
        assert_rejected_at(verdict(true, false), "ritual_no_sink", 3);
    }

    /// CR 116.2g + CR 116.2m: a companion waiting outside the game, or a
    /// Room with a locked door, may take Dark Ritual's mana in the AI's own
    /// main phase at a cost the engine reads only as it is paid, so the
    /// ritual is left unassessed. A companion already put into hand leaves
    /// nothing to buy.
    #[test]
    fn an_unpriced_special_action_leaves_the_ritual_unassessed() {
        use engine::game::deck_loading::DeckEntry;
        use engine::types::card::CardFace;
        use engine::types::display_only::DisplayOnly;
        use engine::types::player::CompanionInfo;

        let verdict = |companion: Option<bool>, room: bool| {
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                if room {
                    scenario
                        .add_enchantment_from_oracle(P0, "Bottomless Pool", "")
                        .with_subtypes(vec!["Room"]);
                }
                Vec::new()
            });
            if let Some(used) = companion {
                state.players[AI.0 as usize].companion = Some(CompanionInfo {
                    card: DeckEntry {
                        card: CardFace {
                            name: "Lurrus of the Dream-Den".to_string(),
                            ..Default::default()
                        },
                        count: 1,
                    },
                    used,
                    printing: DisplayOnly::default(),
                });
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_rejected_at(verdict(None, false), "ritual_no_sink", 3);
        assert_neutral(verdict(Some(false), false), "ritual_sink_unassessed");
        assert_rejected_at(verdict(Some(true), false), "ritual_no_sink", 3);
        assert_neutral(verdict(None, true), "ritual_sink_unassessed");
    }

    /// CR 601.2h: each chained ritual moves the reach by what it adds less
    /// what it costs. On a Swamp, Dark Ritual reaches three and a second one
    /// five, short of Grave Titan's six.
    #[test]
    fn a_chained_ritual_adds_its_net_mana_to_the_reach() {
        assert_rejected_at(
            two_ritual_verdict(1, |scenario| {
                add_six_drop(scenario, ManaCostShard::Black);
                Vec::new()
            }),
            "ritual_no_sink",
            5,
        );
    }

    /// CR 601.2h: on a Swamp, Dark Ritual leaves only `{B}{B}{B}`, which
    /// can't pay a `{1}{R}` ritual adding `{R}{R}{R}`, so that ritual isn't
    /// chained and a `{2}{R}{R}` sorcery stays beyond reach.
    #[test]
    fn a_ritual_is_chained_only_when_the_mana_left_pays_its_colours() {
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            let red = scenario
                .add_spell_to_hand_from_oracle(P0, "Red Ritual", true, "Add {R}{R}{R}.")
                .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Blaze", false, "You gain 4 life.")
                .with_mana_cost(cost(2, vec![ManaCostShard::Red, ManaCostShard::Red]));
            vec![red]
        });
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            3,
        );
    }

    /// Dark Ritual on a Swamp beside `guides` copies of a `{2}{R}` creature
    /// that exiles itself from hand for `{R}`.
    fn guide_verdict(guides: usize) -> PolicyVerdict {
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            for _ in 0..guides {
                scenario
                    .add_creature_to_hand_from_oracle(
                        P0,
                        "Simian Spirit Guide",
                        2,
                        2,
                        "Exile this card from your hand: Add {R}.",
                    )
                    .with_mana_cost(cost(2, vec![ManaCostShard::Red]));
            }
            Vec::new()
        });
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 113.6m + CR 605.3a: a card exiled from hand for mana can't also be
    /// cast. One Simian Spirit Guide's `{R}` can't fund its own `{2}{R}`
    /// cast, so Dark Ritual on a Swamp beside it has no sink; with two, one
    /// exiled pays the red of the other's cast, which Dark Ritual's mana
    /// buys, so it is kept.
    #[test]
    fn a_card_exiled_from_hand_for_mana_is_not_its_own_sink() {
        assert_rejected(guide_verdict(1), "ritual_no_sink");
        assert_neutral(guide_verdict(2), "ritual_sink_present");
    }

    /// CR 601.2h: a Swamp and Sol Ring count two sources but make three.
    /// Two Dark Rituals reach six by count, short of a `{5}{B}{B}` creature,
    /// and seven with what the sources make, so the first is kept.
    #[test]
    fn chained_rituals_are_weighed_again_with_what_the_sources_make() {
        assert_neutral(
            two_ritual_verdict(1, |scenario| {
                scenario.add_artifact_from_oracle(P0, "Sol Ring", "{T}: Add {C}{C}.");
                scenario
                    .add_creature_to_hand(P0, "Seven Drop", 7, 7)
                    .with_mana_cost(cost(5, vec![ManaCostShard::Black, ManaCostShard::Black]));
                Vec::new()
            }),
            "ritual_sink_present",
        );
    }

    /// CR 702.29a: cycling a card in hand is something an unknown-output
    /// ritual chained on Dark Ritual may buy, though `{5}` is beyond Dark
    /// Ritual's reach on a Swamp, so the ritual is left unassessed; without
    /// it there is no sink.
    #[test]
    fn an_activation_off_the_battlefield_is_live_for_an_unknown_burst() {
        let verdict = |cycling: bool| {
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                let swell = scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Swell",
                        true,
                        "Add {B} for each Swamp you control.",
                    )
                    .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                    .id();
                if cycling {
                    scenario
                        .add_land_to_hand(P0, "Moor")
                        .from_oracle_text("Cycling {5}");
                }
                vec![swell]
            });
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_unassessed");
        assert_rejected(verdict(false), "ritual_no_sink");
    }

    /// Dark Ritual on a Swamp beside a ritual whose output the card doesn't
    /// fix, offered, and the cards `stage` adds.
    fn unknown_burst_board(
        stage: impl FnOnce(&mut GameScenario),
    ) -> (GameState, ObjectId, Vec<GameAction>) {
        land_board(&[(ManaColor::Black, 1)], |scenario| {
            let swell = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Swell",
                    true,
                    "Add {B} for each Swamp you control.",
                )
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            stage(scenario);
            vec![swell]
        })
    }

    /// A card the seat holds for a combo is not cycled, so its cycling is
    /// not live for an unknown-output ritual chained on Dark Ritual, and
    /// there is no sink.
    #[test]
    fn a_held_card_off_the_battlefield_is_not_live_for_an_unknown_burst() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;

        let (mut state, ritual, offers) = unknown_burst_board(|scenario| {
            scenario
                .add_land_to_hand(P0, "Moor")
                .from_oracle_text("Cycling {5}");
        });
        create_object(
            &mut state,
            CardId(900),
            P0,
            "Other Piece".to_string(),
            Zone::Library,
        );
        crate::test_support::register_deck_lists(&mut state, None);
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unassessed",
        );
        let session = AiSession::from_game(&state)
            .with_combos(
                P0,
                vec![CatalogCombo {
                    id: "loop".to_string(),
                    cards: vec!["Moor".to_string(), "Other Piece".to_string()],
                }],
            )
            .with_rehearsals(
                P0,
                [(
                    "loop".to_string(),
                    Rehearsal::Wins {
                        with: Vec::new(),
                        cast: vec!["Moor".to_string()],
                        setup: Vec::new(),
                        makes: Vec::new(),
                        finish: Vec::new(),
                    },
                )],
            );
        let config = AiConfig::default();
        let mut context = AiContext::empty(&config.weights);
        context.pursuit = Arc::new(PursuitView::of(&session, P0));
        assert!(context.pursuit.holds(&state, P0, "Moor"), "reach guard");
        assert_rejected(
            verdict_offering_in(&state, ritual, &offers, &context),
            "ritual_no_sink",
        );
    }

    /// CR 116.2b: turning a face-down permanent face up for `{5}{G}` is
    /// beyond Dark Ritual's reach on a Swamp, but an unknown-output ritual
    /// chained on it may buy it, so the ritual is left unassessed; without
    /// it there is no sink.
    #[test]
    fn a_special_action_is_live_for_an_unknown_burst() {
        let verdict = |face_down: bool| {
            let mut protector = None;
            let (mut state, ritual, offers) = unknown_burst_board(|scenario| {
                if face_down {
                    protector = Some(
                        scenario
                            .add_creature_to_hand_from_oracle(
                                P0,
                                "Den Protector",
                                2,
                                1,
                                "Megamorph {5}{G}",
                            )
                            .id(),
                    );
                }
            });
            if let Some(protector) = protector {
                engine::game::morph::play_face_down(&mut state, AI, protector, &mut Vec::new())
                    .expect("reach guard: it is played face down");
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_unassessed");
        assert_rejected(verdict(false), "ritual_no_sink");
    }

    /// CR 601.2h: what is forced is taken out of a supply, and a choice
    /// between colours is left alone.
    #[test]
    fn spending_from_a_supply_takes_only_what_is_forced() {
        let supply = |pairs: &[(ManaType, u32)]| {
            let mut supply = ManaSupply::default();
            for &(mana_type, count) in pairs {
                supply.add(mana_type, count);
            }
            supply
        };
        let mut black = supply(&[(ManaType::Black, 3)]);
        assert!(black.spend_exact(&cost(1, vec![ManaCostShard::Black])));
        assert_eq!(black, supply(&[(ManaType::Black, 1)]));
        let mut mixed = supply(&[(ManaType::Black, 2), (ManaType::Red, 1)]);
        assert!(mixed.spend_exact(&cost(1, vec![ManaCostShard::Red])));
        assert_eq!(mixed, supply(&[(ManaType::Black, 1)]));
        let mut all = supply(&[(ManaType::Black, 1), (ManaType::Red, 1)]);
        assert!(all.spend_exact(&generic_cost(2)));
        assert_eq!(all, ManaSupply::default());
        let mut either = supply(&[(ManaType::Black, 2), (ManaType::Red, 1)]);
        assert!(!either.spend_exact(&generic_cost(1)));
        assert_eq!(either, supply(&[(ManaType::Black, 2), (ManaType::Red, 1)]));
        assert!(!black.spend_exact(&cost(0, vec![ManaCostShard::Red])));
    }

    const BONUS_ROUND_TEXT: &str = "Until end of turn, whenever a player casts an instant or sorcery spell, that player copies it and may choose new targets for the copy.";

    /// Installs, as `controller`'s, the delayed trigger that resolving
    /// `source`'s spell instruction creates.
    fn install_delayed_trigger(state: &mut GameState, source: ObjectId, controller: PlayerId) {
        let (condition, effect) = state.objects[&source]
            .abilities
            .iter()
            .find_map(|ability| match ability.effect.as_ref() {
                Effect::CreateDelayedTrigger {
                    condition, effect, ..
                } => Some((condition.clone(), effect.clone())),
                _ => None,
            })
            .expect("reach guard: the spell creates a delayed trigger");
        let resolved =
            engine::game::ability_utils::build_resolved_from_def(&effect, source, controller);
        state.delayed_triggers.push(DelayedTrigger::new(
            condition,
            Box::new(resolved),
            controller,
            source,
            false,
        ));
    }

    /// Dark Ritual on `lands` beside a resolved `text` spell's delayed
    /// trigger of each of `controllers`, and the cards `stage` adds.
    fn delayed_trigger_board(
        lands: &[(ManaColor, usize)],
        text: &str,
        controllers: &[PlayerId],
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> (GameState, ObjectId, Vec<GameAction>) {
        let mut sources = Vec::new();
        let (mut state, ritual, offers) = land_board(lands, |scenario| {
            for &controller in controllers {
                sources.push((
                    scenario
                        .add_spell_to_graveyard(controller, "Bonus Round", false)
                        .from_oracle_text(text)
                        .id(),
                    controller,
                ));
            }
            stage(scenario)
        });
        for (source, controller) in sources {
            install_delayed_trigger(&mut state, source, controller);
        }
        (state, ritual, offers)
    }

    /// CR 603.7a + CR 707.10: a delayed trigger of either player's copying
    /// each instant cast copies Dark Ritual, whose copy may buy Grave Titan
    /// beyond the Swamp and Mountain's reach with Duress, so the ritual is
    /// left unassessed; without one, Duress is all the lands buy and it is
    /// rejected. With nothing else to cast, a copy has no sink.
    #[test]
    fn a_delayed_copy_of_the_ritual_leaves_it_unassessed() {
        let verdict = |controllers: &[PlayerId]| {
            let (state, ritual, offers) = delayed_trigger_board(
                &[(ManaColor::Black, 1), (ManaColor::Red, 1)],
                BONUS_ROUND_TEXT,
                controllers,
                |scenario| {
                    add_six_drop(scenario, ManaCostShard::Black);
                    vec![add_duress(scenario)]
                },
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(&[AI]), "ritual_sink_unassessed");
        assert_neutral(verdict(&[OPPONENT]), "ritual_sink_unassessed");
        assert_rejected(verdict(&[]), "ritual_sink_unneeded");
        let (state, ritual, offers) = delayed_trigger_board(
            &[(ManaColor::Black, 1)],
            BONUS_ROUND_TEXT,
            &[AI, OPPONENT],
            |_| Vec::new(),
        );
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            3,
        );
    }

    /// The verdict on Dark Ritual beside Duress and Grave Titan, on a Swamp
    /// and a Mountain, with Bonus Round's delayed trigger, of `controller`'s,
    /// after `change`.
    fn changed_copy_trigger_verdict(
        controller: PlayerId,
        change: impl FnOnce(&mut DelayedTrigger),
    ) -> PolicyVerdict {
        let (mut state, ritual, offers) = delayed_trigger_board(
            &[(ManaColor::Black, 1), (ManaColor::Red, 1)],
            BONUS_ROUND_TEXT,
            &[controller],
            |scenario| {
                add_six_drop(scenario, ManaCostShard::Black);
                vec![add_duress(scenario)]
            },
        );
        change(&mut state.delayed_triggers[0]);
        verdict_offering(&state, ritual, &offers)
    }

    /// Bonus Round's spell-cast trigger, changed by `change`.
    fn change_cast_trigger(
        delayed: &mut DelayedTrigger,
        change: impl FnOnce(&mut TriggerDefinition),
    ) {
        let DelayedTriggerCondition::WheneverEvent { trigger, .. } = &mut delayed.condition else {
            panic!("reach guard: a whenever delayed trigger");
        };
        change(trigger);
    }

    /// CR 601.2i + CR 603.2: a delayed copy trigger that Dark Ritual's cast
    /// doesn't set off, one waiting for creature spells, for an attack, or
    /// for its controller's casts when that is an opponent, is ignored, so
    /// Duress, which the lands pay, leaves the ritual rejected. Waiting for
    /// the AI's own casts, or with the cast as the second of two events it
    /// waits for, it copies the ritual, which is left unassessed.
    #[test]
    fn a_delayed_trigger_the_ritual_does_not_set_off_is_ignored() {
        let unneeded = [
            changed_copy_trigger_verdict(AI, |delayed| {
                change_cast_trigger(delayed, |trigger| {
                    trigger.valid_card = Some(TargetFilter::Typed(
                        engine::types::ability::TypedFilter::creature(),
                    ));
                });
            }),
            changed_copy_trigger_verdict(AI, |delayed| {
                change_cast_trigger(delayed, |trigger| trigger.mode = TriggerMode::Attacks);
            }),
            changed_copy_trigger_verdict(OPPONENT, |delayed| {
                change_cast_trigger(delayed, |trigger| {
                    trigger.valid_target = Some(TargetFilter::Controller);
                });
            }),
        ];
        for verdict in unneeded {
            assert_rejected(verdict, "ritual_sink_unneeded");
        }
        assert_neutral(
            changed_copy_trigger_verdict(AI, |delayed| {
                change_cast_trigger(delayed, |trigger| {
                    trigger.valid_target = Some(TargetFilter::Controller);
                });
            }),
            "ritual_sink_unassessed",
        );
        assert_neutral(
            changed_copy_trigger_verdict(AI, |delayed| {
                let DelayedTriggerCondition::WheneverEvent { trigger, .. } = &delayed.condition
                else {
                    panic!("reach guard: a whenever delayed trigger");
                };
                let mut attack = trigger.clone();
                attack.mode = TriggerMode::Attacks;
                delayed.condition = DelayedTriggerCondition::WhenNextEvent {
                    trigger: attack,
                    or_trigger: Some(trigger.clone()),
                    lifetime: Default::default(),
                };
            }),
            "ritual_sink_unassessed",
        );
    }

    /// Past [`MAX_SINK_SCAN_OBJECTS`] delayed triggers, none read, Dark
    /// Ritual is left unassessed.
    #[test]
    fn too_many_delayed_triggers_leave_the_ritual_unassessed() {
        let verdict = |count: usize| {
            let (mut state, ritual, offers) = delayed_trigger_board(
                &[(ManaColor::Black, 1), (ManaColor::Red, 1)],
                BONUS_ROUND_TEXT,
                &[AI],
                |scenario| vec![add_duress(scenario)],
            );
            change_cast_trigger(&mut state.delayed_triggers[0], |trigger| {
                trigger.mode = TriggerMode::Attacks;
            });
            let delayed = state.delayed_triggers[0].clone();
            state.delayed_triggers = vec![delayed; count];
            verdict_offering(&state, ritual, &offers)
        };
        assert_rejected(verdict(MAX_SINK_SCAN_OBJECTS), "ritual_sink_unneeded");
        assert_neutral(verdict(MAX_SINK_SCAN_OBJECTS + 1), "ritual_sink_unassessed");
    }

    const YOU_CAST_DRAW: &str =
        "Until end of turn, whenever you cast an instant or sorcery spell, draw a card.";

    /// CR 603.7a: the AI's delayed trigger drawing a card for each instant
    /// it casts pays off Dark Ritual's cast with nothing else to buy, so it
    /// is kept. An opponent's, which watches that player's casts or draws
    /// the opponent a card for the AI's, doesn't.
    #[test]
    fn the_ais_delayed_cast_payoff_keeps_the_ritual() {
        let verdict = |controller: PlayerId, text: &str| {
            let (state, ritual, offers) =
                delayed_trigger_board(&[(ManaColor::Black, 1)], text, &[controller], |_| {
                    Vec::new()
                });
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(AI, YOU_CAST_DRAW), "ritual_sink_cast_payoff");
        assert_rejected_at(verdict(OPPONENT, YOU_CAST_DRAW), "ritual_no_sink", 3);
        assert_rejected_at(
            verdict(
                OPPONENT,
                "Until end of turn, whenever a player casts an instant or sorcery spell, you draw a card.",
            ),
            "ritual_no_sink",
            3,
        );
    }

    /// CR 114.4: an emblem of the AI's that draws a card for each instant it
    /// casts pays off Dark Ritual's cast, so it is kept; an opponent's
    /// doesn't.
    #[test]
    fn the_ais_cast_payoff_emblem_keeps_the_ritual() {
        let verdict = |controller: PlayerId| command_zone_payoff_verdict(controller, true);
        assert_neutral(verdict(AI), "ritual_sink_cast_payoff");
        assert_rejected_at(verdict(OPPONENT), "ritual_no_sink", 3);
    }

    /// Dark Ritual on a Swamp beside an object of `controller`'s in the
    /// command zone that draws a card for each instant it casts, an emblem
    /// when `is_emblem`.
    fn command_zone_payoff_verdict(controller: PlayerId, is_emblem: bool) -> PolicyVerdict {
        command_zone_trigger_verdict(controller, is_emblem, &[])
    }

    /// [`command_zone_payoff_verdict`] with the draw trigger stated to
    /// function in `trigger_zones`.
    fn command_zone_trigger_verdict(
        controller: PlayerId,
        is_emblem: bool,
        trigger_zones: &[Zone],
    ) -> PolicyVerdict {
        let mut payoff = None;
        let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            payoff = Some(
                scenario
                    .add_creature_from_oracle(
                        controller,
                        "Payoff",
                        2,
                        2,
                        "Whenever you cast an instant or sorcery spell, draw a card.",
                    )
                    .id(),
            );
            Vec::new()
        });
        let payoff = payoff.unwrap();
        state.battlefield.retain(|id| *id != payoff);
        state.command_zone.push_back(payoff);
        let obj = state.objects.get_mut(&payoff).unwrap();
        obj.zone = Zone::Command;
        obj.is_emblem = is_emblem;
        if !trigger_zones.is_empty() {
            let trigger = obj.trigger_definitions.get_mut(0).unwrap();
            trigger.definition.trigger_zones = trigger_zones.to_vec();
        }
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 114.4 + CR 113.6: a commander of the AI's waiting in the command
    /// zone with a cast trigger is no emblem, and its trigger functions only
    /// on the battlefield, so Dark Ritual on a Swamp has no sink.
    #[test]
    fn a_commander_in_the_command_zone_is_no_cast_payoff() {
        assert_rejected_at(command_zone_payoff_verdict(AI, false), "ritual_no_sink", 3);
    }

    /// Past [`MAX_SINK_SCAN_OBJECTS`] objects in the command zone, none read,
    /// Dark Ritual is left unassessed.
    #[test]
    fn a_crowded_command_zone_leaves_the_ritual_unassessed() {
        let verdict = |count: u64| {
            lone_ritual_verdict(|state| {
                for index in 0..count {
                    create_object(
                        state,
                        CardId(20_000 + index),
                        OPPONENT,
                        format!("Commander {index}"),
                        Zone::Command,
                    );
                }
            })
        };
        assert_rejected_at(verdict(MAX_SINK_SCAN_OBJECTS as u64), "ritual_no_sink", 3);
        assert_neutral(
            verdict(MAX_SINK_SCAN_OBJECTS as u64 + 1),
            "ritual_sink_unassessed",
        );
    }

    /// CR 603.7a + CR 707.10: the AI's delayed trigger that copies each
    /// instant it casts and draws a card too pays off Dark Ritual's cast with
    /// nothing else to buy, so it is kept; an opponent's copies it to no end.
    #[test]
    fn the_ais_delayed_copy_that_also_draws_keeps_the_ritual() {
        let verdict = |controller: PlayerId| {
            let (mut state, ritual, offers) = delayed_trigger_board(
                &[(ManaColor::Black, 1)],
                BONUS_ROUND_TEXT,
                &[controller],
                |_| Vec::new(),
            );
            let ability = &mut state.delayed_triggers[0].ability;
            ability.sub_ability = Some(Box::new(ResolvedAbility::new(
                Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                },
                Vec::new(),
                ability.source_id,
                controller,
            )));
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(AI), "ritual_sink_cast_payoff");
        assert_rejected_at(verdict(OPPONENT), "ritual_no_sink", 3);
    }

    /// CR 601.1a: a delayed trigger waiting for the AI to play a card sees
    /// Dark Ritual's cast, so one that copies it leaves the ritual
    /// unassessed beside Grave Titan.
    #[test]
    fn a_delayed_play_trigger_sees_the_ritual_cast() {
        assert_neutral(
            changed_copy_trigger_verdict(AI, |delayed| {
                change_cast_trigger(delayed, |trigger| trigger.mode = TriggerMode::PlayCard);
            }),
            "ritual_sink_unassessed",
        );
    }

    /// Dream Devourer's static, granting foretell to each nonland card in its
    /// controller's hand.
    const FORETELL_GRANT_TEXT: &str = "Each nonland card in your hand without foretell has foretell. Its foretell cost is equal to its mana cost reduced by {2}.";

    /// CR 613.8: an effective keyword is read by sorting every continuous
    /// effect that may grant it. Past [`MAX_BATTLEFIELD_SCAN`] permanents
    /// granting foretell, or past [`MAX_CONTINUOUS_EFFECT_SCAN`] transient
    /// effects, Dark Ritual with cascade is left unassessed before its
    /// keywords are read; at the bound they are read, and cascade leaves it
    /// unweighed (CR 702.85a).
    #[test]
    fn a_board_too_large_for_keyword_reads_leaves_the_ritual_unassessed() {
        let with_cascade = |state: &mut GameState, ritual: ObjectId| {
            let obj = state.objects.get_mut(&ritual).unwrap();
            obj.base_keywords.push(Keyword::Cascade);
            obj.keywords.push(Keyword::Cascade);
        };
        let granting_board = |granters: usize| {
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                for index in 0..granters {
                    scenario.add_creature_from_oracle(
                        P0,
                        &format!("Devourer {index}"),
                        0,
                        3,
                        FORETELL_GRANT_TEXT,
                    );
                }
                Vec::new()
            });
            with_cascade(&mut state, ritual);
            (state, ritual, offers)
        };
        let (state, ritual, _) = granting_board(1);
        assert!(
            effective_foretell_cost(&state, ritual).is_some(),
            "reach guard: the static grants foretell"
        );
        let verdict = |granters: usize| {
            let (state, ritual, offers) = granting_board(granters);
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(MAX_BATTLEFIELD_SCAN - 1), "ritual_sink_na");
        assert_neutral(verdict(MAX_BATTLEFIELD_SCAN), "ritual_sink_unassessed");

        let transient = |effects: usize| {
            let mut creature = None;
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                creature = Some(scenario.add_creature(P1, "Bear", 2, 2).id());
                Vec::new()
            });
            with_cascade(&mut state, ritual);
            let creature = creature.unwrap();
            for _ in 0..effects {
                state
                    .add_transient_continuous_effect(
                        creature,
                        OPPONENT,
                        Duration::UntilEndOfTurn,
                        TargetFilter::SpecificObject { id: creature },
                        vec![ContinuousModification::AddPower { value: 1 }],
                        None,
                    )
                    .expect("reach guard: the effect begins");
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(transient(MAX_CONTINUOUS_EFFECT_SCAN), "ritual_sink_na");
        assert_neutral(
            transient(MAX_CONTINUOUS_EFFECT_SCAN + 1),
            "ritual_sink_unassessed",
        );
    }

    /// CR 702.40a: a storm ritual cast after another spell this turn is
    /// copied for each, so what it makes is unknown; cast first, it is
    /// weighed as usual. CR 702.85a: a cascade ritual casts another card, so
    /// it is not weighed.
    #[test]
    fn storm_after_a_spell_and_cascade_are_not_weighed() {
        let verdict = |keyword: Keyword, spells_cast: u8| {
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |_| Vec::new());
            let obj = state.objects.get_mut(&ritual).unwrap();
            obj.base_keywords.push(keyword.clone());
            obj.keywords.push(keyword);
            state.spells_cast_this_turn = spells_cast;
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(Keyword::Storm, 1), "ritual_sink_output_unknown");
        assert_rejected_at(verdict(Keyword::Storm, 0), "ritual_no_sink", 3);
        assert_neutral(verdict(Keyword::Cascade, 0), "ritual_sink_na");
    }

    /// A card the seat holds for a combo whose activation off the
    /// battlefield only spends mana stays where it is, so that activation
    /// is still live for an unknown-output ritual chained on Dark Ritual,
    /// and the ritual is left unassessed.
    #[test]
    fn a_held_card_whose_activation_keeps_it_is_live_for_an_unknown_burst() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;

        let (mut state, ritual, offers) = unknown_burst_board(|scenario| {
            scenario
                .add_creature_to_graveyard(P0, "Reassembling Skeleton", 1, 1)
                .from_oracle_text(
                    "{4}{B}{B}: Return Reassembling Skeleton from your graveyard to the battlefield tapped.",
                );
        });
        for (card, name) in [(900, "Other Piece"), (901, "Reassembling Skeleton")] {
            create_object(
                &mut state,
                CardId(card),
                P0,
                name.to_string(),
                Zone::Library,
            );
        }
        crate::test_support::register_deck_lists(&mut state, None);
        let session = AiSession::from_game(&state)
            .with_combos(
                P0,
                vec![CatalogCombo {
                    id: "loop".to_string(),
                    cards: vec![
                        "Reassembling Skeleton".to_string(),
                        "Other Piece".to_string(),
                    ],
                }],
            )
            .with_rehearsals(
                P0,
                [(
                    "loop".to_string(),
                    Rehearsal::Wins {
                        with: Vec::new(),
                        cast: vec!["Reassembling Skeleton".to_string()],
                        setup: Vec::new(),
                        makes: Vec::new(),
                        finish: Vec::new(),
                    },
                )],
            );
        let config = AiConfig::default();
        let mut context = AiContext::empty(&config.weights);
        context.pursuit = Arc::new(PursuitView::of(&session, P0));
        assert!(
            context.pursuit.holds(&state, P0, "Reassembling Skeleton"),
            "reach guard"
        );
        assert_neutral(
            verdict_offering_in(&state, ritual, &offers, &context),
            "ritual_sink_unassessed",
        );
    }

    /// CR 702.49a: ninjutsu, returning an unblocked attacker for `{1}{B}`,
    /// is a sink in the declare blockers step: on a Swamp it needs Dark
    /// Ritual's mana, so the ritual is kept; on three Swamps, with the
    /// engine offering it, the lands pay it and the ritual is rejected.
    /// Without an unblocked attacker there is no sink.
    #[test]
    fn ninjutsu_is_a_sink_offered_as_its_own_action() {
        use engine::game::combat::{AttackerInfo, CombatState};

        let verdict = |swamps: usize, attacking: bool, offered: bool| {
            let mut ninja = None;
            let mut attacker = None;
            let (mut state, ritual, mut offers) =
                land_board(&[(ManaColor::Black, swamps)], |scenario| {
                    ninja = Some(
                        scenario
                            .add_creature_to_hand_from_oracle(
                                P0,
                                "Shinobi",
                                2,
                                2,
                                "Ninjutsu {1}{B}",
                            )
                            .with_mana_cost(cost(
                                5,
                                vec![ManaCostShard::Black, ManaCostShard::Black],
                            ))
                            .id(),
                    );
                    attacker = Some(scenario.add_creature(P0, "Bear", 2, 2).id());
                    Vec::new()
                });
            let (ninja, attacker) = (ninja.unwrap(), attacker.unwrap());
            state.phase = Phase::DeclareBlockers;
            if attacking {
                state.combat = Some(CombatState {
                    attackers: vec![AttackerInfo::attacking_player(attacker, OPPONENT)],
                    ..Default::default()
                });
            }
            if offered {
                offers.push(GameAction::ActivateNinjutsu {
                    ninjutsu_object_id: ninja,
                    creature_to_return: attacker,
                });
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(1, true, false), "ritual_sink_special_action");
        assert_rejected(verdict(3, true, true), "ritual_sink_unneeded");
        assert_rejected_at(verdict(1, false, false), "ritual_no_sink", 3);
    }

    /// CR 116.2h + CR 702.143a: on two Swamps, with the engine offering it,
    /// the lands pay foretell's `{2}`, so Dark Ritual is rejected.
    #[test]
    fn an_offered_foretell_the_lands_pay_leaves_the_ritual_unneeded() {
        let mut card = None;
        let (state, ritual, mut offers) = land_board(&[(ManaColor::Black, 2)], |scenario| {
            card = Some(
                scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Saw It Coming",
                        true,
                        "Foretell {1}{U}\nDraw three cards.",
                    )
                    .with_mana_cost(cost(5, vec![ManaCostShard::Blue]))
                    .id(),
            );
            Vec::new()
        });
        let card = card.unwrap();
        offers.push(GameAction::Foretell {
            object_id: card,
            card_id: state.objects[&card].card_id,
        });
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );
    }

    /// Den Protector, `{1}{G}` megamorph, face down beside Dark Ritual and
    /// Duress on a Swamp and a Forest, with the cards `stage` adds, and
    /// then `change` made to it.
    fn face_down_board_verdict(
        stage: impl FnOnce(&mut GameScenario),
        change: impl FnOnce(&mut GameObject),
    ) -> PolicyVerdict {
        let mut protector = None;
        let (mut state, ritual, offers) = land_board(
            &[(ManaColor::Black, 1), (ManaColor::Green, 1)],
            |scenario| {
                protector = Some(
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            "Den Protector",
                            2,
                            1,
                            "Megamorph {1}{G}",
                        )
                        .with_mana_cost(cost(1, vec![ManaCostShard::Green]))
                        .id(),
                );
                stage(scenario);
                vec![add_duress(scenario)]
            },
        );
        let protector = protector.unwrap();
        engine::game::morph::play_face_down(&mut state, AI, protector, &mut Vec::new())
            .expect("reach guard: it is played face down");
        change(state.objects.get_mut(&protector).unwrap());
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 118.7a: a disguise cost that varies with the game, or a static
    /// of the AI's that changes what turning a permanent face up costs,
    /// leaves Dark Ritual unassessed; Den Protector's fixed `{1}{G}`, which
    /// the lands can't pay beside Duress, keeps it.
    #[test]
    fn a_turn_face_up_cost_that_may_change_leaves_the_ritual_unassessed() {
        use engine::types::ability::CostReduction;

        assert_neutral(
            face_down_board_verdict(|_| {}, |_| {}),
            "ritual_sink_special_action",
        );
        assert_neutral(
            face_down_board_verdict(
                |_| {},
                |obj| {
                    obj.back_face.as_mut().unwrap().keywords =
                        vec![Keyword::Disguise(DisguiseCost::Reduced {
                            cost: cost(1, vec![ManaCostShard::Green]),
                            reduction: Box::new(CostReduction {
                                mode: CostModifyMode::Reduce,
                                amount_per: 1,
                                count: QuantityExpr::Fixed { value: 1 },
                                condition: None,
                            }),
                        })];
                },
            ),
            "ritual_sink_unassessed",
        );
        assert_neutral(
            face_down_board_verdict(
                |scenario| {
                    scenario
                        .add_enchantment_from_oracle(P0, "Dream Chisel", "")
                        .with_static(StaticMode::ReduceActionCost {
                            action: SpecialAction::TurnFaceUp,
                            mode: CostModifyMode::Reduce,
                            amount: 1,
                        });
                },
                |_| {},
            ),
            "ritual_sink_unassessed",
        );
    }

    /// Dark Ritual on a Swamp, with nothing else in hand, after `change`.
    fn lone_ritual_verdict(change: impl FnOnce(&mut GameState)) -> PolicyVerdict {
        let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |_| Vec::new());
        change(&mut state);
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 722.3c: a prepared permanent of the AI's may cast its prepare
    /// spell's copy at that spell's own timing, at a cost only the engine
    /// reads, so Dark Ritual is left unassessed; an opponent's doesn't.
    #[test]
    fn a_prepared_permanent_leaves_the_ritual_unassessed() {
        let verdict = |controller: PlayerId| {
            let mut creature = None;
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                creature = Some(scenario.add_creature(controller, "Prepared", 2, 2).id());
                Vec::new()
            });
            state.objects.get_mut(&creature.unwrap()).unwrap().prepared =
                Some(engine::game::game_object::PreparedState);
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(AI), "ritual_sink_unassessed");
        assert_rejected_at(verdict(OPPONENT), "ritual_no_sink", 3);
    }

    /// CR 116.2i + CR 901.9: once the AI has rolled the planar die this
    /// turn, rolling again costs mana in its main phase, so Dark Ritual is
    /// left unassessed; the first roll is free, and on an opponent's turn
    /// it can't roll.
    #[test]
    fn a_planar_die_roll_that_costs_mana_leaves_the_ritual_unassessed() {
        let verdict = |rolls: u32, own_turn: bool| {
            lone_ritual_verdict(|state| {
                state.format_config.format = engine::types::format::GameFormat::Planechase;
                state.planar_controller = Some(AI);
                state.planar_die_actions_this_turn.insert(AI, rolls);
                if !own_turn {
                    state.active_player = OPPONENT;
                }
            })
        };
        assert_neutral(verdict(1, true), "ritual_sink_unassessed");
        assert_rejected_at(verdict(0, true), "ritual_no_sink", 3);
        assert_rejected_at(verdict(1, false), "ritual_no_sink", 3);
    }

    /// CR 116.2c: an effect of the AI's that it may pay to end may take
    /// Dark Ritual's mana in any window, so the ritual is left unassessed;
    /// an opponent's effect doesn't.
    #[test]
    fn an_effect_the_ai_may_pay_to_end_leaves_the_ritual_unassessed() {
        use engine::types::game_state::{EndEffectGroupId, EndEffectPermission};

        let verdict = |controller: PlayerId| {
            let mut creature = None;
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                creature = Some(scenario.add_creature(P1, "Bear", 2, 2).id());
                Vec::new()
            });
            let creature = creature.unwrap();
            // CR 116.2c: the group a resolution mints before installing.
            state.next_end_effect_group_id = 2;
            state
                .add_transient_continuous_effect_with_end_permission(
                    creature,
                    controller,
                    Duration::UntilEndOfTurn,
                    TargetFilter::SpecificObject { id: creature },
                    vec![ContinuousModification::AddPower { value: -1 }],
                    None,
                    EndEffectPermission {
                        group: EndEffectGroupId(1),
                        cost: generic_cost(2),
                    },
                )
                .expect("reach guard: the effect begins");
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(AI), "ritual_sink_unassessed");
        assert_rejected_at(verdict(OPPONENT), "ritual_no_sink", 3);
    }

    /// CR 702.170f: a permanent of the AI's that lets it plot cards from
    /// the top of its library may take Dark Ritual's mana in its main
    /// phase, so the ritual is left unassessed; on an opponent's turn it
    /// can't plot.
    #[test]
    fn a_top_of_library_plot_permission_leaves_the_ritual_unassessed() {
        let verdict = |own_turn: bool| {
            let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                scenario
                    .add_creature(P0, "Plotter", 2, 2)
                    .with_static(StaticMode::TopOfLibraryPlotPermission);
                Vec::new()
            });
            if !own_turn {
                state.active_player = OPPONENT;
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_unassessed");
        assert_rejected_at(verdict(false), "ritual_no_sink", 3);
    }

    /// CR 113.6b + CR 113.6p: an object of the AI's in the command zone, no
    /// emblem, whose draw trigger is stated to function there pays off Dark
    /// Ritual's cast, so it is kept; an opponent's doesn't, and one whose
    /// trigger functions only on the battlefield is no payoff.
    #[test]
    fn a_command_zone_trigger_that_functions_there_keeps_the_ritual() {
        let verdict = |controller: PlayerId, zones: &[Zone]| {
            command_zone_trigger_verdict(controller, false, zones)
        };
        assert_neutral(
            verdict(AI, &[Zone::Command, Zone::Battlefield]),
            "ritual_sink_cast_payoff",
        );
        assert_rejected_at(
            verdict(OPPONENT, &[Zone::Command, Zone::Battlefield]),
            "ritual_no_sink",
            3,
        );
        assert_rejected_at(verdict(AI, &[Zone::Battlefield]), "ritual_no_sink", 3);
    }

    const FLASHBACK_GRANT_TEXT: &str = "Each instant and sorcery card in your graveyard has flashback. The flashback cost is equal to that card's mana cost.";
    const ESCAPE_GRANT_TEXT: &str = "Each nonland card in your graveyard has escape. The escape cost is equal to the card's mana cost plus exile three other cards from your graveyard.";
    const EXILE_INSTEAD_TEXT: &str =
        "If a card or token would be put into a graveyard from anywhere, exile it instead.";
    const OPPONENTS_EXILE_INSTEAD_TEXT: &str =
        "If a card would be put into an opponent's graveyard from anywhere, exile it instead.";

    /// [`land_board`] with an enchantment of the AI's with `grant` on the
    /// battlefield.
    fn granted_board(
        grant: &str,
        lands: &[(ManaColor, usize)],
        stage: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
    ) -> (GameState, ObjectId, Vec<GameAction>) {
        land_board(lands, |scenario| {
            scenario.add_enchantment_from_oracle(P0, "Grant", grant);
            stage(scenario)
        })
    }

    /// Puts `card`, in the AI's hand, into its graveyard.
    fn put_into_graveyard(state: &mut GameState, card: ObjectId) {
        state.players[0].hand.retain(|id| *id != card);
        state.graveyard_of_mut(P0).push_back(card);
        state.objects.get_mut(&card).unwrap().zone = Zone::Graveyard;
    }

    /// A five-mana creature, `{3}{B}{B}`.
    fn add_five_drop(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_creature_to_hand(P0, "Five Drop", 5, 5)
            .with_mana_cost(cost(3, vec![ManaCostShard::Black, ManaCostShard::Black]))
            .id()
    }

    /// CR 608.2n + CR 702.34a: with every instant in the AI's graveyard
    /// given flashback at its mana cost, Dark Ritual resolves there and is
    /// cast again for `{B}`, so two Swamps reach six: it is kept beside
    /// Duress and a `{4}{B}{B}` creature, and rejected beside Duress alone,
    /// which the Swamps pay. On a Swamp it reaches five, short of that
    /// creature, and with nothing else in hand there is no sink.
    #[test]
    fn a_flashback_grant_recasts_the_ritual_into_its_reach() {
        let verdict = |swamps: usize, six_drop: bool| {
            let (state, ritual, offers) = granted_board(
                FLASHBACK_GRANT_TEXT,
                &[(ManaColor::Black, swamps)],
                |scenario| {
                    if six_drop {
                        add_six_drop(scenario, ManaCostShard::Black);
                    }
                    if swamps > 1 {
                        vec![add_duress(scenario)]
                    } else {
                        Vec::new()
                    }
                },
            );
            let mut resolved = state.clone();
            put_into_graveyard(&mut resolved, ritual);
            assert!(
                matches!(
                    effective_flashback_cost(&resolved, ritual),
                    Some(FlashbackCost::Mana(_))
                ),
                "reach guard: the grant gives the ritual flashback in the graveyard"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(2, true), "ritual_sink_present");
        assert_rejected(verdict(2, false), "ritual_sink_unneeded");
        assert_rejected_at(verdict(1, false), "ritual_no_sink", 5);
        assert_rejected_at(verdict(1, true), "ritual_no_sink", 5);
    }

    /// CR 106.4 + CR 601.2h: on a Swamp and an Island, Dark Ritual and its
    /// flashback reach six with the Island's `{U}` beside black, so a
    /// `{4}{U}` creature is a sink and a `{4}{U}{U}` one is not.
    #[test]
    fn a_recast_ritual_pays_only_the_colours_it_and_the_lands_make() {
        let verdict = |pips: Vec<ManaCostShard>| {
            let (state, ritual, offers) = granted_board(
                FLASHBACK_GRANT_TEXT,
                &[(ManaColor::Black, 1), (ManaColor::Blue, 1)],
                |scenario| {
                    scenario
                        .add_creature_to_hand(P0, "Drake", 5, 5)
                        .with_mana_cost(cost(4, pips));
                    Vec::new()
                },
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(vec![ManaCostShard::Blue]), "ritual_sink_present");
        assert_rejected_at(
            verdict(vec![ManaCostShard::Blue, ManaCostShard::Blue]),
            "ritual_no_sink",
            6,
        );
    }

    /// CR 702.34a: Dark Ritual cast now from the graveyard by flashback is
    /// exiled as it resolves, so it is not cast again, and a `{3}{B}{B}`
    /// creature stays beyond its reach of three on a Swamp.
    #[test]
    fn a_ritual_cast_by_flashback_is_not_recast() {
        let (mut state, ritual, offers) =
            granted_board(FLASHBACK_GRANT_TEXT, &[(ManaColor::Black, 1)], |scenario| {
                add_five_drop(scenario);
                Vec::new()
            });
        put_into_graveyard(&mut state, ritual);
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            3,
        );
    }

    /// CR 614.1a: a replacement that exiles a card instead of putting it into
    /// the AI's graveyard keeps Dark Ritual out of it, so the flashback grant
    /// doesn't recast it and a `{3}{B}{B}` creature stays beyond its reach of
    /// three on a Swamp. One that exiles only an opponent's cards, the AI's
    /// own, leaves the recast to reach five, and the ritual is kept; the
    /// same under an opponent's control exiles the AI's.
    #[test]
    fn a_replacement_that_exiles_the_ritual_leaves_no_recast() {
        let verdict = |text: &str, controller: PlayerId| {
            let (state, ritual, offers) =
                granted_board(FLASHBACK_GRANT_TEXT, &[(ManaColor::Black, 1)], |scenario| {
                    scenario.add_enchantment_from_oracle(controller, "Exiler", text);
                    add_five_drop(scenario);
                    Vec::new()
                });
            verdict_offering(&state, ritual, &offers)
        };
        assert_rejected_at(verdict(EXILE_INSTEAD_TEXT, AI), "ritual_no_sink", 3);
        assert_neutral(
            verdict(OPPONENTS_EXILE_INSTEAD_TEXT, AI),
            "ritual_sink_present",
        );
        assert_rejected_at(
            verdict(OPPONENTS_EXILE_INSTEAD_TEXT, OPPONENT),
            "ritual_no_sink",
            3,
        );
    }

    /// CR 702.138a: with every nonland card in the AI's graveyard given
    /// escape for its mana cost and three other cards, Dark Ritual escapes
    /// once it has resolved when three land cards lie there with it, so a
    /// Swamp reaches five and a `{3}{B}{B}` creature keeps it; with two it
    /// can't escape and stays at three. Cast now from the graveyard, its
    /// cast is the first escape: three cards leave none to escape again,
    /// and six one more.
    #[test]
    fn an_escape_grant_recasts_the_ritual_while_its_graveyard_pays() {
        let verdict = |land_cards: usize, from_graveyard: bool| {
            let (mut state, ritual, offers) =
                granted_board(ESCAPE_GRANT_TEXT, &[(ManaColor::Black, 1)], |scenario| {
                    for _ in 0..land_cards {
                        scenario.add_land_to_graveyard(P0, "Spent Land");
                    }
                    add_five_drop(scenario);
                    Vec::new()
                });
            if from_graveyard {
                put_into_graveyard(&mut state, ritual);
            }
            let mut resolved = state.clone();
            if !from_graveyard {
                put_into_graveyard(&mut resolved, ritual);
            }
            assert!(
                effective_escape_data(&resolved, ritual).is_some(),
                "reach guard: the grant gives the ritual escape in the graveyard"
            );
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(3, false), "ritual_sink_present");
        assert_rejected_at(verdict(2, false), "ritual_no_sink", 3);
        assert_rejected_at(verdict(3, true), "ritual_no_sink", 3);
        assert_neutral(verdict(6, true), "ritual_sink_present");
    }

    /// CR 702.27a: Dark Ritual with buyback `{1}` returns to hand to be cast
    /// again for `{1}{B}`, a mana more than it costs each time, so a Swamp
    /// reaches a `{4}{B}{B}` creature through eight recasts. With buyback
    /// `{2}` it adds no more than it costs and stays at three, unless a
    /// static making instants cost `{1}` less brings the price under its
    /// output. Bought back past eight casts it may reach anything, so a
    /// `{10}{B}{B}` creature beyond the eight leaves it unassessed.
    #[test]
    fn a_buyback_ritual_recasts_while_buying_it_back_nets_mana() {
        let verdict = |buyback: &str, reducer: bool, generic: u32| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            if reducer {
                scenario.add_enchantment_from_oracle(
                    P0,
                    "Reducer",
                    "Instant spells you cast cost {1} less to cast.",
                );
            }
            let text = format!("Buyback {buyback}\n{DARK_RITUAL_TEXT}");
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Bought Ritual", true, &text)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario
                .add_creature_to_hand(P0, "Big", 6, 6)
                .with_mana_cost(cost(
                    generic,
                    vec![ManaCostShard::Black, ManaCostShard::Black],
                ));
            let state = scenario.build().state().clone();
            assert!(
                effective_keyword_instances(&state, ritual, KeywordKind::Unknown)
                    .iter()
                    .any(|keyword| matches!(keyword, Keyword::Buyback(_))),
                "reach guard: buyback parses"
            );
            verdict_offering(&state, ritual, &[])
        };
        assert_neutral(verdict("{1}", false, 4), "ritual_sink_present");
        assert_rejected_at(verdict("{2}", false, 4), "ritual_no_sink", 3);
        assert_neutral(verdict("{2}", true, 4), "ritual_sink_present");
        assert_neutral(verdict("{1}", false, 10), "ritual_sink_unassessed");
    }

    /// CR 106.4 + CR 608.2n: on a Swamp with the flashback grant, two Dark
    /// Rituals and their flashbacks reach nine, so a `{7}{B}{B}` creature
    /// keeps the first; a lone Dark Ritual and its flashback reach five.
    #[test]
    fn another_chained_ritual_is_recast_too() {
        let nine_drop = |scenario: &mut GameScenario| {
            scenario.add_enchantment_from_oracle(P0, "Grant", FLASHBACK_GRANT_TEXT);
            scenario
                .add_creature_to_hand(P0, "Huge", 9, 9)
                .with_mana_cost(cost(7, vec![ManaCostShard::Black, ManaCostShard::Black]));
            Vec::new()
        };
        assert_neutral(two_ritual_verdict(1, nine_drop), "ritual_sink_present");
        let (state, ritual, offers) =
            granted_board(FLASHBACK_GRANT_TEXT, &[(ManaColor::Black, 1)], |scenario| {
                scenario
                    .add_creature_to_hand(P0, "Huge", 9, 9)
                    .with_mana_cost(cost(7, vec![ManaCostShard::Black, ManaCostShard::Black]));
                Vec::new()
            });
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            5,
        );
    }

    const ONCE_FROM_GRAVEYARD_TEXT: &str = "Once during each of your turns, you may cast an instant or sorcery spell from your graveyard. If a spell cast this way would be put into your graveyard, exile it instead.";

    /// CR 601.3 + CR 608.2n: a permission to cast an instant from the AI's
    /// graveyard once each turn lets Dark Ritual be cast again from there
    /// for `{B}`, so a Swamp reaches five: a `{3}{B}{B}` creature keeps it,
    /// and a `{4}{B}{B}` one, which a second recast would reach, does not.
    #[test]
    fn a_graveyard_cast_permission_recasts_the_ritual_once() {
        let verdict = |six_drop: bool| {
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                scenario.add_creature_from_oracle(P0, "Permitter", 1, 1, ONCE_FROM_GRAVEYARD_TEXT);
                if six_drop {
                    add_six_drop(scenario, ManaCostShard::Black);
                } else {
                    add_five_drop(scenario);
                }
                Vec::new()
            });
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(false), "ritual_sink_present");
        assert_rejected_at(verdict(true), "ritual_no_sink", 5);
    }

    /// CR 608.2n: another ritual is cast again only after its own cast. One
    /// that costs `{4}{B}{B}`, beyond Dark Ritual's reach of three on a
    /// Swamp, is never cast, so its flashback for `{B}` is not chained and a
    /// `{4}{B}{B}` creature stays out of reach.
    #[test]
    fn a_recast_follows_its_cards_own_cast() {
        let mut other = None;
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            other = Some(
                scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Costly Ritual",
                        true,
                        "Add {B}{B}{B}{B}.\nFlashback {B}",
                    )
                    .with_mana_cost(cost(4, vec![ManaCostShard::Black, ManaCostShard::Black]))
                    .id(),
            );
            add_six_drop(scenario, ManaCostShard::Black);
            Vec::new()
        });
        assert!(
            effective_flashback_cost(&state, other.unwrap()).is_some(),
            "reach guard: flashback parses"
        );
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            3,
        );
    }

    /// CR 702.34a: a `{B}` ritual adding `{B}{B}{B}` with flashback `{1}{B}`
    /// is cast again for its flashback cost, not its mana cost, so a Swamp
    /// reaches four: a `{2}{B}{B}` creature keeps it, and a `{3}{B}{B}` one
    /// is no sink.
    #[test]
    fn a_printed_flashback_recasts_the_ritual_at_its_flashback_cost() {
        let verdict = |five_drop: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Encore Ritual",
                    true,
                    &format!("{DARK_RITUAL_TEXT}\nFlashback {{1}}{{B}}"),
                )
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            if five_drop {
                add_five_drop(&mut scenario);
            } else {
                scenario
                    .add_creature_to_hand(P0, "Four Drop", 4, 4)
                    .with_mana_cost(cost(2, vec![ManaCostShard::Black, ManaCostShard::Black]));
            }
            let state = scenario.build().state().clone();
            let mut resolved = state.clone();
            put_into_graveyard(&mut resolved, ritual);
            assert!(
                matches!(
                    effective_flashback_cost(&resolved, ritual),
                    Some(FlashbackCost::Mana(_))
                ),
                "reach guard: flashback parses"
            );
            verdict_offering(&state, ritual, &[])
        };
        assert_neutral(verdict(false), "ritual_sink_present");
        assert_rejected_at(verdict(true), "ritual_no_sink", 4);
    }

    /// CR 601.3 + CR 608.2n: a permission to cast an instant from the AI's
    /// graveyard once each turn recasts one ritual, not each. Two Dark
    /// Rituals on a Swamp reach five, and one recast for `{B}` seven: a
    /// `{5}{B}{B}` creature keeps the ritual, and a `{6}{B}{B}` one, which a
    /// recast of each would reach, does not.
    #[test]
    fn a_graveyard_cast_permission_recasts_one_ritual_of_many() {
        let verdict = |generic: u32| {
            two_ritual_verdict(1, |scenario| {
                scenario.add_creature_from_oracle(P0, "Permitter", 1, 1, ONCE_FROM_GRAVEYARD_TEXT);
                scenario
                    .add_creature_to_hand(P0, "Big Drop", 7, 7)
                    .with_mana_cost(cost(
                        generic,
                        vec![ManaCostShard::Black, ManaCostShard::Black],
                    ));
                Vec::new()
            })
        };
        assert_neutral(verdict(5), "ritual_sink_present");
        assert_rejected_at(verdict(6), "ritual_no_sink", 7);
    }

    /// CR 702.138a + CR 702.34a: Dark Ritual cast now from the AI's
    /// graveyard by escape, beside three land cards there, has none left to
    /// escape again, but returns there to be cast with flashback for `{B}`,
    /// so a Swamp reaches five and a `{3}{B}{B}` creature keeps it.
    #[test]
    fn a_ritual_cast_by_escape_is_recast_with_flashback() {
        let (mut state, ritual, offers) =
            granted_board(ESCAPE_GRANT_TEXT, &[(ManaColor::Black, 1)], |scenario| {
                scenario.add_enchantment_from_oracle(P0, "Flashback Grant", FLASHBACK_GRANT_TEXT);
                for _ in 0..3 {
                    scenario.add_land_to_graveyard(P0, "Spent Land");
                }
                add_five_drop(scenario);
                Vec::new()
            });
        put_into_graveyard(&mut state, ritual);
        assert!(
            effective_escape_data(&state, ritual).is_some()
                && effective_flashback_cost(&state, ritual).is_some(),
            "reach guard: the grants give the ritual escape and flashback"
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_present",
        );
    }

    const SKULLCLAMP_TEXT: &str = "Equipped creature gets +1/-1.\nWhenever equipped creature dies, draw two cards.\nEquip {1}";
    const PLAIN_EQUIPMENT_TEXT: &str = "Equipped creature gets +2/+2.\nEquip {1}";

    /// Dark Ritual on `swamps` Swamps beside `name`, an Equipment with
    /// `equipment`, `creatures` vanilla 1/1 creatures of the AI's, and what
    /// `stage` adds, the engine offering the artifact's equip.
    fn equip_verdict(
        swamps: usize,
        equipment: (&str, &str),
        creatures: usize,
        stage: impl FnOnce(&mut GameScenario),
    ) -> PolicyVerdict {
        equip_verdict_attached(swamps, equipment, creatures, false, stage)
    }

    /// [`equip_verdict`], the artifact attached to the first 1/1 when
    /// `attached`.
    fn equip_verdict_attached(
        swamps: usize,
        (name, equipment): (&str, &str),
        creatures: usize,
        attached: bool,
        stage: impl FnOnce(&mut GameScenario),
    ) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let artifact = scenario
            .add_artifact_from_oracle(P0, name, equipment)
            .with_subtypes(vec!["Equipment"])
            .id();
        let memnites: Vec<ObjectId> = (0..creatures)
            .map(|_| scenario.add_creature(P0, "Memnite", 1, 1).id())
            .collect();
        stage(&mut scenario);
        let mut state = scenario.build().state().clone();
        if attached {
            let host = memnites[0];
            state.objects.get_mut(&artifact).unwrap().attached_to =
                Some(engine::game::game_object::AttachTarget::Object(host));
        }
        let index = state.objects[&artifact]
            .abilities
            .iter()
            .position(equips)
            .expect("reach guard: equip parses");
        verdict_offering(&state, ritual, &[offer_activation(artifact, index)])
    }

    /// CR 702.6a + CR 704.5f: an equipment that makes what it equips a 1/0
    /// and draws when it dies pays off once for each 1/1 the AI may move it
    /// to. Two 1/1s on a Swamp are equipped once without Dark Ritual and
    /// twice with it, so the ritual is kept; on two Swamps both are equipped
    /// either way, and with one 1/1 there is one equip to make: each rejects
    /// it.
    #[test]
    fn an_equipment_that_kills_what_it_equips_is_moved_once_per_creature() {
        let skullclamp = ("Skullclamp", SKULLCLAMP_TEXT);
        assert_neutral(
            equip_verdict(1, skullclamp, 2, |_| {}),
            "ritual_sink_activation",
        );
        assert_rejected(
            equip_verdict(2, skullclamp, 2, |_| {}),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            equip_verdict(1, skullclamp, 1, |_| {}),
            "ritual_sink_unneeded",
        );
        // CR 701.3b: attached to one of the two, it moves only to the other.
        assert_rejected(
            equip_verdict_attached(1, skullclamp, 2, true, |_| {}),
            "ritual_sink_unneeded",
        );
    }

    /// CR 602.5b: an equip activated only once each turn is made once, even
    /// when each move would pay off, so two 1/1s on a Swamp reject the
    /// ritual.
    #[test]
    fn an_equip_activated_only_once_each_turn_is_made_once() {
        const ONCE: &str = "Equipped creature gets +1/-1.\nWhenever equipped creature dies, draw two cards.\nEquip {1}. Activate only once each turn.";
        let mut scenario = GameScenario::new();
        let clamp = scenario.add_artifact_from_oracle(P0, "Clamp", ONCE).id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&clamp]
                .abilities
                .iter()
                .any(|ability| equips(ability)
                    && ability
                        .activation_restrictions
                        .contains(&ActivationRestriction::OnlyOnceEachTurn)),
            "reach guard: the once-each-turn equip parses"
        );
        assert_rejected(
            equip_verdict(1, ("Clamp", ONCE), 2, |_| {}),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.3a + CR 603.2: with a permanent of the AI's that draws when an
    /// Equipment becomes attached to its creature, a plain equipment moved
    /// back and forth between two 1/1s pays off each move, so a Swamp keeps
    /// the ritual, already attached to one of them or not. With one 1/1 it
    /// moves there once, which rejects the ritual.
    #[test]
    fn a_trigger_on_attaching_pays_off_moves_between_two_creatures() {
        const ARMORY: &str = "Whenever an Equipment you control becomes attached to a creature you control, draw a card.";
        let mut scenario = GameScenario::new();
        let armory = scenario
            .add_enchantment_from_oracle(P0, "Armory", ARMORY)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&armory]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == TriggerMode::Attached
                    && !matches!(entry.definition.valid_card, Some(TargetFilter::SelfRef))),
            "reach guard: the trigger parses"
        );
        let verdict = |creatures: usize, attached: bool| {
            equip_verdict_attached(
                1,
                ("Blade", PLAIN_EQUIPMENT_TEXT),
                creatures,
                attached,
                |scenario| {
                    scenario.add_enchantment_from_oracle(P0, "Armory", ARMORY);
                },
            )
        };
        assert_neutral(verdict(2, false), "ritual_sink_activation");
        assert_neutral(verdict(2, true), "ritual_sink_activation");
        assert_rejected(verdict(1, false), "ritual_sink_unneeded");
    }

    /// CR 301.5c: an equipment that only pumps equips one creature, so a
    /// second equip pays nothing off and two 1/1s on a Swamp reject the
    /// ritual.
    #[test]
    fn a_plain_equipment_is_equipped_once() {
        assert_rejected(
            equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), 2, |_| {}),
            "ritual_sink_unneeded",
        );
    }

    /// CR 613.1f: an equipment that grants what it equips a `{T}` ability
    /// arms each creature it moves to, so two 1/1s on a Swamp keep the
    /// ritual.
    #[test]
    fn an_equipment_that_grants_an_activated_ability_is_moved_once_per_creature() {
        const LONGBOW: &str =
            "Equipped creature has \"{T}: This creature deals 1 damage to any target.\"\nEquip {1}";
        let mut scenario = GameScenario::new();
        let longbow = scenario
            .add_artifact_from_oracle(P0, "Longbow", LONGBOW)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            attachment_pays_off(&state.objects[&longbow]),
            "reach guard: the grant parses as an activated ability"
        );
        assert_neutral(
            equip_verdict(1, ("Longbow", LONGBOW), 2, |_| {}),
            "ritual_sink_activation",
        );
    }

    /// CR 115.1 + CR 702.6a: a creature of the AI's that draws when it
    /// becomes a target pays off every equip naming it, even the one it
    /// already has (CR 701.3b), so a plain equipment and that creature
    /// alone on a Swamp keep the ritual.
    #[test]
    fn an_equip_that_targets_a_creature_paying_off_targeting_repeats() {
        const WATCHER: &str =
            "Whenever Watcher becomes the target of a spell or ability you control, draw a card.";
        let mut scenario = GameScenario::new();
        let watcher = scenario
            .add_creature_from_oracle(P0, "Watcher", 1, 1, WATCHER)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&watcher]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == TriggerMode::BecomesTarget),
            "reach guard: the trigger parses"
        );
        assert_neutral(
            equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), 0, |scenario| {
                scenario.add_creature_from_oracle(P0, "Watcher", 1, 1, WATCHER);
            }),
            "ritual_sink_activation",
        );
    }

    /// CR 702.138a: Dark Ritual in the AI's graveyard with escape for three
    /// other cards and only two there can't escape, so it is cast by
    /// flashback, exiled, and not recast: a Swamp stays at three, short of a
    /// `{3}{B}{B}` creature.
    #[test]
    fn a_ritual_whose_escape_cant_be_paid_is_not_recast_after() {
        let (mut state, ritual, offers) =
            granted_board(ESCAPE_GRANT_TEXT, &[(ManaColor::Black, 1)], |scenario| {
                scenario.add_enchantment_from_oracle(P0, "Flashback Grant", FLASHBACK_GRANT_TEXT);
                for _ in 0..2 {
                    scenario.add_land_to_graveyard(P0, "Spent Land");
                }
                add_five_drop(scenario);
                Vec::new()
            });
        put_into_graveyard(&mut state, ritual);
        assert!(
            effective_escape_data(&state, ritual).is_some()
                && effective_flashback_cost(&state, ritual).is_some(),
            "reach guard: the grants give the ritual escape and flashback"
        );
        assert_rejected_at(
            verdict_offering(&state, ritual, &offers),
            "ritual_no_sink",
            3,
        );
    }

    /// Whether `card`'s statics include a step-end unspent-mana handler.
    fn keeps_unspent_mana(state: &GameState, card: ObjectId) -> bool {
        state.objects[&card]
            .static_definitions
            .iter_all()
            .any(|definition| matches!(definition.mode, StaticMode::StepEndUnspentMana { .. }))
    }

    /// CR 106.4 + CR 614.1a: with an artifact of the AI's that turns its
    /// unspent mana colorless instead of losing it, Dark Ritual's mana
    /// outlasts the main phase, so beside Duress on a Swamp the ritual is
    /// kept unassessed; without it, it is rejected.
    #[test]
    fn mana_kept_as_steps_end_keeps_the_ritual_unassessed() {
        const STONE: &str = "If you would lose unspent mana, that mana becomes colorless instead.";
        let verdict = |stone: bool| {
            let mut kept = None;
            let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
                if stone {
                    kept = Some(scenario.add_artifact_from_oracle(P0, "Stone", STONE).id());
                }
                vec![add_duress(scenario)]
            });
            if let Some(stone) = kept {
                assert!(
                    keeps_unspent_mana(&state, stone),
                    "reach guard: the static parses"
                );
            }
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(true), "ritual_sink_unassessed");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 106.4: a static that keeps only the AI's unspent green mana leaves
    /// Dark Ritual's black mana to empty, so beside Duress on a Swamp it is
    /// still rejected; a ritual adding `{G}{G}{G}` beside a `{G}` sorcery on
    /// a Forest is kept unassessed.
    #[test]
    fn a_colour_kept_as_steps_end_keeps_only_a_ritual_of_that_colour() {
        const GREEN: &str = "You don't lose unspent green mana as steps and phases end.";
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            scenario.add_enchantment_from_oracle(P0, "Green Keeper", GREEN);
            vec![add_duress(scenario)]
        });
        let keeper = state
            .battlefield
            .iter()
            .copied()
            .find(|id| keeps_unspent_mana(&state, *id))
            .expect("reach guard: the static parses");
        assert!(state.objects[&keeper]
            .static_definitions
            .iter_all()
            .any(|definition| matches!(
                definition.mode,
                StaticMode::StepEndUnspentMana {
                    filter: Some(ManaColor::Green),
                    ..
                }
            )));
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Green);
        scenario.add_enchantment_from_oracle(P0, "Green Keeper", GREEN);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Green Ritual", true, "Add {G}{G}{G}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Green]))
            .id();
        let sorcery = scenario
            .add_spell_to_hand_from_oracle(P0, "Green Sorcery", false, "Draw a card.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Green]))
            .id();
        let state = scenario.build().state().clone();
        assert_neutral(
            verdict_offering(&state, ritual, &[offer_cast(&state, sorcery)]),
            "ritual_sink_unassessed",
        );
    }

    /// CR 106.4 + CR 514.2: a ritual whose own mana lasts until end of turn
    /// is kept unassessed beside Duress on a Swamp.
    #[test]
    fn a_ritual_whose_mana_lasts_until_end_of_turn_is_unassessed() {
        let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            vec![add_duress(scenario)]
        });
        let mut lasting = 0;
        let abilities = &mut state.objects.get_mut(&ritual).unwrap().abilities;
        for ability in std::sync::Arc::make_mut(abilities).iter_mut() {
            if let Effect::Mana { expiry, .. } = &mut *ability.effect {
                *expiry = Some(ManaExpiry::EndOfTurn);
                lasting += 1;
            }
        }
        assert_eq!(lasting, 1, "reach guard: the ritual's mana effect");
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unassessed",
        );
    }

    /// CR 514.2 + CR 506.1 + CR 500.1: mana lasting until end of turn
    /// survives every step but cleanup; until end of combat, a combat step
    /// before end of combat; until the end of its phase, a step before its
    /// phase's last.
    #[test]
    fn mana_expiry_outlasts_the_steps_before_it_ends() {
        let cases = [
            (ManaExpiry::EndOfTurn, Phase::End, true),
            (ManaExpiry::EndOfTurn, Phase::Cleanup, false),
            (ManaExpiry::EndOfCombat, Phase::DeclareAttackers, true),
            (ManaExpiry::EndOfCombat, Phase::EndCombat, false),
            (ManaExpiry::EndOfCombat, Phase::PreCombatMain, false),
            (ManaExpiry::EndOfPhaseGroup, Phase::Upkeep, true),
            (ManaExpiry::EndOfPhaseGroup, Phase::Draw, false),
            (ManaExpiry::EndOfPhaseGroup, Phase::PreCombatMain, false),
        ];
        for (expiry, phase, outlasts) in cases {
            assert_eq!(
                mana_expiry_outlasts_the_step(expiry, phase),
                outlasts,
                "{expiry:?} in {phase:?}"
            );
        }
    }

    /// [`equip_verdict`] for a plain equipment beside a lone creature with
    /// `text`, guarded to parse a trigger of `mode`.
    fn lone_creature_equip_verdict(text: &str, mode: TriggerMode) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        let watcher = scenario
            .add_creature_from_oracle(P0, "Watcher", 1, 1, text)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&watcher]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == mode),
            "reach guard: the trigger parses: {text}"
        );
        equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), 0, |scenario| {
            scenario.add_creature_from_oracle(P0, "Watcher", 1, 1, text);
        })
    }

    /// CR 115.1 + CR 603.2: a trigger on becoming a target pays off an equip
    /// only when an equip sets it off. Becoming the target of what an
    /// opponent controls, of a spell, or of a backup ability doesn't, and a
    /// trigger that only sacrifices the creature is a drawback: each leaves
    /// one equip.
    #[test]
    fn a_targeting_trigger_an_equip_cant_pay_off_leaves_one_equip() {
        for text in [
            "Whenever Watcher becomes the target of a spell or ability an opponent controls, draw a card.",
            "Whenever Watcher becomes the target of a spell, draw a card.",
            "Whenever a creature you control becomes the target of a backup ability, draw a card.",
            "When Watcher becomes the target of a spell or ability, sacrifice it.",
        ] {
            assert_rejected(
                lone_creature_equip_verdict(text, TriggerMode::BecomesTarget),
                "ritual_sink_unneeded",
            );
        }
    }

    /// CR 115.1 + CR 702.6a: an artifact of the AI's that draws when it
    /// becomes a target is no creature an equip may name, so a plain
    /// equipment beside it and a 1/1 on a Swamp is equipped once and
    /// rejects the ritual.
    #[test]
    fn a_targeting_trigger_on_no_host_leaves_one_equip() {
        const RELIC: &str =
            "Whenever Relic becomes the target of a spell or ability you control, draw a card.";
        let mut scenario = GameScenario::new();
        let relic = scenario.add_artifact_from_oracle(P0, "Relic", RELIC).id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&relic]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == TriggerMode::BecomesTarget),
            "reach guard: the trigger parses"
        );
        assert_rejected(
            equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), 1, |scenario| {
                scenario.add_artifact_from_oracle(P0, "Relic", RELIC);
            }),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.3a + CR 603.2: a trigger on an Aura becoming attached pays off
    /// no move of an Equipment, so a plain one beside two 1/1s and that
    /// creature on a Swamp is equipped twice either way and rejects the
    /// ritual.
    #[test]
    fn an_aura_attaching_trigger_pays_off_no_equip() {
        const AURA_WATCHER: &str = "Whenever an Aura becomes attached to Watcher, draw a card.";
        let mut scenario = GameScenario::new();
        let watcher = scenario
            .add_creature_from_oracle(P0, "Watcher", 1, 1, AURA_WATCHER)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&watcher]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == TriggerMode::Attached),
            "reach guard: the trigger parses"
        );
        assert_rejected(
            equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), 1, |scenario| {
                scenario.add_creature_from_oracle(P0, "Watcher", 1, 1, AURA_WATCHER);
            }),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.3a + CR 603.2: an Equipment that triggers on its own becoming
    /// attached or unattached pays off each move between two creatures, back to the one it
    /// left included, so attached to one of two 1/1s on a Swamp it keeps the
    /// ritual; with one 1/1 and attached to it, it has no move to make.
    #[test]
    fn an_equipment_triggering_on_its_own_attaching_moves_without_end() {
        for (text, mode) in [
            (
                "Equipped creature gets +1/+1.\nWhenever Totem becomes attached to a creature, draw a card.\nEquip {1}",
                TriggerMode::Attached,
            ),
            (
                "Equipped creature gets +1/+1.\nWhenever Totem becomes unattached from a permanent, draw a card.\nEquip {1}",
                TriggerMode::Unattach,
            ),
        ] {
            let mut scenario = GameScenario::new();
            let totem = scenario.add_artifact_from_oracle(P0, "Totem", text).id();
            let state = scenario.build().state().clone();
            assert!(
                state.objects[&totem]
                    .trigger_definitions
                    .iter_unchecked()
                    .any(|entry| entry.definition.mode == mode)
                    && own_move_triggers(&state.objects[&totem]).next().is_some(),
                "reach guard: the trigger parses: {text}"
            );
            assert_neutral(
                equip_verdict_attached(1, ("Totem", text), 2, true, |_| {}),
                "ritual_sink_activation",
            );
            assert_rejected(
                equip_verdict_attached(1, ("Totem", text), 1, true, |_| {}),
                "ritual_sink_unneeded",
            );
        }
    }

    const SEETHING_SONG_TEXT: &str = "Add {R}{R}{R}{R}{R}.";
    const ROD_TEXT: &str = "{3}, {T}: Rod deals 1 damage to any target.";
    const KEY_TEXT: &str = "{1}, {T}: Untap another target artifact.";

    /// A `{2}{R}` ritual adding `{R}{R}{R}{R}{R}` on `mountains` Mountains
    /// beside what `stage` adds, which returns the actions the engine
    /// offers.
    fn song_verdict(
        mountains: usize,
        stage: impl FnOnce(&mut GameScenario) -> Vec<(ObjectId, Option<usize>)>,
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..mountains {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Seething Song", true, SEETHING_SONG_TEXT)
            .with_mana_cost(cost(2, vec![ManaCostShard::Red]))
            .id();
        let offered = stage(&mut scenario);
        let mut state = scenario.build().state().clone();
        adjust(&mut state);
        let offers: Vec<GameAction> = offered
            .into_iter()
            .map(|(id, index)| match index {
                Some(index) => offer_activation(id, index),
                None => offer_cast(&state, id),
            })
            .collect();
        verdict_offering(&state, ritual, &offers)
    }

    /// An artifact with `text`, offered as its first ability.
    fn offered_artifact(
        scenario: &mut GameScenario,
        name: &str,
        text: &str,
    ) -> (ObjectId, Option<usize>) {
        (
            scenario.add_artifact_from_oracle(P0, name, text).id(),
            Some(0),
        )
    }

    /// CR 701.26b + CR 107.5: an artifact that untaps another artifact lets a
    /// `{3}, {T}` pinger be activated twice for seven. Five Mountains make
    /// five, and the ritual's seven reach it, so the ritual is kept; four
    /// reach six, short of it, and seven pay it alone: each rejects it, as
    /// does the untapper tapped already.
    #[test]
    fn an_untapper_repeats_a_tap_sink_only_the_ritual_pays_for() {
        let verdict = |mountains: usize, key_tapped: bool| {
            let key = std::cell::Cell::new(None);
            song_verdict(
                mountains,
                |scenario| {
                    let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                    let offered_key = offered_artifact(scenario, "Key", KEY_TEXT);
                    key.set(Some(offered_key.0));
                    if key_tapped {
                        vec![rod]
                    } else {
                        vec![rod, offered_key]
                    }
                },
                |state| {
                    if key_tapped {
                        state.objects.get_mut(&key.get().unwrap()).unwrap().tapped = true;
                    }
                },
            )
        };
        assert_neutral(verdict(5, false), "ritual_sink_untap_repeat");
        assert_rejected(verdict(4, false), "ritual_sink_unneeded");
        assert_rejected(verdict(7, false), "ritual_sink_unneeded");
        assert_rejected(verdict(5, true), "ritual_sink_unneeded");
    }

    /// CR 701.26b: an artifact untapper doesn't untap a creature, and an
    /// ability activated only once each turn (CR 602.5b) isn't activated
    /// again untapped: on five Mountains each rejects the ritual.
    #[test]
    fn an_untapper_repeats_only_a_tap_sink_it_may_untap_again() {
        let creature = song_verdict(
            5,
            |scenario| {
                let pinger = scenario
                    .add_creature_from_oracle(
                        P0,
                        "Pinger",
                        1,
                        1,
                        "{3}, {T}: Pinger deals 1 damage to any target.",
                    )
                    .id();
                vec![
                    (pinger, Some(0)),
                    offered_artifact(scenario, "Key", KEY_TEXT),
                ]
            },
            |_| {},
        );
        assert_rejected(creature, "ritual_sink_unneeded");
        let once = song_verdict(
            5,
            |scenario| {
                vec![
                    offered_artifact(
                        scenario,
                        "Rod",
                        "{3}, {T}: Rod deals 1 damage to any target. Activate only once each turn.",
                    ),
                    offered_artifact(scenario, "Key", KEY_TEXT),
                ]
            },
            |_| {},
        );
        assert_rejected(once, "ritual_sink_unneeded");
    }

    /// CR 701.26b: a pinger that untaps itself for `{2}` is activated, untapped
    /// and activated again for eight, which six Mountains make only with the
    /// ritual; a `{R}` instant that untaps an artifact gives a second
    /// activation for seven, which five Mountains make only with it. Each
    /// keeps the ritual. The instant is cast once, so nine Mountains, which
    /// pay its seven alone, reject it.
    #[test]
    fn a_repeatable_untapper_or_an_untap_spell_repeats_a_tap_sink() {
        let own = song_verdict(
            6,
            |scenario| {
                let rod = offered_artifact(
                    scenario,
                    "Rod",
                    "{3}, {T}: Rod deals 1 damage to any target.\n{2}: Untap Rod.",
                );
                vec![rod, (rod.0, Some(1))]
            },
            |_| {},
        );
        assert_neutral(own, "ritual_sink_untap_repeat");
        let spell = song_verdict(
            5,
            |scenario| {
                let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                let untap = scenario
                    .add_spell_to_hand_from_oracle(P0, "Reset", true, "Untap target artifact.")
                    .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                    .id();
                vec![rod, (untap, None)]
            },
            |_| {},
        );
        assert_neutral(spell, "ritual_sink_untap_repeat");
        let cast_once = song_verdict(
            9,
            |scenario| {
                let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                let untap = scenario
                    .add_spell_to_hand_from_oracle(P0, "Reset", true, "Untap target artifact.")
                    .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                    .id();
                vec![rod, (untap, None)]
            },
            |_| {},
        );
        assert_rejected(cast_once, "ritual_sink_unneeded");
    }

    /// CR 603.2: a creature that triggers on becoming the target of what the
    /// AI controls only the first time each turn pays off one equip naming
    /// it. One such creature on a Swamp rejects the ritual; two keep it for
    /// two `{1}` equips, and on two Swamps, which pay both, reject it.
    #[test]
    fn a_first_time_each_turn_targeting_trigger_pays_off_one_equip_per_creature() {
        const VALIANT: &str = "Whenever Squire becomes the target of a spell or ability you control for the first time each turn, put a +1/+1 counter on it.";
        let mut scenario = GameScenario::new();
        let squire = scenario
            .add_creature_from_oracle(P0, "Squire", 1, 1, VALIANT)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&squire]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| matches!(
                    entry.definition.mode,
                    TriggerMode::BecomesTarget | TriggerMode::BecomesTargetOnce
                ) && (entry.definition.mode == TriggerMode::BecomesTargetOnce
                    || entry.definition.constraint.is_some())),
            "reach guard: the trigger parses held to once each turn"
        );
        let verdict = |swamps: usize, squires: usize| {
            equip_verdict(swamps, ("Blade", PLAIN_EQUIPMENT_TEXT), 0, |scenario| {
                for _ in 0..squires {
                    scenario.add_creature_from_oracle(P0, "Squire", 1, 1, VALIANT);
                }
            })
        };
        assert_rejected(verdict(1, 1), "ritual_sink_unneeded");
        assert_neutral(verdict(1, 2), "ritual_sink_activation");
        assert_rejected(verdict(2, 2), "ritual_sink_unneeded");
    }

    /// CR 611.2a + CR 106.4: an effect that keeps the AI's unspent mana as
    /// steps and phases end keeps Dark Ritual unassessed beside Duress on a
    /// Swamp.
    #[test]
    fn an_effect_keeping_unspent_mana_keeps_the_ritual_unassessed() {
        let (mut state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            vec![add_duress(scenario)]
        });
        state.add_transient_continuous_effect(
            ritual,
            P0,
            Duration::UntilEndOfTurn,
            TargetFilter::SpecificPlayer { id: P0 },
            vec![ContinuousModification::AddStaticMode {
                mode: StaticMode::StepEndUnspentMana {
                    filter: None,
                    action: engine::types::mana::StepEndManaAction::Retain,
                },
            }],
            None,
        );
        assert_neutral(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unassessed",
        );
    }

    /// CR 106.4: an opponent's static keeping its controller's unspent mana
    /// leaves the AI's to empty, so Dark Ritual beside Duress on a Swamp is
    /// still rejected; so is a `{G}{G}{G}` ritual beside a `{G}` sorcery on a
    /// Forest with nothing keeping green mana.
    #[test]
    fn mana_kept_for_another_player_or_colour_leaves_the_ritual_vetoed() {
        const KEEP: &str = "You don't lose unspent mana as steps and phases end.";
        let mut keeper = None;
        let (state, ritual, offers) = land_board(&[(ManaColor::Black, 1)], |scenario| {
            keeper = Some(
                scenario
                    .add_enchantment_from_oracle(P1, "Keeper", KEEP)
                    .id(),
            );
            vec![add_duress(scenario)]
        });
        assert!(
            keeps_unspent_mana(&state, keeper.unwrap()),
            "reach guard: the static parses"
        );
        assert_rejected(
            verdict_offering(&state, ritual, &offers),
            "ritual_sink_unneeded",
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Green);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Green Ritual", true, "Add {G}{G}{G}.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Green]))
            .id();
        let sorcery = scenario
            .add_spell_to_hand_from_oracle(P0, "Green Sorcery", false, "Draw a card.")
            .with_mana_cost(cost(0, vec![ManaCostShard::Green]))
            .id();
        let state = scenario.build().state().clone();
        assert_rejected(
            verdict_offering(&state, ritual, &[offer_cast(&state, sorcery)]),
            "ritual_sink_unneeded",
        );
    }

    /// CR 702.81a: a retrace ritual in the AI's graveyard with no land card
    /// in hand to discard can't be retraced, so it is cast by a granted
    /// flashback, exiled, and not recast: a Swamp stays at three, short of a
    /// `{3}{B}{B}` creature.
    #[test]
    fn a_ritual_whose_retrace_cant_be_paid_is_not_recast_after() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_enchantment_from_oracle(P0, "Flashback Grant", FLASHBACK_GRANT_TEXT);
        let ritual = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Encore Ritual",
                true,
                &format!("{DARK_RITUAL_TEXT}\nRetrace"),
            )
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        add_five_drop(&mut scenario);
        let mut state = scenario.build().state().clone();
        put_into_graveyard(&mut state, ritual);
        assert!(
            object_has_effective_keyword_kind(&state, ritual, KeywordKind::Retrace)
                && effective_flashback_cost(&state, ritual).is_some(),
            "reach guard: the ritual has retrace and flashback"
        );
        assert_rejected_at(verdict_offering(&state, ritual, &[]), "ritual_no_sink", 3);
    }

    /// CR 603.2: a permanent that draws the first time each turn an
    /// Equipment becomes attached to the AI's creature pays off one move, so
    /// a plain equipment beside two 1/1s on a Swamp rejects the ritual.
    #[test]
    fn a_once_each_turn_attaching_trigger_pays_off_one_move() {
        const ARMORY: &str = "Whenever an Equipment you control becomes attached to a creature you control, draw a card. This ability triggers only once each turn.";
        let mut scenario = GameScenario::new();
        let armory = scenario
            .add_enchantment_from_oracle(P0, "Armory", ARMORY)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&armory]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| entry.definition.mode == TriggerMode::Attached
                    && entry.definition.constraint.is_some()),
            "reach guard: the trigger parses held to once each turn"
        );
        assert_rejected(
            equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), 2, |scenario| {
                scenario.add_enchantment_from_oracle(P0, "Armory", ARMORY);
            }),
            "ritual_sink_unneeded",
        );
    }

    const VALIANT_TEXT: &str = "Whenever Squire becomes the target of a spell or ability you control for the first time each turn, put a +1/+1 counter on it.";

    /// An object a board's stage notes for its adjustment to find.
    #[derive(Default)]
    struct Noted(Cell<Option<ObjectId>>);

    impl Noted {
        fn note(&self, id: ObjectId) -> ObjectId {
            self.0.set(Some(id));
            id
        }

        fn id(&self) -> ObjectId {
            self.0.get().expect("noted when the board was staged")
        }
    }

    /// CR 107.5 + CR 701.26b: a tapped `{3}, {T}` pinger beside an untapper
    /// of artifacts is untapped and activated for four, which three
    /// Mountains make only with the ritual, so it is kept; four Mountains
    /// make it alone, and with the untapper tapped or gone the pinger can't
    /// be activated: each rejects it.
    #[test]
    fn an_untapper_lets_a_tapped_tap_sink_be_activated() {
        let verdict = |mountains: usize, key: Option<bool>| {
            let (rod, key_id) = (Noted::default(), Noted::default());
            song_verdict(
                mountains,
                |scenario| {
                    rod.note(scenario.add_artifact_from_oracle(P0, "Rod", ROD_TEXT).id());
                    match key {
                        Some(tapped) => {
                            let key = offered_artifact(scenario, "Key", KEY_TEXT);
                            key_id.note(key.0);
                            if tapped {
                                Vec::new()
                            } else {
                                vec![key]
                            }
                        }
                        None => Vec::new(),
                    }
                },
                |state| {
                    state.objects.get_mut(&rod.id()).unwrap().tapped = true;
                    if key == Some(true) {
                        state.objects.get_mut(&key_id.id()).unwrap().tapped = true;
                    }
                },
            )
        };
        assert_neutral(verdict(3, Some(false)), "ritual_sink_untap_repeat");
        assert_rejected(verdict(4, Some(false)), "ritual_sink_unneeded");
        assert_rejected_at(verdict(3, Some(true)), "ritual_no_sink", 5);
        assert_rejected_at(verdict(3, None), "ritual_no_sink", 5);
    }

    /// CR 113.8 + CR 109.5 + CR 602.2: an untapper any player may activate
    /// on an opponent's permanent is the AI's to activate, so its "you" is
    /// the AI. One that untaps a permanent "you control" lets the AI's
    /// tapped `{3}, {T}` pinger be activated for four, which three Mountains
    /// make only with the ritual, so it is kept; one that untaps a permanent
    /// "an opponent controls" can't reach the pinger, which leaves only its
    /// own `{1}` to pay, so it is rejected.
    #[test]
    fn an_opponent_s_untapper_reads_you_as_the_ai() {
        let verdict = |text: &'static str| {
            let rod = Noted::default();
            song_verdict(
                3,
                |scenario| {
                    rod.note(scenario.add_artifact_from_oracle(P0, "Rod", ROD_TEXT).id());
                    let key = scenario
                        .add_artifact_from_oracle(P1, "Shared Key", text)
                        .id();
                    vec![(key, Some(0))]
                },
                |state| {
                    state.objects.get_mut(&rod.id()).unwrap().tapped = true;
                },
            )
        };
        assert_neutral(
            verdict(
                "{1}, {T}: Untap target permanent you control. Any player may activate this ability.",
            ),
            "ritual_sink_untap_repeat",
        );
        assert_rejected(
            verdict(
                "{1}, {T}: Untap target permanent an opponent controls. Any player may activate this ability.",
            ),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.21a + CR 701.9a: a `{T}` pinger that also sacrifices itself, or
    /// discards the only other card in hand, is activated once whatever
    /// untaps it, so an untapped one on five Mountains rejects the ritual. A
    /// tapped one is untapped and activated once, which three Mountains make
    /// only with it. With two cards to discard the untapped one goes again.
    #[test]
    fn a_tap_sink_s_other_costs_bound_its_untapped_activations() {
        const SACRIFICED: &str = "{3}, {T}, Sacrifice Rod: Rod deals 1 damage to any target.";
        const DISCARDING: &str = "{3}, {T}, Discard a card: Rod deals 1 damage to any target.";
        let verdict = |mountains: usize, text: &'static str, tapped: bool, cards: usize| {
            let rod_id = Noted::default();
            song_verdict(
                mountains,
                |scenario| {
                    for _ in 0..cards {
                        scenario.add_land_to_hand(P0, "Mountain");
                    }
                    let rod = offered_artifact(scenario, "Rod", text);
                    rod_id.note(rod.0);
                    let key = offered_artifact(scenario, "Key", KEY_TEXT);
                    if tapped {
                        vec![key]
                    } else {
                        vec![rod, key]
                    }
                },
                |state| {
                    if tapped {
                        state.objects.get_mut(&rod_id.id()).unwrap().tapped = true;
                    }
                },
            )
        };
        assert_rejected(verdict(5, SACRIFICED, false, 0), "ritual_sink_unneeded");
        assert_neutral(verdict(3, SACRIFICED, true, 0), "ritual_sink_untap_repeat");
        assert_rejected(verdict(5, DISCARDING, false, 1), "ritual_sink_unneeded");
        assert_neutral(verdict(5, DISCARDING, false, 2), "ritual_sink_untap_repeat");
    }

    /// CR 122.1: an untapper paid by removing a charge counter untaps as
    /// often as it has counters. With two, thirteen Mountains pay the pinger
    /// and two untaps and pings alone, so the ritual is rejected; with three,
    /// the third untap and ping takes fifteen, which only the ritual reaches.
    #[test]
    fn an_untapper_untaps_only_as_often_as_its_costs_are_paid() {
        const CHARGED_KEY: &str =
            "{1}, Remove a charge counter from Key: Untap another target artifact.";
        let verdict = |counters: u32| {
            let key = Noted::default();
            song_verdict(
                13,
                |scenario| {
                    let charged = offered_artifact(scenario, "Key", CHARGED_KEY);
                    key.note(charged.0);
                    vec![offered_artifact(scenario, "Rod", ROD_TEXT), charged]
                },
                |state| {
                    state.objects.get_mut(&key.id()).unwrap().counters.insert(
                        engine::types::counter::CounterType::Generic("charge".to_string()),
                        counters,
                    );
                },
            )
        };
        assert_rejected(verdict(2), "ritual_sink_unneeded");
        assert_neutral(verdict(3), "ritual_sink_untap_repeat");
    }

    /// CR 302.6: a creature that untaps an artifact for `{1}, {T}` can't be
    /// activated the turn it arrives, so on five Mountains it rejects the
    /// ritual beside a `{3}, {T}` pinger; with haste it keeps it. CR 107.6:
    /// an artifact that untaps one for `{1}, {Q}` must be tapped to pay its
    /// `{Q}`: untapped it rejects the ritual, tapped it keeps it.
    #[test]
    fn an_untapper_must_pay_its_own_tap_or_untap_symbol() {
        const TINKER: &str = "{1}, {T}: Untap another target artifact.";
        let creature = |text: &str, offered: bool| {
            let tinker_id = Noted::default();
            song_verdict(
                5,
                |scenario| {
                    let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                    let tinker = tinker_id.note(
                        scenario
                            .add_creature_from_oracle(P0, "Tinker", 1, 1, text)
                            .id(),
                    );
                    if offered {
                        vec![rod, (tinker, Some(0))]
                    } else {
                        vec![rod]
                    }
                },
                |state| {
                    state
                        .objects
                        .get_mut(&tinker_id.id())
                        .unwrap()
                        .summoning_sick = true;
                },
            )
        };
        assert_rejected(creature(TINKER, false), "ritual_sink_unneeded");
        let hasty = format!("Haste\n{TINKER}");
        assert_neutral(creature(&hasty, true), "ritual_sink_untap_repeat");
        const RELEASE: &str = "{1}, {Q}: Untap another target artifact.";
        let mut scenario = GameScenario::new();
        let release = scenario
            .add_artifact_from_oracle(P0, "Release", RELEASE)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&release].abilities.iter().any(|ability| {
                ability
                    .cost
                    .as_ref()
                    .is_some_and(|cost| cost.categories().contains(&CostCategory::UntapsSelf))
            }),
            "reach guard: the untap symbol parses"
        );
        let untap_symbol = |tapped: bool| {
            let release_id = Noted::default();
            song_verdict(
                5,
                |scenario| {
                    let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                    let release = offered_artifact(scenario, "Release", RELEASE);
                    release_id.note(release.0);
                    if tapped {
                        vec![rod, release]
                    } else {
                        vec![rod]
                    }
                },
                |state| {
                    state.objects.get_mut(&release_id.id()).unwrap().tapped = tapped;
                },
            )
        };
        assert_rejected(untap_symbol(false), "ritual_sink_unneeded");
        assert_neutral(untap_symbol(true), "ritual_sink_untap_repeat");
    }

    /// CR 701.26b: an untapper of tapped artifacts admits a `{T}` pinger
    /// that is untapped now, since its first activation taps it, so five
    /// Mountains keep the ritual.
    #[test]
    fn an_untapper_of_tapped_permanents_admits_a_tap_sink_its_activation_taps() {
        const TAPPED_KEY: &str = "{1}, {T}: Untap target tapped artifact.";
        let mut scenario = GameScenario::new();
        let key = scenario
            .add_artifact_from_oracle(P0, "Key", TAPPED_KEY)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&key]
                .abilities
                .iter()
                .flat_map(collect_chain_effects)
                .any(|effect| matches!(
                    effect,
                    Effect::SetTapState {
                        target: TargetFilter::Typed(typed),
                        ..
                    } if typed.properties.contains(&FilterProp::Tapped)
                )),
            "reach guard: the untapper names tapped artifacts"
        );
        let verdict = song_verdict(
            5,
            |scenario| {
                vec![
                    offered_artifact(scenario, "Rod", ROD_TEXT),
                    offered_artifact(scenario, "Key", TAPPED_KEY),
                ]
            },
            |_| {},
        );
        assert_neutral(verdict, "ritual_sink_untap_repeat");
    }

    /// CR 602.5b: a pinger that untaps itself for `{2}` only once each turn
    /// is activated, untapped and activated again for eight, which six
    /// Mountains make only with the ritual; eleven Mountains pay that alone
    /// and reject it, while an untap it may repeat takes thirteen for a third
    /// ping and keeps it.
    #[test]
    fn a_self_untap_activated_once_each_turn_gives_one_more_activation() {
        let verdict = |mountains: usize, untap: &str| {
            let text = format!("{ROD_TEXT}\n{untap}");
            song_verdict(
                mountains,
                |scenario| {
                    let rod = offered_artifact(scenario, "Rod", &text);
                    vec![rod, (rod.0, Some(1))]
                },
                |_| {},
            )
        };
        const ONCE: &str = "{2}: Untap Rod. Activate only once each turn.";
        assert_neutral(verdict(6, ONCE), "ritual_sink_untap_repeat");
        assert_rejected(verdict(11, ONCE), "ritual_sink_unneeded");
        assert_neutral(verdict(11, "{2}: Untap Rod."), "ritual_sink_untap_repeat");
    }

    /// CR 603.2: a permanent that draws when any creature of the AI's becomes
    /// the target of what it controls, only once each turn, pays off one
    /// equip however many creatures it watches: beside two 1/1s on a Swamp,
    /// a plain `{1}` equip rejects the ritual, which the same trigger without
    /// the limit keeps. Beside a creature with its own first-time-each-turn
    /// trigger, the two trigger on the same equip, so a Swamp rejects it.
    #[test]
    fn a_once_each_turn_targeting_trigger_pays_off_once_across_its_hosts() {
        const WATCHER: &str = "Whenever a creature you control becomes the target of a spell or ability you control, draw a card.";
        let once = format!("{WATCHER} This ability triggers only once each turn.");
        let mut scenario = GameScenario::new();
        let watcher = scenario
            .add_enchantment_from_oracle(P0, "Watcher", &once)
            .id();
        let state = scenario.build().state().clone();
        assert!(
            state.objects[&watcher]
                .trigger_definitions
                .iter_unchecked()
                .any(|entry| matches!(
                    entry.definition.constraint,
                    Some(TriggerConstraint::OncePerTurn { .. })
                )),
            "reach guard: the trigger parses held to once each turn"
        );
        let verdict = |text: &str, creatures: usize, squire: bool| {
            equip_verdict(1, ("Blade", PLAIN_EQUIPMENT_TEXT), creatures, |scenario| {
                scenario.add_enchantment_from_oracle(P0, "Watcher", text);
                if squire {
                    scenario.add_creature_from_oracle(P0, "Squire", 1, 1, VALIANT_TEXT);
                }
            })
        };
        assert_rejected(verdict(&once, 2, false), "ritual_sink_unneeded");
        assert_neutral(verdict(WATCHER, 2, false), "ritual_sink_activation");
        assert_rejected(verdict(&once, 0, true), "ritual_sink_unneeded");
    }

    /// CR 603.2: a trigger that triggers only the first two times each turn
    /// pays off two equips, so a 1/1 on a Swamp keeps the ritual for two
    /// `{1}` equips and two Swamps reject it; once it has triggered twice
    /// this turn, it pays off none and a Swamp rejects it.
    #[test]
    fn a_trigger_held_to_twice_each_turn_pays_off_what_it_has_left() {
        const TWICE: &str = "Whenever a creature you control becomes the target of a spell or ability you control, draw a card. This ability triggers only the first two times each turn.";
        let verdict = |swamps: usize, fired: u32| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let blade = scenario
                .add_artifact_from_oracle(P0, "Blade", PLAIN_EQUIPMENT_TEXT)
                .with_subtypes(vec!["Equipment"])
                .id();
            scenario.add_creature(P0, "Memnite", 1, 1);
            let watcher = scenario
                .add_enchantment_from_oracle(P0, "Watcher", TWICE)
                .id();
            let mut state = scenario.build().state().clone();
            let entry = state.objects[&watcher]
                .trigger_definitions
                .iter_unchecked()
                .next()
                .expect("the trigger parses")
                .clone();
            assert_eq!(
                entry.definition.constraint,
                Some(TriggerConstraint::MaxTimesPerTurn { max: 2 }),
                "reach guard: the trigger parses held to twice each turn"
            );
            let ledger = state.objects[&watcher]
                .trigger_definition_ref(&entry)
                .limit_ledger_ref(&entry.definition)
                .into_owned();
            if fired > 0 {
                state.trigger_fire_counts_this_turn.insert(ledger, fired);
            }
            let index = state.objects[&blade]
                .abilities
                .iter()
                .position(equips)
                .expect("reach guard: equip parses");
            verdict_offering(&state, ritual, &[offer_activation(blade, index)])
        };
        assert_neutral(verdict(1, 0), "ritual_sink_activation");
        assert_rejected(verdict(2, 0), "ritual_sink_unneeded");
        assert_rejected(verdict(1, 2), "ritual_sink_unneeded");
    }

    /// CR 603.2 + CR 505.1: a trigger held to its controller's main phase
    /// pays off nothing in the AI's own beginning of combat or in an
    /// opponent's main phase, and isn't held in the AI's main phase; a
    /// trigger on one or more objects becoming a target isn't held to a
    /// number each turn. A once-each-turn trigger pays off once, and none
    /// once it has triggered this turn; one only an opponent's life loss
    /// sets off pays off none. Each turn and source limit is read for the
    /// trigger's controller.
    #[test]
    fn a_main_phase_trigger_pays_off_only_in_its_controller_s_main_phase() {
        let mut scenario = GameScenario::new();
        let watcher = scenario
            .add_enchantment_from_oracle(
                P0,
                "Watcher",
                "Whenever a creature you control becomes the target of a spell or ability you control, draw a card.",
            )
            .id();
        let base = scenario.build().state().clone();
        let entry = base.objects[&watcher]
            .trigger_definitions
            .iter_unchecked()
            .next()
            .expect("the trigger parses")
            .clone();
        let ledger = base.objects[&watcher].trigger_definition_ref(&entry);
        let mut main_phase_only = entry.definition.clone();
        main_phase_only.constraint = Some(TriggerConstraint::OnlyDuringYourMainPhase);
        let mut one_or_more = entry.definition.clone();
        one_or_more.mode = TriggerMode::BecomesTargetOnce;
        let cap_for = |from: &GameState,
                       phase: Phase,
                       active: PlayerId,
                       trigger: &TriggerDefinition,
                       controller: PlayerId| {
            let mut state = from.clone();
            state.phase = phase;
            state.active_player = active;
            let candidate = CandidateAction {
                action: GameAction::PassPriority,
                metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
            };
            let decision = AiDecisionContext {
                waiting_for: WaitingFor::Priority { player: AI },
                candidates: Vec::new(),
            };
            let config = AiConfig::default();
            let context = AiContext::empty(&config.weights);
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            trigger_turn_cap(&ctx, trigger, &ledger, controller)
        };
        let cap =
            |from: &GameState, phase: Phase, active: PlayerId, trigger: &TriggerDefinition| {
                cap_for(from, phase, active, trigger, AI)
            };
        assert_eq!(cap(&base, Phase::PreCombatMain, AI, &main_phase_only), None);
        assert_eq!(
            cap(&base, Phase::BeginCombat, AI, &main_phase_only),
            Some(0)
        );
        assert_eq!(
            cap(&base, Phase::PreCombatMain, P1, &main_phase_only),
            Some(0)
        );
        assert_eq!(cap(&base, Phase::BeginCombat, AI, &one_or_more), None);
        let mut once = entry.definition.clone();
        once.constraint = Some(TriggerConstraint::OncePerTurn {
            spent_by: TriggerLimitSpend::Triggering,
        });
        assert_eq!(cap(&base, Phase::PreCombatMain, AI, &once), Some(1));
        let mut spent = base.clone();
        spent.triggers_fired_this_turn.insert(ledger.clone());
        assert_eq!(cap(&spent, Phase::PreCombatMain, AI, &once), Some(0));
        let mut opponent_life_loss = entry.definition.clone();
        opponent_life_loss.constraint = Some(TriggerConstraint::OncePerOpponentPerTurn);
        assert_eq!(
            cap(&base, Phase::PreCombatMain, AI, &opponent_life_loss),
            Some(0)
        );

        // CR 109.5: "your" turn, main phase and an opponent's turn are the
        // trigger's controller's, whoever that is.
        let with_constraint = |constraint: TriggerConstraint| {
            let mut trigger = entry.definition.clone();
            trigger.constraint = Some(constraint);
            trigger
        };
        let your_turn = with_constraint(TriggerConstraint::OnlyDuringYourTurn);
        let their_turn = with_constraint(TriggerConstraint::OnlyDuringOpponentsTurn);
        for (trigger, active, controller, expected) in [
            (&main_phase_only, P1, OPPONENT, None),
            (&main_phase_only, AI, OPPONENT, Some(0)),
            (&your_turn, AI, AI, None),
            (&your_turn, P1, OPPONENT, None),
            (&your_turn, AI, OPPONENT, Some(0)),
            (&their_turn, P1, AI, None),
            (&their_turn, AI, OPPONENT, None),
            (&their_turn, P1, OPPONENT, Some(0)),
        ] {
            assert_eq!(
                cap_for(&base, Phase::PreCombatMain, active, trigger, controller),
                expected,
                "{:?} on {active:?}'s turn for {controller:?}",
                trigger.constraint
            );
        }
        let source_of = |scope: ControllerRef| {
            with_constraint(TriggerConstraint::EventSourceControlledBy { controller: scope })
        };
        for (scope, controller, expected) in [
            (ControllerRef::You, AI, None),
            (ControllerRef::You, OPPONENT, Some(0)),
            (ControllerRef::Opponent, OPPONENT, None),
            (ControllerRef::Opponent, AI, Some(0)),
        ] {
            assert_eq!(
                cap_for(
                    &base,
                    Phase::PreCombatMain,
                    AI,
                    &source_of(scope.clone()),
                    controller
                ),
                expected,
                "{scope:?} for {controller:?}"
            );
        }
    }

    /// CR 702.6a + CR 603.2: equips set off every trigger watching the host
    /// they name at once, so the most a trigger watching a host gives counts
    /// once per host, and the most a trigger watching a set of hosts gives
    /// once per set: the lesser sum is the bound. One trigger not held to a
    /// number on a watched host pays off every equip.
    #[test]
    fn targeting_payoffs_count_each_equip_once() {
        assert_eq!(targeting_payoffs(&[(vec![true, true], Some(1))]), 1);
        assert_eq!(
            targeting_payoffs(&[(vec![true], Some(1)), (vec![true], Some(1))]),
            1
        );
        assert_eq!(
            targeting_payoffs(&[
                (vec![true, false], Some(1)),
                (vec![true, true], Some(1)),
                (vec![false, true], Some(1)),
            ]),
            2
        );
        assert_eq!(
            targeting_payoffs(&[(vec![true, false], Some(2)), (vec![false, true], Some(3))]),
            5
        );
        assert_eq!(targeting_payoffs(&[(vec![true], None)]), u32::MAX);
        assert_eq!(targeting_payoffs(&[(vec![false], None)]), 0);
    }

    /// CR 107.5: a pinger whose own `{1}, {T}` untaps an artifact can't
    /// untap itself after a ping, since the ping tapped it, so five
    /// Mountains reject the ritual.
    #[test]
    fn a_tap_sink_s_own_tap_untapper_doesn_t_untap_it() {
        let verdict = song_verdict(
            5,
            |scenario| {
                let rod = offered_artifact(
                    scenario,
                    "Rod",
                    "{3}, {T}: Rod deals 1 damage to any target.\n{1}, {T}: Untap target artifact.",
                );
                vec![rod, (rod.0, Some(1))]
            },
            |_| {},
        );
        assert_rejected(verdict, "ritual_sink_unneeded");
    }

    /// CR 602.5d: an untapper activated only as a sorcery doesn't untap in
    /// an opponent's end step, so five Mountains reject the ritual beside a
    /// `{3}, {T}` pinger; a permanent letting abilities be activated as
    /// instants makes it keep the ritual.
    #[test]
    fn a_sorcery_speed_untapper_untaps_off_turn_only_as_an_instant() {
        const SLOW_KEY: &str =
            "{1}, {T}: Untap another target artifact. Activate only as a sorcery.";
        let verdict = |as_instant: bool| {
            song_verdict(
                5,
                |scenario| {
                    if as_instant {
                        scenario
                            .add_artifact_from_oracle(P0, "Permission", "")
                            .with_static(StaticMode::ActivateAsInstant {
                                cost_category: CostCategory::ManaOnly,
                                keyword: None,
                            });
                    }
                    let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                    let key = offered_artifact(scenario, "Key", SLOW_KEY);
                    if as_instant {
                        vec![rod, key]
                    } else {
                        vec![rod]
                    }
                },
                opponent_end_step,
            )
        };
        assert_rejected(verdict(false), "ritual_sink_unneeded");
        assert_neutral(verdict(true), "ritual_sink_untap_repeat");
    }

    /// CR 701.26b: a free `{T}` untapper is no sink, but it lets a tapped
    /// `{4}, {T}` pinger be activated, which three Mountains make only with
    /// the ritual: kept, where nothing else spends its mana.
    #[test]
    fn a_free_untapper_lets_a_tapped_tap_sink_need_the_ritual_alone() {
        let rod = Noted::default();
        let verdict = song_verdict(
            3,
            |scenario| {
                rod.note(
                    scenario
                        .add_artifact_from_oracle(
                            P0,
                            "Rod",
                            "{4}, {T}: Rod deals 1 damage to any target.",
                        )
                        .id(),
                );
                scenario.add_artifact_from_oracle(P0, "Key", "{T}: Untap another target artifact.");
                Vec::new()
            },
            |state| {
                state.objects.get_mut(&rod.id()).unwrap().tapped = true;
            },
        );
        assert_neutral(verdict, "ritual_sink_untap_repeat");
    }

    /// CR 601.2b + CR 601.2h: an untap spell that also costs a creature to
    /// sacrifice is cast only with one, so on five Mountains beside a
    /// `{3}, {T}` pinger it keeps the ritual with a creature and rejects it
    /// without.
    #[test]
    fn an_untap_spell_needs_its_additional_cost_paid() {
        const SACRIFICIAL: &str =
            "As an additional cost to cast this spell, sacrifice a creature.\nUntap target artifact.";
        let verdict = |creature: bool| {
            let reset = Noted::default();
            song_verdict(
                5,
                |scenario| {
                    if creature {
                        scenario.add_creature(P0, "Memnite", 1, 1);
                    }
                    let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                    let untap = reset.note(
                        scenario
                            .add_spell_to_hand_from_oracle(P0, "Reset", true, SACRIFICIAL)
                            .with_mana_cost(cost(0, vec![ManaCostShard::Red]))
                            .id(),
                    );
                    vec![rod, (untap, None)]
                },
                |state| {
                    assert!(
                        matches!(
                            state.objects[&reset.id()].additional_cost,
                            Some(AdditionalCost::Required(_))
                        ),
                        "reach guard: the sacrifice is a required additional cost"
                    );
                },
            )
        };
        assert_neutral(verdict(true), "ritual_sink_untap_repeat");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 107.5: a tapped artifact whose `{3}, {T}` shuffles its owner's
    /// library is untapped and activated once, though a second shuffle adds
    /// nothing, so three Mountains keep the ritual beside an untapper.
    #[test]
    fn an_untapper_lets_a_tapped_tap_sink_be_activated_once_though_it_doesn_t_add_up() {
        let rod = Noted::default();
        let verdict = song_verdict(
            3,
            |scenario| {
                rod.note(
                    scenario
                        .add_artifact_from_oracle(P0, "Rod", "{3}, {T}: Shuffle your library.")
                        .id(),
                );
                vec![offered_artifact(scenario, "Key", KEY_TEXT)]
            },
            |state| {
                state.objects.get_mut(&rod.id()).unwrap().tapped = true;
            },
        );
        assert_neutral(verdict, "ritual_sink_untap_repeat");
    }

    /// CR 302.6: a creature's `{T}` ability can't be activated the turn it
    /// arrives, so an untapper of creatures doesn't repeat it: five
    /// Mountains reject the ritual beside a summoning-sick `{3}, {T}` pinger,
    /// and keep it beside one that isn't.
    #[test]
    fn an_untapper_doesn_t_repeat_a_summoning_sick_creature_s_tap_ability() {
        let verdict = |sick: bool| {
            let pinger_id = Noted::default();
            song_verdict(
                5,
                |scenario| {
                    let pinger = scenario
                        .add_creature_from_oracle(
                            P0,
                            "Pinger",
                            1,
                            1,
                            "{3}, {T}: Pinger deals 1 damage to any target.",
                        )
                        .id();
                    pinger_id.note(pinger);
                    let key = offered_artifact(
                        scenario,
                        "Key",
                        "{1}, {T}: Untap another target creature.",
                    );
                    if sick {
                        vec![key]
                    } else {
                        vec![(pinger, Some(0)), key]
                    }
                },
                |state| {
                    state
                        .objects
                        .get_mut(&pinger_id.id())
                        .unwrap()
                        .summoning_sick = sick;
                },
            )
        };
        assert_rejected(verdict(true), "ritual_sink_unneeded");
        assert_neutral(verdict(false), "ritual_sink_untap_repeat");
    }

    /// The untap check settles a total its sources make by count with an
    /// auto-pay probe, and keeps the ritual when none is left in the budget;
    /// a total beyond what they make needs no probe. A `{3}, {T}` pinger and
    /// an untapper of artifacts take seven: seven Mountains pay it, unless
    /// the budget is spent, and five can't, whatever the budget.
    #[test]
    fn the_untap_check_keeps_the_ritual_without_a_probe() {
        let check = |mountains: u32, probes: u32| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Seething Song", true, SEETHING_SONG_TEXT)
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]))
                .id();
            scenario.add_artifact_from_oracle(P0, "Rod", ROD_TEXT);
            scenario.add_artifact_from_oracle(P0, "Key", KEY_TEXT);
            let state = scenario.build().state().clone();
            let candidate = CandidateAction {
                action: offer_cast(&state, ritual),
                metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
            };
            let decision = AiDecisionContext {
                waiting_for: WaitingFor::Priority { player: AI },
                candidates: Vec::new(),
            };
            let config = AiConfig::default();
            let context = AiContext::empty(&config.weights);
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            let mut output = ManaSupply::default();
            output.add(ManaType::Red, 5);
            let mut cast = RitualCast::new(ritual, cost(2, vec![ManaCostShard::Red]), output);
            cast.probes = ProbeBudget::new(probes);
            let pass = SinkPass {
                available: mountains,
                reach: mountains + 2,
                colors: None,
                cost: &cast.cost,
                output: &cast.output,
                excluded: &[],
            };
            let needed = untaps_need_the_ritual(&ctx, &cast, &pass, &[]);
            (needed, cast.probes.0.get())
        };
        assert_eq!(check(7, 1), (false, 0));
        assert_eq!(check(7, 0), (true, 0));
        assert_eq!(check(5, 1), (true, 1));
    }

    /// CR 118.6: a card with no mana cost can't be cast for one, so an
    /// untap spell without a mana cost doesn't repeat a `{3}, {T}` pinger:
    /// five Mountains reject the ritual.
    #[test]
    fn an_untap_spell_without_a_mana_cost_is_no_untapper() {
        let verdict = song_verdict(
            5,
            |scenario| {
                let rod = offered_artifact(scenario, "Rod", ROD_TEXT);
                let reset = scenario
                    .add_spell_to_hand_from_oracle(P0, "Reset", true, "Untap target artifact.")
                    .with_mana_cost(ManaCost::NoCost)
                    .id();
                vec![rod, (reset, None)]
            },
            |_| {},
        );
        assert_rejected(verdict, "ritual_sink_unneeded");
    }

    /// Dark Ritual and a `{B}` discard spell on `swamps` Swamps beside an
    /// opponent's permanent `stage` adds, the engine offering the spell and
    /// the permanent's first ability, the state then adjusted by `adjust`.
    fn opposing_activation_verdict(
        swamps: usize,
        stage: impl FnOnce(&mut GameScenario) -> ObjectId,
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..swamps {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let ritual = scenario
            .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        let duress = scenario
            .add_spell_to_hand_from_oracle(P0, "Duress", false, DURESS_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
            .id();
        scenario.add_card_to_library_top(P0, "Filler");
        let permanent = stage(&mut scenario);
        let mut state = scenario.build().state().clone();
        adjust(&mut state);
        let offers = [offer_cast(&state, duress), offer_activation(permanent, 0)];
        verdict_offering(&state, ritual, &offers)
    }

    /// CR 602.2: an opponent's `{1}` draw only its opponents may activate,
    /// held to once each turn, is a sink of the AI's: on one Swamp it and a
    /// `{B}` discard spell cost two, which only Dark Ritual reaches, so the
    /// ritual is kept, as it is for a draw any player may activate. Two
    /// Swamps pay both, and a draw only its controller may activate is no
    /// sink of the AI's, even beside a dearer one of the same permanent that
    /// only opponents may activate: each rejects it. CR 701.21a: the AI
    /// can't sacrifice an opponent's permanent, so a draw any player may
    /// activate by sacrificing its source is no sink of the AI's either.
    #[test]
    fn an_opponent_s_permanent_the_ai_may_activate_is_a_sink() {
        let verdict = |swamps: usize, text: &'static str| {
            let well = Noted::default();
            opposing_activation_verdict(
                swamps,
                |scenario| well.note(scenario.add_artifact_from_oracle(P1, "Well", text).id()),
                |state| {
                    let well = state.objects.get_mut(&well.id()).unwrap();
                    Arc::make_mut(&mut well.abilities)[0]
                        .activation_restrictions
                        .push(ActivationRestriction::OnlyOnceEachTurn);
                },
            )
        };
        const OPPONENTS: &str = "{1}: Draw a card. Only your opponents may activate this ability.";
        assert_neutral(verdict(1, OPPONENTS), "ritual_sink_present");
        assert_rejected(verdict(2, OPPONENTS), "ritual_sink_unneeded");
        assert_rejected(verdict(1, "{1}: Draw a card."), "ritual_sink_unneeded");
        assert_rejected(
            verdict(
                1,
                "{1}: Draw a card.\n{5}: Draw a card. Only your opponents may activate this ability.",
            ),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            verdict(
                1,
                "{1}, Sacrifice Well: Draw a card. Any player may activate this ability.",
            ),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            verdict(1, "{1}: Draw a card. Any player may activate this ability."),
            "ritual_sink_present",
        );
    }

    /// CR 302.6: an opponent's summoning-sick creature's `{1}, {T}` draw only
    /// its opponents may activate is no sink while a haste grant of the AI's
    /// covers only the AI's creatures, so one Swamp rejects the ritual; once
    /// the creature isn't summoning sick, it keeps it.
    #[test]
    fn the_ai_s_haste_grant_doesn_t_wake_an_opponent_s_creature() {
        let verdict = |sick: bool| {
            let creature = Noted::default();
            opposing_activation_verdict(
                1,
                |scenario| {
                    scenario.add_enchantment_from_oracle(
                        P0,
                        "Haste Banner",
                        "Creatures you control have haste.",
                    );
                    creature.note(
                        scenario
                            .add_creature_from_oracle(
                                P1,
                                "Sage",
                                1,
                                1,
                                "{1}, {T}: Draw a card. Only your opponents may activate this ability.",
                            )
                            .id(),
                    )
                },
                |state| {
                    state
                        .objects
                        .get_mut(&creature.id())
                        .unwrap()
                        .summoning_sick = sick;
                },
            )
        };
        assert_rejected(verdict(true), "ritual_sink_unneeded");
        assert_neutral(verdict(false), "ritual_sink_present");
    }

    /// CR 602.2 + CR 701.26b: an opponent's untapper only its opponents may
    /// activate untaps the AI's tapped `{3}, {T}` pinger for four, which
    /// three Mountains make only with the ritual, so it is kept.
    #[test]
    fn an_opponent_s_untapper_the_ai_may_activate_untaps_its_tap_sink() {
        let rod = Noted::default();
        let verdict = song_verdict(
            3,
            |scenario| {
                rod.note(scenario.add_artifact_from_oracle(P0, "Rod", ROD_TEXT).id());
                let key = scenario
                    .add_artifact_from_oracle(
                        P1,
                        "Key",
                        "{1}, {T}: Untap another target artifact. Only your opponents may activate this ability.",
                    )
                    .id();
                vec![(key, Some(0))]
            },
            |state| {
                state.objects.get_mut(&rod.id()).unwrap().tapped = true;
            },
        );
        assert_neutral(verdict, "ritual_sink_untap_repeat");
    }

    /// CR 701.26b + CR 601.2h: a tapped `{3}, {T}` pinger untapped for `{1}`
    /// costs four, which four Mountains pay alone; beside a `{1}{R}` burn
    /// spell it costs six, which only the ritual reaches, so it is kept. Six
    /// Mountains pay the six, and without the burn spell the untapper's own
    /// activation, spent on the untap, adds nothing: each rejects it.
    #[test]
    fn an_untap_sequence_and_another_sink_need_the_ritual_as_a_set() {
        let verdict = |mountains: usize, burn: bool| {
            let rod = Noted::default();
            song_verdict(
                mountains,
                |scenario| {
                    rod.note(scenario.add_artifact_from_oracle(P0, "Rod", ROD_TEXT).id());
                    let mut offered = vec![offered_artifact(scenario, "Key", KEY_TEXT)];
                    if burn {
                        let shock = scenario
                            .add_spell_to_hand_from_oracle(
                                P0,
                                "Shock",
                                true,
                                "Shock deals 2 damage to any target.",
                            )
                            .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                            .id();
                        offered.push((shock, None));
                    }
                    offered
                },
                |state| {
                    state.objects.get_mut(&rod.id()).unwrap().tapped = true;
                },
            )
        };
        assert_neutral(verdict(4, true), "ritual_sink_untap_repeat");
        assert_rejected(verdict(6, true), "ritual_sink_unneeded");
        assert_rejected(verdict(4, false), "ritual_sink_unneeded");
    }

    /// CR 701.26b + CR 107.5: an untapped `{3}, {T}` pinger activated,
    /// untapped for `{1}` and activated again costs seven, which seven
    /// Mountains pay alone; beside a `{1}{R}` burn spell it costs nine,
    /// which only the ritual reaches, so it is kept. Nine Mountains pay it:
    /// rejected.
    #[test]
    fn a_repeated_tap_sink_and_another_sink_need_the_ritual_as_a_set() {
        let verdict = |mountains: usize| {
            song_verdict(
                mountains,
                |scenario| {
                    let shock = scenario
                        .add_spell_to_hand_from_oracle(
                            P0,
                            "Shock",
                            true,
                            "Shock deals 2 damage to any target.",
                        )
                        .with_mana_cost(cost(1, vec![ManaCostShard::Red]))
                        .id();
                    vec![
                        offered_artifact(scenario, "Rod", ROD_TEXT),
                        offered_artifact(scenario, "Key", KEY_TEXT),
                        (shock, None),
                    ]
                },
                |_| {},
            )
        };
        assert_neutral(verdict(7), "ritual_sink_untap_repeat");
        assert_rejected(verdict(9), "ritual_sink_unneeded");
    }

    /// CR 602.5b: on four Swamps a ritual adding `{B}{B}` reaches five, two
    /// `{2}` draws, as many as the sources pay, and a `{1}` sorcery: as a
    /// set they need it, so it is kept; five Swamps pay the set: rejected.
    #[test]
    fn a_repeated_activation_beside_a_spell_needs_the_ritual_the_sources_repeat_as_often() {
        let verdict = |swamps: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Ritual", true, "Add {B}{B}.")
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            let artifact = scenario
                .add_artifact_from_oracle(
                    P0,
                    "Engine",
                    "{2}: Draw a card. Activate no more than twice each turn.",
                )
                .id();
            let sorcery = scenario
                .add_spell_to_hand(P0, "Study", false)
                .with_ability(Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                })
                .with_mana_cost(cost(1, Vec::new()))
                .id();
            let state = scenario.build().state().clone();
            let offers = [offer_activation(artifact, 0), offer_cast(&state, sorcery)];
            verdict_offering(&state, ritual, &offers)
        };
        assert_neutral(verdict(4), "ritual_sink_present");
        assert_rejected(verdict(5), "ritual_sink_unneeded");
    }

    /// CR 107.3a + CR 701.26b: a tapped `{X}, {T}` pinger untapped for `{1}`
    /// takes whatever the ritual adds, so three Mountains keep it. An
    /// untapper beyond the ritual's reach, an untap spell of a colour the
    /// ritual's mana, all that is left, lacks, or no untapper at all, leaves
    /// it with no sink: each rejects it.
    #[test]
    fn an_untapper_lets_a_tapped_x_tap_sink_take_the_ritual_s_mana() {
        const BLAST_ROD: &str = "{X}, {T}: Rod deals X damage to any target.";
        let verdict = |untapper: Option<(&'static str, Option<ManaCostShard>)>| {
            let rod = Noted::default();
            song_verdict(
                3,
                |scenario| {
                    rod.note(scenario.add_artifact_from_oracle(P0, "Rod", BLAST_ROD).id());
                    match untapper {
                        Some((text, None)) => vec![offered_artifact(scenario, "Key", text)],
                        Some((text, Some(shard))) => {
                            let spell = scenario
                                .add_spell_to_hand_from_oracle(P0, "Reset", true, text)
                                .with_mana_cost(cost(0, vec![shard]))
                                .id();
                            vec![(spell, None)]
                        }
                        None => Vec::new(),
                    }
                },
                |state| {
                    state.objects.get_mut(&rod.id()).unwrap().tapped = true;
                },
            )
        };
        const UNTAP: &str = "Untap target artifact.";
        assert_neutral(verdict(Some((KEY_TEXT, None))), "ritual_sink_untap_repeat");
        assert_neutral(
            verdict(Some((UNTAP, Some(ManaCostShard::Red)))),
            "ritual_sink_untap_repeat",
        );
        assert_rejected_at(
            verdict(Some(("{6}, {T}: Untap another target artifact.", None))),
            "ritual_no_sink",
            5,
        );
        assert_rejected_at(
            verdict(Some((UNTAP, Some(ManaCostShard::Blue)))),
            "ritual_no_sink",
            5,
        );
        assert_rejected_at(verdict(None), "ritual_no_sink", 5);
    }

    /// CR 701.26b: a property that turns around or offers a choice of tapped
    /// status is read for a permanent that will be tapped: "not untapped"
    /// and "untapped or tapped" hold, "not tapped" and "untapped" alone
    /// fail, and a choice keeps what else it offers.
    #[test]
    fn as_if_tapped_reads_turned_and_offered_tapped_status() {
        let not = |prop: FilterProp| FilterProp::Not {
            prop: Box::new(prop),
        };
        let any_of = |props: Vec<FilterProp>| FilterProp::AnyOf { props };
        assert!(matches!(
            tapped_reading(&not(FilterProp::Untapped)),
            TappedReading::Holds
        ));
        assert!(matches!(
            tapped_reading(&not(FilterProp::Tapped)),
            TappedReading::Fails
        ));
        assert!(matches!(
            tapped_reading(&any_of(vec![FilterProp::Untapped, FilterProp::Tapped])),
            TappedReading::Holds
        ));
        assert!(matches!(
            tapped_reading(&any_of(vec![FilterProp::Untapped])),
            TappedReading::Fails
        ));
        assert!(matches!(
            tapped_reading(&not(any_of(vec![FilterProp::Untapped, FilterProp::Tapped]))),
            TappedReading::Fails
        ));
        assert!(matches!(
            tapped_reading(&any_of(vec![FilterProp::Untapped, FilterProp::Token])),
            TappedReading::Reads(FilterProp::AnyOf { props }) if props == vec![FilterProp::Token]
        ));
        let artifact = |prop: FilterProp| {
            TargetFilter::Typed(engine::types::ability::TypedFilter::card().properties(vec![prop]))
        };
        let tapped_or_not = artifact(not(FilterProp::Untapped));
        assert!(matches!(
            as_if_tapped(&tapped_or_not),
            TargetFilter::Typed(typed) if typed.properties.is_empty()
        ));
        assert_eq!(
            as_if_tapped(&artifact(not(FilterProp::Tapped))),
            TargetFilter::None
        );
    }

    /// CR 603.2h: a trigger whose instruction the AI may take only once each
    /// turn pays off once, none once the AI has taken it this turn, and
    /// still once when only another player has taken the action.
    #[test]
    fn a_once_each_turn_indicated_action_trigger_pays_off_until_taken() {
        let mut scenario = GameScenario::new();
        let watcher = scenario
            .add_enchantment_from_oracle(
                P0,
                "Watcher",
                "Whenever a creature you control becomes the target of a spell or ability you control, draw a card.",
            )
            .id();
        let base = scenario.build().state().clone();
        let entry = base.objects[&watcher]
            .trigger_definitions
            .iter_unchecked()
            .next()
            .expect("the trigger parses")
            .clone();
        let ledger = base.objects[&watcher].trigger_definition_ref(&entry);
        let mut indicated = entry.definition.clone();
        indicated.constraint = Some(TriggerConstraint::OncePerTurn {
            spent_by: TriggerLimitSpend::IndicatedAction,
        });
        let cap = |state: &GameState, controller: PlayerId| {
            let candidate = CandidateAction {
                action: GameAction::PassPriority,
                metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
            };
            let decision = AiDecisionContext {
                waiting_for: WaitingFor::Priority { player: AI },
                candidates: Vec::new(),
            };
            let config = AiConfig::default();
            let context = AiContext::empty(&config.weights);
            let ctx = PolicyContext {
                state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            trigger_turn_cap(&ctx, &indicated, &ledger, controller)
        };
        assert_eq!(cap(&base, AI), Some(1));
        let mut taken = base.clone();
        taken
            .trigger_indicated_actions_this_turn
            .insert((ledger.clone(), AI));
        assert_eq!(cap(&taken, AI), Some(0));
        let mut by_another = base.clone();
        by_another
            .trigger_indicated_actions_this_turn
            .insert((ledger.clone(), P1));
        assert_eq!(cap(&by_another, AI), Some(1));
        // CR 603.2h: the action is the trigger's controller's to take.
        assert_eq!(cap(&by_another, P1), Some(0));
    }

    /// CR 106.1a + CR 701.26b: with the ritual's red mana all that is left, a
    /// `{U}` untapper can't untap a tapped `{3}, {T}` pinger, but a dearer
    /// `{2}` one still can for five, which three Mountains make only with
    /// the ritual: the `{U}` one is passed over, not the end of the search.
    #[test]
    fn an_untapper_of_a_colour_the_ritual_lacks_is_passed_over() {
        let check = |keys: &[&str]| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Seething Song", true, SEETHING_SONG_TEXT)
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]))
                .id();
            let rod = scenario.add_artifact_from_oracle(P0, "Rod", ROD_TEXT).id();
            for key in keys {
                scenario.add_artifact_from_oracle(P0, "Key", key);
            }
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&rod).unwrap().tapped = true;
            let candidate = CandidateAction {
                action: offer_cast(&state, ritual),
                metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
            };
            let decision = AiDecisionContext {
                waiting_for: WaitingFor::Priority { player: AI },
                candidates: Vec::new(),
            };
            let config = AiConfig::default();
            let context = AiContext::empty(&config.weights);
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            let mut output = ManaSupply::default();
            output.add(ManaType::Red, 5);
            let cast = RitualCast::new(ritual, cost(2, vec![ManaCostShard::Red]), output);
            let pass = SinkPass {
                available: 3,
                reach: 5,
                colors: Some(&output),
                cost: &cast.cost,
                output: &cast.output,
                excluded: &[],
            };
            untaps_need_the_ritual(&ctx, &cast, &pass, &[])
        };
        const BLUE_KEY: &str = "{U}, {T}: Untap another target artifact.";
        const DEAR_KEY: &str = "{2}, {T}: Untap another target artifact.";
        assert!(check(&[BLUE_KEY, DEAR_KEY]));
        assert!(!check(&[BLUE_KEY]));
    }

    /// CR 602.5d: an opponent's sorcery-speed `{1}` draw only its opponents
    /// may activate waits for the AI's own main phase, even beside a static
    /// of the AI's that lets abilities be activated as an instant but names
    /// none of the opponent's: on an opponent's end step Dark Ritual on one
    /// Swamp has no sink; in the AI's main phase the draw, not offered,
    /// keeps it.
    #[test]
    fn an_opponent_s_sorcery_speed_ability_waits_for_the_ai_s_main_phase() {
        let verdict = |end_step: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Dark Ritual", true, DARK_RITUAL_TEXT)
                .with_mana_cost(cost(0, vec![ManaCostShard::Black]))
                .id();
            scenario
                .add_artifact_from_oracle(P0, "Permission", "")
                .with_static(StaticMode::ActivateAsInstant {
                    cost_category: CostCategory::ManaOnly,
                    keyword: None,
                });
            let well = scenario
                .add_artifact_from_oracle(
                    P1,
                    "Well",
                    "{1}: Draw a card. Only your opponents may activate this ability.",
                )
                .id();
            let mut state = scenario.build().state().clone();
            Arc::make_mut(&mut state.objects.get_mut(&well).unwrap().abilities)[0]
                .activation_restrictions
                .push(ActivationRestriction::AsSorcery);
            if end_step {
                opponent_end_step(&mut state);
            }
            verdict_offering(&state, ritual, &[])
        };
        assert_rejected_at(verdict(true), "ritual_no_sink", 3);
        assert_neutral(verdict(false), "ritual_sink_activation");
    }

    /// CR 107.3a + CR 701.26b: a tapped `{X}, {T}` pinger an untapper lets
    /// the AI activate takes the ritual's mana only when it adds some: on
    /// five Mountains, a reach of seven needs it, and a reach of five, no
    /// more than the Mountains pay, doesn't.
    #[test]
    fn a_tapped_x_tap_sink_needs_the_ritual_only_for_mana_it_adds() {
        let check = |reach: u32| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..5 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let ritual = scenario
                .add_spell_to_hand_from_oracle(P0, "Seething Song", true, SEETHING_SONG_TEXT)
                .with_mana_cost(cost(2, vec![ManaCostShard::Red]))
                .id();
            let rod = scenario
                .add_artifact_from_oracle(P0, "Rod", "{X}, {T}: Rod deals X damage to any target.")
                .id();
            scenario.add_artifact_from_oracle(P0, "Key", KEY_TEXT);
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&rod).unwrap().tapped = true;
            let candidate = CandidateAction {
                action: offer_cast(&state, ritual),
                metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
            };
            let decision = AiDecisionContext {
                waiting_for: WaitingFor::Priority { player: AI },
                candidates: Vec::new(),
            };
            let config = AiConfig::default();
            let context = AiContext::empty(&config.weights);
            let ctx = PolicyContext {
                state: &state,
                decision: &decision,
                candidate: &candidate,
                ai_player: AI,
                config: &config,
                context: &context,
                cast_facts: None,
                search_depth: crate::policies::context::SearchDepth::Root,
            };
            let mut output = ManaSupply::default();
            output.add(ManaType::Red, 5);
            let cast = RitualCast::new(ritual, cost(2, vec![ManaCostShard::Red]), output);
            let pass = SinkPass {
                available: 5,
                reach,
                colors: None,
                cost: &cast.cost,
                output: &cast.output,
                excluded: &[],
            };
            untaps_need_the_ritual(&ctx, &cast, &pass, &[])
        };
        assert!(check(7));
        assert!(!check(5));
    }

    const TIMELESS_DRAGON_TEXT: &str = "Flying\nPlainscycling {2} ({2}, Discard this card: Search your library for a Plains card, reveal it, put it into your hand, then shuffle.)\nEternalize {2}{W}{W} ({2}{W}{W}, Exile this card from your graveyard: Create a token that's a copy of it, except it's a 4/4 black Zombie Dragon with no mana cost. Eternalize only as a sorcery.)";
    const REST_IN_PEACE_TEXT: &str = "When this enchantment enters, exile all graveyards.\nIf a card or token would be put into a graveyard from anywhere, exile it instead.";

    /// Dark Ritual beside `lands` with the AI's land drop used, `stage`
    /// adding the rest and `adjust` then changing the state, judged against
    /// every action the engine offers.
    fn engine_offered_verdict(
        lands: &[(ManaColor, usize)],
        stage: impl FnOnce(&mut GameScenario),
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        let (mut state, ritual, _) = land_board(lands, |scenario| {
            stage(scenario);
            Vec::new()
        });
        state.lands_played_this_turn = 1;
        state.players[0].lands_played_this_turn = 1;
        adjust(&mut state);
        let offers: Vec<GameAction> = engine::ai_support::candidate_actions(&state)
            .into_iter()
            .map(|candidate| candidate.action)
            .collect();
        verdict_offering(&state, ritual, &offers)
    }

    /// The `{3}{W}{W}` dragon in the AI's hand.
    fn add_timeless_dragon(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_creature_to_hand_from_oracle(P0, "Timeless Dragon", 5, 5, TIMELESS_DRAGON_TEXT)
            .with_mana_cost(cost(3, vec![ManaCostShard::White; 2]))
            .id()
    }

    /// CR 702.29a + CR 702.129a + CR 601.2h: plainscycling puts Timeless
    /// Dragon into the graveyard, and eternalizing it from there costs
    /// `{2}{W}{W}` more, `{4}{W}{W}` in all. A Swamp and four Plains make
    /// five, so Dark Ritual is kept; with a fifth Plains the six pay it, and
    /// it is rejected. Beside that fifth Plains, a `{1}` creature makes
    /// seven with the cycle and eternalize, which only the ritual pays,
    /// though the Dragon's own cast beside it is six; a `{2}` creature
    /// keeps it too. Rest in Peace exiles the cycled card instead (CR
    /// 614.1a), and outside the AI's main phase eternalize, a sorcery-speed
    /// ability, can't follow: each is rejected.
    #[test]
    fn a_cycled_card_s_graveyard_ability_is_paid_for_with_its_cycling() {
        let verdict = |plains: usize, extra: Option<u32>, rest_in_peace: bool, main: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 1), (ManaColor::White, plains)],
                |scenario| {
                    add_timeless_dragon(scenario);
                    if let Some(generic) = extra {
                        scenario
                            .add_creature_to_hand(P0, "Extra", 1, 1)
                            .with_mana_cost(cost(generic, Vec::new()));
                    }
                    if rest_in_peace {
                        scenario.add_enchantment_from_oracle(
                            P1,
                            "Rest in Peace",
                            REST_IN_PEACE_TEXT,
                        );
                    }
                },
                |state| {
                    if !main {
                        opponent_end_step(state);
                    }
                },
            )
        };
        assert_neutral(
            verdict(4, None, false, true),
            "ritual_sink_graveyard_follow_up",
        );
        assert_rejected(verdict(5, None, false, true), "ritual_sink_unneeded");
        assert_neutral(verdict(5, Some(1), false, true), "ritual_sink_present");
        assert_rejected(verdict(5, Some(1), true, true), "ritual_sink_unneeded");
        assert_neutral(verdict(5, Some(2), false, true), "ritual_sink_present");
        assert_rejected(verdict(4, None, true, true), "ritual_sink_unneeded");
        assert_rejected(verdict(4, None, false, false), "ritual_sink_unneeded");
    }

    /// CR 702.29a + CR 702.138a: a creature cycled for `{1}` escapes from
    /// the graveyard for `{3}{B}` and two other cards there, `{4}{B}` in
    /// all, beyond four Swamps. Dark Ritual joins the graveyard as it
    /// resolves, so with one card already there escape is paid and the
    /// ritual kept; with none it isn't, since the cycled card is no other
    /// card to exile. CR 702.133a: a sorcery cycled for `{1}` is cast again
    /// with jump-start for `{3}{B}` only by discarding another card from
    /// the hand, which it has left: with a land card beside it the ritual
    /// is kept, and alone it isn't.
    #[test]
    fn a_cycled_card_s_graveyard_cast_needs_cards_other_than_itself() {
        let escape = |graveyard_cards: usize| {
            engine_offered_verdict(
                &[(ManaColor::Black, 4)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            "Escaping Cycler",
                            2,
                            2,
                            "Cycling {1}\nEscape—{3}{B}, Exile two other cards from your graveyard.",
                        )
                        .with_mana_cost(cost(5, vec![ManaCostShard::Black; 2]));
                    for _ in 0..graveyard_cards {
                        scenario.add_land_to_graveyard(P0, "Spent Land");
                    }
                },
                |_| {},
            )
        };
        assert_neutral(escape(1), "ritual_sink_graveyard_follow_up");
        assert_rejected(escape(0), "ritual_sink_unneeded");
        let jump_start = |land_cards: usize| {
            engine_offered_verdict(
                &[(ManaColor::Black, 4)],
                |scenario| {
                    scenario
                        .add_spell_to_hand_from_oracle(
                            P0,
                            "Jumping Cycler",
                            false,
                            "Draw a card.\nCycling {1}\nJump-start",
                        )
                        .with_mana_cost(cost(3, vec![ManaCostShard::Black]));
                    for _ in 0..land_cards {
                        scenario.add_land_to_hand(P0, "Swamp");
                    }
                },
                |_| {},
            )
        };
        assert_neutral(jump_start(1), "ritual_sink_graveyard_follow_up");
        assert_rejected(jump_start(0), "ritual_sink_unneeded");
    }

    /// CR 701.9a: a `{1}` hand ability that discards its card puts it into
    /// the graveyard, where eternalize costs `{2}{W}{W}` more, five in all,
    /// beyond a Swamp and three Plains, so Dark Ritual is kept. Revealing
    /// it keeps it in hand, so nothing follows and the ritual is rejected.
    #[test]
    fn only_a_hand_ability_that_discards_its_card_reaches_the_graveyard() {
        let verdict = |spends: &str| {
            let text = format!(
                "{{1}}, {spends}: You gain 1 life. Activate only once each turn.\nEternalize {{2}}{{W}}{{W}}"
            );
            engine_offered_verdict(
                &[(ManaColor::Black, 1), (ManaColor::White, 3)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(P0, "Shown Card", 2, 2, &text)
                        .with_mana_cost(cost(7, vec![ManaCostShard::White]));
                },
                |_| {},
            )
        };
        assert_neutral(
            verdict("Discard this card"),
            "ritual_sink_graveyard_follow_up",
        );
        assert_rejected(
            verdict("Reveal this card from your hand"),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.21a + CR 702.84a: a creature that sacrifices itself for `{1}`
    /// is unearthed from the graveyard for `{2}{B}`, four in all, beyond
    /// three Swamps, so Dark Ritual is kept. One whose `{1}` ability keeps
    /// it on the battlefield, or under Rest in Peace, can't be unearthed
    /// after it: each is rejected.
    #[test]
    fn a_sacrificed_permanent_s_graveyard_ability_is_paid_for_with_its_sacrifice() {
        const SACRIFICED: &str = "{1}, Sacrifice this creature: You gain 2 life.\nUnearth {2}{B}";
        const KEPT: &str = "{1}: This creature gains flying until end of turn.\nUnearth {2}{B}";
        let verdict = |text: &str, rest_in_peace: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 3)],
                |scenario| {
                    scenario.add_creature_from_oracle(P0, "Returning Creature", 2, 2, text);
                    if rest_in_peace {
                        scenario.add_enchantment_from_oracle(
                            P1,
                            "Rest in Peace",
                            REST_IN_PEACE_TEXT,
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(
            verdict(SACRIFICED, false),
            "ritual_sink_graveyard_follow_up",
        );
        assert_rejected(verdict(KEPT, false), "ritual_sink_unneeded");
        assert_rejected(verdict(SACRIFICED, true), "ritual_sink_unneeded");
    }

    /// CR 107.3a: a card cycled for `{1}` with an `{X}{B}` ability in the
    /// graveyard takes any amount of mana after the cycle: X as large as
    /// three Swamps and Dark Ritual reach is beyond the Swamps, so the
    /// ritual is kept. An `{X}{4}{B}` ability is out of reach even at X = 0
    /// beside the cycle, and the ritual is rejected.
    #[test]
    fn a_cycled_card_s_x_graveyard_ability_takes_any_amount() {
        let verdict = |ability_cost: &str| {
            let text = format!(
                "Cycling {{1}}\n{ability_cost}, Exile this card from your graveyard: Target creature gets -X/-X until end of turn."
            );
            engine_offered_verdict(
                &[(ManaColor::Black, 3)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(P0, "Shrinking Cycler", 2, 2, &text)
                        .with_mana_cost(cost(7, vec![ManaCostShard::Black]));
                },
                |_| {},
            )
        };
        assert_neutral(verdict("{X}{B}"), "ritual_sink_graveyard_follow_up");
        assert_rejected(verdict("{X}{4}{B}"), "ritual_sink_unneeded");
    }

    /// CR 608.2n: a `{1}{B}` sorcery resolves into the graveyard, where
    /// `{2}{B}` and exiling it gains life, five in all, beyond four Swamps,
    /// so Dark Ritual is kept. Without that ability, or under Rest in Peace
    /// (CR 614.1a), the sorcery alone is payable and the ritual rejected.
    #[test]
    fn a_resolved_spell_s_graveyard_ability_is_paid_for_with_its_cast() {
        const RETURNING: &str =
            "Draw a card.\n{2}{B}, Exile this card from your graveyard: You gain 3 life.";
        let verdict = |text: &'static str, rest_in_peace: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 4)],
                |scenario| {
                    scenario
                        .add_spell_to_hand_from_oracle(P0, "Lingering Sorcery", false, text)
                        .with_mana_cost(cost(1, vec![ManaCostShard::Black]));
                    if rest_in_peace {
                        scenario.add_enchantment_from_oracle(
                            P1,
                            "Rest in Peace",
                            REST_IN_PEACE_TEXT,
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(RETURNING, false), "ritual_sink_present");
        assert_rejected(verdict("Draw a card.", false), "ritual_sink_unneeded");
        assert_rejected(verdict(RETURNING, true), "ritual_sink_unneeded");
    }

    /// CR 701.21a + CR 702.84a: a creature that sacrifices itself for no
    /// mana is still a sink for its unearth, `{2}{B}`, beyond two Swamps:
    /// Dark Ritual is kept. CR 118.3: a graveyard ability that sacrifices a
    /// creature can't sacrifice the card itself, gone from the battlefield,
    /// so with no other creature it doesn't follow its `{1}` sacrifice and
    /// three Swamps reject the ritual; beside another creature the `{3}{B}`
    /// in all keeps it.
    #[test]
    fn a_sacrificed_card_s_follow_up_is_weighed_without_it() {
        const FREE: &str = "Sacrifice this creature: You gain 2 life.\nUnearth {2}{B}";
        const RETURNS: &str = "{1}, Sacrifice this creature: You gain 2 life.\n{2}{B}, Sacrifice a creature: Return this card from your graveyard to the battlefield.";
        let verdict = |swamps: usize, text: &'static str, other_creature: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, swamps)],
                |scenario| {
                    scenario.add_creature_from_oracle(P0, "Returning Creature", 2, 2, text);
                    if other_creature {
                        scenario.add_creature(P0, "Spare Bear", 2, 2);
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(2, FREE, false), "ritual_sink_graveyard_follow_up");
        assert_rejected(verdict(3, RETURNS, false), "ritual_sink_unneeded");
        assert_neutral(verdict(3, RETURNS, true), "ritual_sink_graveyard_follow_up");
    }

    /// CR 601.3: a static letting the AI cast creature spells from its
    /// graveyard casts a creature cycled for `{1}` again for `{2}{B}`, four
    /// in all, beyond three Swamps, so Dark Ritual is kept. Without it, the
    /// cycle and the cast from hand are each payable and it is rejected.
    #[test]
    fn a_graveyard_cast_permission_follows_a_cycled_card() {
        let verdict = |permission: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 3)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            "Returning Walker",
                            2,
                            2,
                            "Cycling {1}",
                        )
                        .with_mana_cost(cost(2, vec![ManaCostShard::Black]));
                    if permission {
                        scenario.add_enchantment_from_oracle(
                            P0,
                            "Open Crypt",
                            "You may cast creature spells from your graveyard.",
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(true), "ritual_sink_graveyard_follow_up");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 601.2f: a creature cycled for `{1}` and cast again for `{2}{B}` by
    /// a graveyard permission is paid by four Swamps, so Dark Ritual is
    /// rejected. With creature spells costing `{1}` less, the cast's price
    /// after the cycle isn't priced here, and the ritual is kept.
    #[test]
    fn a_reduced_graveyard_cast_after_a_cycle_takes_any_amount() {
        let verdict = |reduced: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 4)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            "Returning Walker",
                            2,
                            2,
                            "Cycling {1}",
                        )
                        .with_mana_cost(cost(2, vec![ManaCostShard::Black]));
                    scenario.add_enchantment_from_oracle(
                        P0,
                        "Open Crypt",
                        "You may cast creature spells from your graveyard.",
                    );
                    if reduced {
                        scenario.add_enchantment_from_oracle(
                            P0,
                            "Thrifty Shrine",
                            "Creature spells you cast cost {1} less to cast.",
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(true), "ritual_sink_graveyard_follow_up");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 702.66a: a creature cycled for `{1}` returns from the graveyard for
    /// `{2}{B}` by exiling two other cards there, four in all, and a `{4}{B}`
    /// delve sorcery beside it costs `{B}` with all four graveyard cards, so
    /// five Swamps seem to pay both. The return leaves delve two cards, so
    /// the set may not have the cards it is priced with and Dark Ritual is
    /// kept; without the sorcery, the cycle and return are paid and it is
    /// rejected.
    #[test]
    fn a_graveyard_follow_up_that_exiles_shares_the_graveyard_with_delve() {
        let verdict = |delve_spell: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 5)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            "Hungry Cycler",
                            2,
                            2,
                            "Cycling {1}\n{2}{B}, Exile two other cards from your graveyard: Return this card from your graveyard to the battlefield.",
                        )
                        .with_mana_cost(cost(1, vec![ManaCostShard::Black]));
                    if delve_spell {
                        scenario
                            .add_spell_to_hand_from_oracle(
                                P0,
                                "Deep Study",
                                false,
                                "Delve\nDraw two cards.",
                            )
                            .with_mana_cost(cost(4, vec![ManaCostShard::Black]));
                    }
                    for _ in 0..4 {
                        scenario.add_land_to_graveyard(P0, "Spent Land");
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(true), "ritual_sink_present");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 702.129a + CR 702.66a: eternalize exiles only the cycled card
    /// itself, leaving the graveyard cards a `{4}{B}` delve sorcery is
    /// priced with, so two Swamps and five Plains pay the plainscycling,
    /// the eternalize and the sorcery at `{B}` with four cards there, and
    /// Dark Ritual is rejected.
    #[test]
    fn a_follow_up_exiling_only_its_card_leaves_the_graveyard_to_delve() {
        let verdict = engine_offered_verdict(
            &[(ManaColor::Black, 2), (ManaColor::White, 5)],
            |scenario| {
                add_timeless_dragon(scenario);
                scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Deep Study",
                        false,
                        "Delve\nDraw two cards.",
                    )
                    .with_mana_cost(cost(4, vec![ManaCostShard::Black]));
                for _ in 0..4 {
                    scenario.add_land_to_graveyard(P0, "Spent Land");
                }
            },
            |_| {},
        );
        assert_rejected(verdict, "ritual_sink_unneeded");
    }

    /// CR 601.2f: a `{2}{B}` sorcery cycled for `{0}` is flashed back for
    /// `{3}{B}`, paid by four Swamps, as is its cast from hand, so Dark
    /// Ritual is rejected. With noncreature spells costing `{1}` more, or
    /// with the card's own "this spell costs `{1}` more", the flashback's
    /// printed price isn't its price, and the ritual is kept; the cast from
    /// hand, at `{3}{B}`, is still paid by the Swamps.
    #[test]
    fn a_raised_graveyard_cast_after_a_cycle_takes_any_amount() {
        let verdict = |raised: bool, rider: &str| {
            engine_offered_verdict(
                &[(ManaColor::Black, 4)],
                |scenario| {
                    scenario
                        .add_spell_to_hand_from_oracle(
                            P0,
                            "Recurring Study",
                            false,
                            &format!("{rider}Draw a card.\nCycling {{0}}\nFlashback {{3}}{{B}}"),
                        )
                        .with_mana_cost(cost(2, vec![ManaCostShard::Black]));
                    if raised {
                        scenario.add_enchantment_from_oracle(
                            P1,
                            "Taxing Shrine",
                            "Noncreature spells cost {1} more to cast.",
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(true, ""), "ritual_sink_graveyard_follow_up");
        assert_rejected(verdict(false, ""), "ritual_sink_unneeded");
        assert_neutral(
            verdict(false, "This spell costs {1} more to cast.\n"),
            "ritual_sink_graveyard_follow_up",
        );
    }

    /// CR 118.7: with creatures' activated abilities costing `{2}` less, a
    /// creature's unearth read on the battlefield costs `{B}`, but in the
    /// graveyard the card is no creature the AI controls and it costs
    /// `{2}{B}`. Its price there isn't known, so beside its `{1}` sacrifice
    /// on three Swamps Dark Ritual is kept; without the reduction, the
    /// sacrifice and unearth are paid by four Swamps and it is rejected.
    #[test]
    fn a_modified_graveyard_ability_after_a_sacrifice_takes_any_amount() {
        let verdict = |swamps: usize, modified: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, swamps)],
                |scenario| {
                    scenario.add_creature_from_oracle(
                        P0,
                        "Returning Creature",
                        2,
                        2,
                        "{1}, Sacrifice this creature: You gain 2 life.\nUnearth {2}{B}",
                    );
                    if modified {
                        scenario.add_enchantment_from_oracle(
                            P0,
                            "Easing Shrine",
                            "Activated abilities of creatures you control cost {2} less to activate.",
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(3, true), "ritual_sink_graveyard_follow_up");
        assert_rejected(verdict(4, false), "ritual_sink_unneeded");
    }

    /// CR 107.3a + CR 608.2n: a `{1}{B}` sorcery resolves into the graveyard,
    /// where an `{X}{B}` ability takes the most X Dark Ritual's reach on
    /// four Swamps leaves, beyond the Swamps, so the ritual is kept. An
    /// `{X}{4}{B}` ability is out of reach beside the cast even at X = 0,
    /// and the ritual is rejected.
    #[test]
    fn a_resolved_spell_s_x_graveyard_ability_is_kept_only_within_reach() {
        let verdict = |ability_cost: &str| {
            let text = format!(
                "Draw a card.\n{ability_cost}, Exile this card from your graveyard: Target creature gets -X/-X until end of turn."
            );
            engine_offered_verdict(
                &[(ManaColor::Black, 4)],
                |scenario| {
                    scenario
                        .add_spell_to_hand_from_oracle(P0, "Lingering Hex", false, &text)
                        .with_mana_cost(cost(1, vec![ManaCostShard::Black]));
                },
                |_| {},
            )
        };
        assert_neutral(verdict("{X}{B}"), "ritual_sink_present");
        assert_rejected(verdict("{X}{4}{B}"), "ritual_sink_unneeded");
    }

    /// CR 118.7 + CR 608.2n: a `{1}{B}` sorcery and its `{2}{B}` graveyard
    /// ability after it resolves cost five, paid by five Swamps, so Dark
    /// Ritual is rejected. With activated abilities costing `{1}` less on
    /// the board, the ability's cost read on the stack may not be its cost
    /// in the graveyard, so the price isn't known and the ritual is kept.
    #[test]
    fn a_resolved_spell_s_modified_graveyard_ability_takes_any_amount() {
        let verdict = |modified: bool| {
            engine_offered_verdict(
                &[(ManaColor::Black, 5)],
                |scenario| {
                    scenario
                        .add_spell_to_hand_from_oracle(
                            P0,
                            "Lingering Hex",
                            false,
                            "Draw a card.\n{2}{B}, Exile this card from your graveyard: You gain 3 life.",
                        )
                        .with_mana_cost(cost(1, vec![ManaCostShard::Black]));
                    if modified {
                        scenario.add_enchantment_from_oracle(
                            P0,
                            "Easing Shrine",
                            "Activated abilities of creatures you control cost {1} less to activate.",
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(true), "ritual_sink_present");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// A free self-sacrifice whose unearth, `{9}{B}`, is out of Dark Ritual's
    /// reach on three Swamps sinks nothing: with nothing else, the ritual
    /// has no sink.
    #[test]
    fn a_free_sacrifice_without_a_follow_up_in_reach_is_no_sink() {
        let verdict = engine_offered_verdict(
            &[(ManaColor::Black, 3)],
            |scenario| {
                scenario.add_creature_from_oracle(
                    P0,
                    "Returning Creature",
                    2,
                    2,
                    "Sacrifice this creature: You gain 2 life.\nUnearth {9}{B}",
                );
            },
            |_| {},
        );
        assert_rejected(verdict, "ritual_no_sink");
    }

    const DEMONIC_TUTOR_TEXT: &str =
        "Search your library for a card, put that card into your hand, then shuffle.";
    const SIGN_IN_BLOOD_TEXT: &str = "Target player draws two cards and loses 2 life.";

    /// Sign in Blood, a `{B}{B}` sorcery, in the AI's library.
    fn add_sign_in_blood_to_library(scenario: &mut GameScenario) {
        scenario
            .add_spell_to_library_top(P0, "Sign in Blood", false)
            .from_oracle_text(SIGN_IN_BLOOD_TEXT)
            .with_mana_cost(cost(0, vec![ManaCostShard::Black; 2]));
    }

    /// Dark Ritual on `swamps` Swamps beside a `tutor` in hand, a sorcery or
    /// instant with `text` at `tutor_cost`, with `stage` setting out the
    /// rest, and the opponent at 2 life.
    fn search_verdict(
        swamps: usize,
        tutor: (bool, &str, ManaCost),
        stage: impl FnOnce(&mut GameScenario),
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        search_verdict_on(&[(ManaColor::Black, swamps)], tutor, stage, adjust)
    }

    /// [`search_verdict`] on `lands` of each colour.
    fn search_verdict_on(
        lands: &[(ManaColor, usize)],
        tutor: (bool, &str, ManaCost),
        stage: impl FnOnce(&mut GameScenario),
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        let (instant, text, tutor_cost) = tutor;
        engine_offered_verdict(
            lands,
            |scenario| {
                scenario
                    .add_spell_to_hand_from_oracle(P0, "Seeking Rite", instant, text)
                    .with_mana_cost(tutor_cost);
                stage(scenario);
            },
            |state| {
                state.players[1].life = 2;
                adjust(state);
            },
        )
    }

    /// Demonic Tutor in hand on `swamps` Swamps.
    fn demonic_tutor_verdict(
        swamps: usize,
        stage: impl FnOnce(&mut GameScenario),
    ) -> PolicyVerdict {
        search_verdict(
            swamps,
            (
                false,
                DEMONIC_TUTOR_TEXT,
                cost(1, vec![ManaCostShard::Black]),
            ),
            stage,
            |_| {},
        )
    }

    /// CR 701.23a + CR 601.2h: on two Swamps Dark Ritual reaches four, and
    /// Demonic Tutor then Sign in Blood from the library cost `{1}{B}{B}{B}`,
    /// which only the ritual pays, so it is kept. With only lands in the
    /// library, or only a `{4}{B}` sorcery out of reach, the tutor alone is
    /// paid by the Swamps, and it is rejected. On four Swamps the Swamps pay
    /// the tutor and Sign in Blood, and it is rejected, unless a `{1}{B}`
    /// sorcery in hand makes a set of six only the ritual pays.
    #[test]
    fn a_tutor_and_the_spell_it_finds_are_paid_for_together() {
        assert_neutral(
            demonic_tutor_verdict(2, add_sign_in_blood_to_library),
            "ritual_sink_present",
        );
        assert_rejected(
            demonic_tutor_verdict(2, |scenario| {
                scenario.add_land_to_library_top(P0, "Swamp");
                scenario.add_land_to_library_top(P0, "Island");
            }),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            demonic_tutor_verdict(2, |scenario| {
                scenario
                    .add_spell_to_library_top(P0, "Heavy Verdict", false)
                    .from_oracle_text("Destroy target creature.")
                    .with_mana_cost(cost(4, vec![ManaCostShard::Black]));
            }),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            demonic_tutor_verdict(4, add_sign_in_blood_to_library),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            demonic_tutor_verdict(4, |scenario| {
                add_sign_in_blood_to_library(scenario);
                scenario
                    .add_spell_to_hand_from_oracle(P0, "Quick Study", false, "Draw a card.")
                    .with_mana_cost(cost(1, vec![ManaCostShard::Black]));
            }),
            "ritual_sink_present",
        );
    }

    /// CR 106.1a: on one Swamp, Dark Ritual's `{B}{B}{B}` is all that is
    /// left once it is cast; a `{B}` tutor then a `{U}` sorcery it finds
    /// need blue, so the Swamp pays the tutor alone and it is rejected.
    #[test]
    fn a_found_spell_the_ritual_s_colours_cannot_pay_is_no_follow_up() {
        let verdict = search_verdict(
            1,
            (
                false,
                DEMONIC_TUTOR_TEXT,
                cost(0, vec![ManaCostShard::Black]),
            ),
            |scenario| {
                scenario
                    .add_spell_to_library_top(P0, "Brainstorm Echo", false)
                    .from_oracle_text("Draw a card.")
                    .with_mana_cost(cost(0, vec![ManaCostShard::Blue]));
            },
            |_| {},
        );
        assert_rejected(verdict, "ritual_sink_unneeded");
    }

    /// CR 701.23a: a search finds only what its filter admits. A
    /// creature-only tutor finds no Sign in Blood, and Dark Ritual on two
    /// Swamps is rejected; a `{B}{B}` creature keeps it. A `{B}` tutor for
    /// a card of mana value 2 or less finds no `{1}{B}{B}` sorcery, which
    /// would cost three with it, and it is rejected; a `{B}{B}` one keeps it.
    #[test]
    fn a_search_follow_up_is_a_card_its_filter_admits() {
        let creature_tutor = |stage: fn(&mut GameScenario)| {
            search_verdict(
                2,
                (
                    false,
                    "Search your library for a creature card, reveal it, put it into your hand, then shuffle.",
                    cost(1, vec![ManaCostShard::Black]),
                ),
                stage,
                |_| {},
            )
        };
        assert_rejected(
            creature_tutor(add_sign_in_blood_to_library),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            creature_tutor(|scenario| {
                scenario
                    .add_creature_to_library_top(P0, "Night Stalker", 2, 2)
                    .with_mana_cost(cost(0, vec![ManaCostShard::Black; 2]));
            }),
            "ritual_sink_present",
        );
        let narrow_tutor = |found_cost: ManaCost| {
            search_verdict(
                2,
                (
                    false,
                    "Search your library for a card with mana value 2 or less, reveal it, put it into your hand, then shuffle.",
                    cost(0, vec![ManaCostShard::Black]),
                ),
                |scenario| {
                    scenario
                        .add_spell_to_library_top(P0, "Grim Insight", false)
                        .from_oracle_text("Draw a card.")
                        .with_mana_cost(found_cost);
                },
                |_| {},
            )
        };
        assert_rejected(
            narrow_tutor(cost(1, vec![ManaCostShard::Black; 2])),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            narrow_tutor(cost(0, vec![ManaCostShard::Black; 2])),
            "ritual_sink_present",
        );
    }

    /// CR 603.6a: a `{1}{B}` creature that searches for a card as it enters
    /// is paid for with Sign in Blood it finds, `{1}{B}{B}{B}`, which only
    /// Dark Ritual pays on two Swamps, so it is kept; with only lands to
    /// find, the creature alone is paid by the Swamps and it is rejected.
    #[test]
    fn a_permanent_searching_as_it_enters_is_paid_for_with_what_it_finds() {
        let verdict = |stage: fn(&mut GameScenario)| {
            engine_offered_verdict(
                &[(ManaColor::Black, 2)],
                |scenario| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            "Grave Scout",
                            1,
                            1,
                            "When this creature enters, search your library for a card, put it into your hand, then shuffle.",
                        )
                        .with_mana_cost(cost(1, vec![ManaCostShard::Black]));
                    stage(scenario);
                },
                |_| {},
            )
        };
        assert_neutral(verdict(add_sign_in_blood_to_library), "ritual_sink_present");
        assert_rejected(
            verdict(|scenario| {
                scenario.add_land_to_library_top(P0, "Swamp");
            }),
            "ritual_sink_unneeded",
        );
    }

    /// CR 602.2 + CR 701.23a: an artifact's `{1}, {T}` search then Sign in
    /// Blood it finds cost `{1}{B}{B}`, which only Dark Ritual pays on two
    /// Swamps, so it is kept; with only lands to find, the Swamps pay the
    /// activation alone and it is rejected.
    #[test]
    fn an_activated_search_is_paid_for_with_what_it_finds() {
        let verdict = |stage: fn(&mut GameScenario)| {
            engine_offered_verdict(
                &[(ManaColor::Black, 2)],
                |scenario| {
                    scenario.add_artifact_from_oracle(
                        P0,
                        "Seeking Lens",
                        "{1}, {T}: Search your library for a card, put it into your hand, then shuffle.",
                    );
                    stage(scenario);
                },
                |_| {},
            )
        };
        assert_neutral(
            verdict(add_sign_in_blood_to_library),
            "ritual_sink_search_follow_up",
        );
        assert_rejected(
            verdict(|scenario| {
                scenario.add_land_to_library_top(P0, "Swamp");
            }),
            "ritual_sink_unneeded",
        );
    }

    /// CR 304.1 + CR 307.1: in the opponent's end step an instant tutor
    /// finds only what can be cast then. Sign in Blood, a sorcery, can't
    /// be, so Dark Ritual on two Swamps is rejected; a `{B}{B}` instant can,
    /// and it is kept.
    #[test]
    fn an_instant_search_outside_a_main_phase_finds_only_instants() {
        let verdict = |instant: bool| {
            search_verdict(
                2,
                (
                    true,
                    DEMONIC_TUTOR_TEXT,
                    cost(1, vec![ManaCostShard::Black]),
                ),
                |scenario| {
                    scenario
                        .add_spell_to_library_top(P0, "Night Insight", instant)
                        .from_oracle_text(SIGN_IN_BLOOD_TEXT)
                        .with_mana_cost(cost(0, vec![ManaCostShard::Black; 2]));
                },
                opponent_end_step,
            )
        };
        assert_rejected(verdict(false), "ritual_sink_unneeded");
        assert_neutral(verdict(true), "ritual_sink_present");
    }

    /// CR 702.29a + CR 702.29e: plainscycling finds a Plains, no spell to
    /// cast, so beside Sign in Blood in the library its `{2}` on two Swamps
    /// is paid by the Swamps and Dark Ritual is rejected.
    #[test]
    fn a_land_search_has_no_spell_to_follow() {
        let verdict = engine_offered_verdict(
            &[(ManaColor::Black, 2)],
            |scenario| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, "Dawn Strider", 3, 3, "Plainscycling {2}")
                    .with_mana_cost(cost(4, vec![ManaCostShard::White]));
                add_sign_in_blood_to_library(scenario);
                scenario.add_land_to_library_top(P0, "Plains");
            },
            |_| {},
        );
        assert_rejected(verdict, "ritual_sink_unneeded");
    }

    /// CR 601.3 + CR 601.2a: a `{B}` tutor putting the card it finds on top
    /// of the library is followed by a cast of it only with a permission to
    /// cast spells from there. Without one, Dark Ritual on two Swamps is
    /// rejected; with one, the tutor then Sign in Blood cost `{B}{B}{B}`,
    /// which only the ritual pays, and it is kept.
    #[test]
    fn a_card_searched_to_the_top_follows_only_with_a_permission() {
        let verdict = |permission: bool| {
            search_verdict(
                2,
                (
                    true,
                    "Search your library for a card, then shuffle and put that card on top.",
                    cost(0, vec![ManaCostShard::Black]),
                ),
                |scenario| {
                    add_sign_in_blood_to_library(scenario);
                    scenario.add_land_to_library_top(P0, "Swamp");
                    if permission {
                        scenario.add_enchantment_from_oracle(
                            P0,
                            "Open Vault",
                            "You may cast spells from the top of your library.",
                        );
                    }
                },
                |_| {},
            )
        };
        assert_rejected(verdict(false), "ritual_sink_unneeded");
        assert_neutral(verdict(true), "ritual_sink_present");
    }

    /// CR 400.7 + CR 702.34a + CR 702.84a: a `{B}` instant putting the card
    /// it finds into the graveyard is followed by its flashback or unearth
    /// from there, `{1}{B}` more, which only Dark Ritual pays on two
    /// Swamps, so it is kept. Rest in Peace exiles the card instead
    /// (CR 614.1a), and it is rejected.
    #[test]
    fn a_card_searched_into_the_graveyard_is_used_from_there() {
        let verdict = |unearth: bool, rest_in_peace: bool| {
            search_verdict(
                2,
                (
                    true,
                    "Search your library for a card, put that card into your graveyard, then shuffle.",
                    cost(0, vec![ManaCostShard::Black]),
                ),
                |scenario| {
                    if unearth {
                        scenario
                            .add_creature_to_library_top(P0, "Dusk Raider", 2, 1)
                            .from_oracle_text("Unearth {1}{B}")
                            .with_mana_cost(cost(0, vec![ManaCostShard::Black; 2]));
                    } else {
                        scenario
                            .add_spell_to_library_top(P0, "Ghastly Insight", false)
                            .from_oracle_text("Draw a card.\nFlashback {1}{B}")
                            .with_mana_cost(cost(2, vec![ManaCostShard::Black]));
                    }
                    if rest_in_peace {
                        scenario.add_enchantment_from_oracle(
                            P1,
                            "Rest in Peace",
                            REST_IN_PEACE_TEXT,
                        );
                    }
                },
                |_| {},
            )
        };
        assert_neutral(verdict(false, false), "ritual_sink_present");
        assert_neutral(verdict(true, false), "ritual_sink_present");
        assert_rejected(verdict(false, true), "ritual_sink_unneeded");
        assert_rejected(verdict(true, true), "ritual_sink_unneeded");
    }

    /// CR 107.3a: Demonic Tutor then a `{X}{B}` sorcery it finds cost
    /// `{1}{B}{B}` at X = 0, which three Swamps pay, but Dark Ritual's
    /// reach of five pays X = 2, so it is kept; a `{X}{B}{B}{B}{B}` sorcery
    /// costs six with the tutor at X = 0, out of reach, and it is rejected.
    #[test]
    fn a_found_x_spell_takes_what_the_ritual_adds_within_reach() {
        let verdict = |shards: usize| {
            demonic_tutor_verdict(3, |scenario| {
                let mut found_cost = vec![ManaCostShard::X];
                found_cost.extend(vec![ManaCostShard::Black; shards]);
                scenario
                    .add_spell_to_library_top(P0, "Draining Gloom", false)
                    .from_oracle_text("Target player loses X life.")
                    .with_mana_cost(cost(0, found_cost));
            })
        };
        assert_neutral(verdict(1), "ritual_sink_present");
        assert_rejected(verdict(4), "ritual_sink_unneeded");
    }

    /// CR 601.2f: with noncreature spells costing `{1}` more, Demonic Tutor
    /// costs `{2}{B}` and Sign in Blood it finds isn't priced as printed:
    /// together they cost six, which only Dark Ritual pays on five Swamps,
    /// so it is kept. Without the increase the Swamps pay both, and it is
    /// rejected.
    #[test]
    fn a_raised_found_spell_takes_any_amount() {
        let verdict = |raised: bool| {
            demonic_tutor_verdict(5, |scenario| {
                add_sign_in_blood_to_library(scenario);
                if raised {
                    scenario.add_enchantment_from_oracle(
                        P1,
                        "Taxing Shrine",
                        "Noncreature spells cost {1} more to cast.",
                    );
                }
            })
        };
        assert_neutral(verdict(true), "ritual_sink_present");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 701.23 + CR 609.3: under an opponent's "can't cause their
    /// controller to search their library", Demonic Tutor finds nothing,
    /// so on two Swamps it is paid alone and Dark Ritual is rejected
    /// beside Sign in Blood. CR 701.23f: under an opponent's restriction to
    /// the top four cards, which the AI can't see (CR 401.2), what it finds
    /// isn't known, and the ritual is kept with only lands there.
    #[test]
    fn a_barred_or_restricted_search_follows_with_nothing_or_anything() {
        let verdict = |static_text: &'static str, stage: fn(&mut GameScenario)| {
            demonic_tutor_verdict(2, move |scenario| {
                stage(scenario);
                scenario.add_enchantment_from_oracle(P1, "Mind Seal", static_text);
            })
        };
        assert_rejected(
            verdict(
                "Spells and abilities your opponents control can't cause their controller to search their library.",
                add_sign_in_blood_to_library,
            ),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            verdict(
                "If an opponent would search a library, that player searches the top four cards of that library instead.",
                |scenario| {
                    scenario.add_land_to_library_top(P0, "Swamp");
                },
            ),
            "ritual_sink_present",
        );
    }

    /// CR 701.23a: a tutor for up to two cards may find Sign in Blood and
    /// another spell, which aren't priced together, so on four Swamps,
    /// which pay the tutor and Sign in Blood, Dark Ritual is kept.
    #[test]
    fn a_search_for_more_than_one_card_takes_any_amount() {
        let verdict = search_verdict(
            4,
            (
                false,
                "Search your library for up to two cards, put them into your hand, then shuffle.",
                cost(1, vec![ManaCostShard::Black]),
            ),
            add_sign_in_blood_to_library,
            |_| {},
        );
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// Demonic Tutor in hand on a Swamp and two Islands, with `stage`
    /// setting out the library.
    fn blue_tutor_verdict(
        stage: impl FnOnce(&mut GameScenario),
        adjust: impl FnOnce(&mut GameState),
    ) -> PolicyVerdict {
        search_verdict_on(
            &[(ManaColor::Black, 1), (ManaColor::Blue, 2)],
            (
                false,
                DEMONIC_TUTOR_TEXT,
                cost(1, vec![ManaCostShard::Black]),
            ),
            stage,
            adjust,
        )
    }

    /// A `{4}{U}` creature in the AI's library.
    fn add_blue_creature_to_library(scenario: &mut GameScenario) -> ObjectId {
        scenario
            .add_creature_to_library_top(P0, "Deep Drifter", 2, 2)
            .with_mana_cost(cost(4, vec![ManaCostShard::Blue]))
            .id()
    }

    /// CR 702.74a + CR 118.9: on a Swamp and two Islands Dark Ritual reaches
    /// five. Demonic Tutor then a `{4}{U}` creature evoked for `{2}{U}` is
    /// five, which only the ritual pays, so it is kept. Without evoke the
    /// creature's `{4}{U}` makes seven, out of reach, and it is rejected.
    #[test]
    fn a_found_card_s_alternative_cost_is_a_follow_up() {
        let evoked = blue_tutor_verdict(
            |scenario| {
                add_blue_creature_to_library(scenario);
                scenario
                    .add_creature_to_library_top(P0, "Evoked Drifter", 2, 2)
                    .with_mana_cost(cost(4, vec![ManaCostShard::Blue]))
                    .with_keyword(Keyword::Evoke(EvokeCost::Mana(cost(
                        2,
                        vec![ManaCostShard::Blue],
                    ))));
            },
            |_| {},
        );
        assert_neutral(evoked, "ritual_sink_present");
        let plain = blue_tutor_verdict(
            |scenario| {
                add_blue_creature_to_library(scenario);
            },
            |_| {},
        );
        assert_rejected(plain, "ritual_sink_unneeded");
    }

    /// CR 715.3 + CR 601.2h: the same `{4}{U}` creature with a `{2}{U}`
    /// Adventure is five with Demonic Tutor, which only Dark Ritual pays, so
    /// it is kept.
    #[test]
    fn a_found_card_s_other_face_is_a_follow_up() {
        let creature = Cell::new(None);
        let verdict = blue_tutor_verdict(
            |scenario| creature.set(Some(add_blue_creature_to_library(scenario))),
            |state| {
                give_adventure(
                    state,
                    creature.get().unwrap(),
                    cost(2, vec![ManaCostShard::Blue]),
                    CoreType::Sorcery,
                );
            },
        );
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// CR 702.29a + CR 113.6b: a `{5}{B}` creature with cycling `{2}` found
    /// by Demonic Tutor on two Swamps: the tutor and the cycling are four,
    /// which only Dark Ritual pays, so it is kept. Without cycling the
    /// creature is out of reach, and it is rejected.
    #[test]
    fn a_found_card_s_ability_in_hand_is_a_follow_up() {
        let verdict = |cycling: bool| {
            demonic_tutor_verdict(2, |scenario| {
                let mut card = scenario.add_creature_to_library_top(P0, "Heavy Cycler", 6, 6);
                card.with_mana_cost(cost(5, vec![ManaCostShard::Black]));
                if cycling {
                    card.from_oracle_text("Cycling {2}");
                }
            })
        };
        assert_neutral(verdict(true), "ritual_sink_present");
        assert_rejected(verdict(false), "ritual_sink_unneeded");
    }

    /// CR 702.143a: foretelling a found `{5}{B}` creature with foretell is
    /// `{2}` in the AI's turn, four with Demonic Tutor on two Swamps, which
    /// only Dark Ritual pays: it is kept.
    #[test]
    fn foretelling_a_found_card_is_a_follow_up() {
        let verdict = demonic_tutor_verdict(2, |scenario| {
            scenario
                .add_creature_to_library_top(P0, "Heavy Seer", 6, 6)
                .with_mana_cost(cost(5, vec![ManaCostShard::Black]))
                .with_keyword(Keyword::Foretell(cost(3, vec![ManaCostShard::Black])));
        });
        assert_neutral(verdict, "ritual_sink_present");
    }

    /// Sign in Blood in hand beside Dark Ritual on `lands`, with `stage`
    /// setting out the library, and the opponent at 2 life.
    fn sign_in_blood_verdict(
        lands: &[(ManaColor, usize)],
        stage: impl FnOnce(&mut GameScenario),
    ) -> PolicyVerdict {
        search_verdict_on(
            lands,
            (
                false,
                SIGN_IN_BLOOD_TEXT,
                cost(0, vec![ManaCostShard::Black; 2]),
            ),
            stage,
            |_| {},
        )
    }

    /// Sign in Blood and a Swamp in the AI's library.
    fn add_sign_in_blood_and_swamp_to_library(scenario: &mut GameScenario) {
        add_sign_in_blood_to_library(scenario);
        scenario.add_land_to_library_top(P0, "Swamp");
    }

    /// CR 121.1 + CR 601.2h: Sign in Blood on two Swamps can't be cast
    /// beside Dark Ritual's `{B}`, so casting it first leaves the ritual
    /// uncast. Either card it draws may be the second Sign in Blood, which
    /// with the first is four, within the ritual's reach: it is kept. So it
    /// is on two Swamps and an Island. On three Swamps the Swamps pay both
    /// Sign in Blood and the ritual, which may wait for what it draws, and
    /// it is rejected; so it is with only Swamps, or only a `{4}{B}`
    /// sorcery out of reach, to draw.
    #[test]
    fn a_draw_the_ritual_must_wait_behind_is_paid_for_with_what_it_draws() {
        let swamps = |count| [(ManaColor::Black, count)];
        assert_neutral(
            sign_in_blood_verdict(&swamps(2), add_sign_in_blood_and_swamp_to_library),
            "ritual_sink_draw_follow_up",
        );
        assert_neutral(
            sign_in_blood_verdict(
                &[(ManaColor::Black, 2), (ManaColor::Blue, 1)],
                add_sign_in_blood_and_swamp_to_library,
            ),
            "ritual_sink_draw_follow_up",
        );
        assert_rejected(
            sign_in_blood_verdict(&swamps(3), add_sign_in_blood_and_swamp_to_library),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            sign_in_blood_verdict(&swamps(2), |scenario| {
                scenario.add_land_to_library_top(P0, "Swamp");
                scenario.add_land_to_library_top(P0, "Swamp");
            }),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            sign_in_blood_verdict(&swamps(2), |scenario| {
                scenario
                    .add_spell_to_library_top(P0, "Heavy Verdict", false)
                    .from_oracle_text("Destroy target creature.")
                    .with_mana_cost(cost(4, vec![ManaCostShard::Black]));
            }),
            "ritual_sink_unneeded",
        );
    }

    /// CR 121.4: with an empty library Sign in Blood draws nothing to cast,
    /// and Dark Ritual on two Swamps is rejected. CR 101.2: so it is when an
    /// opponent's static says the AI can't draw cards.
    #[test]
    fn a_draw_that_delivers_no_card_has_no_follow_up() {
        assert_rejected(
            sign_in_blood_verdict(&[(ManaColor::Black, 2)], |_| {}),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            sign_in_blood_verdict(&[(ManaColor::Black, 2)], |scenario| {
                add_sign_in_blood_and_swamp_to_library(scenario);
                scenario
                    .add_creature(P1, "Quiet Warden", 2, 2)
                    .with_static(StaticMode::CantDraw {
                        who: engine::types::statics::ProhibitionScope::Opponents,
                    });
            }),
            "ritual_sink_unneeded",
        );
    }

    /// CR 701.9a + CR 121.1: a `{2}{U}` spell that has each player discard
    /// their hand and draw seven takes Dark Ritual with the hand, so the
    /// ritual must be cast first. On a Swamp and three Islands, which pay
    /// the spell and the ritual, a `{B}{B}` card it may draw is in reach of
    /// the ritual's mana, and it is kept. Without the discard the ritual
    /// may wait, and it is rejected.
    #[test]
    fn a_draw_that_takes_the_hand_needs_the_ritual_first() {
        let verdict = |text: &str| {
            search_verdict_on(
                &[(ManaColor::Black, 1), (ManaColor::Blue, 3)],
                (false, text, cost(2, vec![ManaCostShard::Blue])),
                add_sign_in_blood_to_library,
                |_| {},
            )
        };
        assert_neutral(
            verdict("Each player discards their hand, then draws seven cards."),
            "ritual_sink_draw_follow_up",
        );
        assert_rejected(
            verdict("Each player draws seven cards."),
            "ritual_sink_unneeded",
        );
    }

    /// CR 121.1 + CR 401.2: a `{1}{B}` look at the top four cards that keeps
    /// one, and a `{1}{B}` exile of the top two the AI may play, can't be
    /// cast beside Dark Ritual on two Swamps. Sign in Blood is among the
    /// cards either may deliver, and with it each is four, which only the
    /// ritual pays: it is kept.
    #[test]
    fn a_look_or_an_exile_from_the_top_is_paid_for_with_what_it_delivers() {
        for text in [
            "Look at the top four cards of your library. Put one of them into your hand and the rest on the bottom of your library in any order.",
            "Exile the top two cards of your library. Until the end of your next turn, you may play those cards.",
        ] {
            let verdict = search_verdict(
                2,
                (false, text, cost(1, vec![ManaCostShard::Black])),
                add_sign_in_blood_and_swamp_to_library,
                |_| {},
            );
            assert_neutral(verdict, "ritual_sink_draw_follow_up");
        }
    }

    /// CR 602.2 + CR 121.1: a `{2}, {T}: Draw a card.` artifact on two
    /// Swamps can't be activated beside Dark Ritual's `{B}`, and Sign in
    /// Blood after the draw is four with it, which only the ritual pays: it
    /// is kept. On three Swamps the Swamps pay the activation and the
    /// ritual, which may wait for the card, and it is rejected.
    #[test]
    fn an_activated_draw_the_ritual_must_wait_behind_is_paid_for_with_what_it_draws() {
        let verdict = |swamps: usize| {
            engine_offered_verdict(
                &[(ManaColor::Black, swamps)],
                |scenario| {
                    scenario.add_artifact_from_oracle(P0, "Study Lens", "{2}, {T}: Draw a card.");
                    add_sign_in_blood_and_swamp_to_library(scenario);
                },
                |_| {},
            )
        };
        assert_neutral(verdict(2), "ritual_sink_draw_follow_up");
        assert_rejected(verdict(3), "ritual_sink_unneeded");
    }

    const OPPOSITION_AGENT_TEXT: &str = "Flash\nYou control your opponents while they're searching their libraries.\nWhile an opponent is searching their library, they exile each card they find. You may play those cards for as long as they remain exiled, and you may spend mana as though it were mana of any color to cast them.";

    /// CR 723.5 + CR 614.1a: an opponent's Opposition Agent makes the AI's
    /// choices while it searches and takes what it finds, so Demonic Tutor
    /// finds nothing for Dark Ritual on two Swamps to pay for, and it is
    /// rejected. Sign in Blood's draws are no search, and it is kept.
    #[test]
    fn an_opponent_controlling_the_search_bars_its_follow_up_but_not_a_draw() {
        let add_agent = |scenario: &mut GameScenario| {
            scenario.add_creature_from_oracle(P1, "Opposition Agent", 3, 2, OPPOSITION_AGENT_TEXT);
        };
        assert_rejected(
            demonic_tutor_verdict(2, |scenario| {
                add_sign_in_blood_to_library(scenario);
                add_agent(scenario);
            }),
            "ritual_sink_unneeded",
        );
        assert_neutral(
            sign_in_blood_verdict(&[(ManaColor::Black, 2)], |scenario| {
                add_sign_in_blood_and_swamp_to_library(scenario);
                add_agent(scenario);
            }),
            "ritual_sink_draw_follow_up",
        );
    }

    /// CR 723.5: the static alone, an opponent's control of the AI while it
    /// searches, bars Demonic Tutor's follow-up, and so does a replacement
    /// alone of what the AI finds (CR 614.1a).
    #[test]
    fn either_library_control_bars_a_search_follow_up() {
        assert_rejected(
            demonic_tutor_verdict(2, |scenario| {
                add_sign_in_blood_to_library(scenario);
                scenario
                    .add_creature(P1, "Searcher's Warden", 2, 2)
                    .with_static(StaticMode::ControlPlayersDuringOwnLibrarySearch {
                        who: engine::types::statics::ProhibitionScope::Opponents,
                    });
            }),
            "ritual_sink_unneeded",
        );
        assert_rejected(
            demonic_tutor_verdict(2, |scenario| {
                add_sign_in_blood_to_library(scenario);
                let mut takes_what_is_found = engine::types::ability::ReplacementDefinition::new(
                    ReplacementEvent::SearchFound,
                );
                takes_what_is_found.valid_player = Some(ReplacementPlayerScope::Opponent);
                scenario
                    .add_creature(P1, "Finder's Warden", 2, 2)
                    .with_replacement_definition(takes_what_is_found);
            }),
            "ritual_sink_unneeded",
        );
    }
}
