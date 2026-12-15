//! Echo rendering: a [`RawPlan`] back to the keyword `plan add` DSL (so
//! an announced plan and `plan add <dsl>` provably converge - the rendering
//! re-parses to the same IR), plus a short human sentence for the announcement.

use crate::nl::NlSource;
use crate::plan::{
    Action, ClearScope, DaySet, FadeIntentIr, MoveDest, PosBase, QueueSelector, CurateFilter, RawPlan, RawTrigger,
    Selector, TrackSel,
};

/// Format an f64 seconds value without a trailing `.0` (so `parse_secs` re-reads
/// it): `30.0 -> "30"`, `1200.0 -> "1200"`, `30.5 -> "30.5"`.
fn secs(s: f64) -> String {
    if s.fract() == 0.0 {
        format!("{}", s as i64)
    } else {
        format!("{s}")
    }
}

/// Quote + escape a DSL value so a multi-word value survives the `plan add`
/// tokenizer as ONE token, refusing (`None`) anything carrying a control char.
///
/// RE-EXPORTED, not implemented here: the rule lives in [`hypodj_dsl`] so the
/// daemon's echo and an out-of-process producer of a `plan add` line (which
/// cannot link `libmpv`, so cannot depend on this crate) share one implementation
/// and cannot drift. See that crate for the full why.
pub use hypodj_dsl::dsl_value;

/// Render the trigger portion of the `plan add` DSL.
fn trigger_dsl(t: &RawTrigger) -> Option<String> {
    Some(match t {
        RawTrigger::Immediate => "trigger immediate".into(),
        RawTrigger::QueuePosition { n, base } => {
            let b = match base {
                PosBase::CurrentIsOne => "current",
                PosBase::Absolute => "absolute",
            };
            format!("trigger track {n} base {b}")
        }
        RawTrigger::TrackAfterCurrent => "trigger after".into(),
        RawTrigger::AlbumBoundary { track } => match track {
            TrackSel::Current => "trigger album".into(),
            _ => return None,
        },
        RawTrigger::SpanElapsed { secs: s } => format!("trigger in {}", secs(*s)),
        RawTrigger::WallClock { at } => format!("trigger at {}", at.to_rfc3339()),
        RawTrigger::Daily { hour, minute, days } => {
            if *days == DaySet::EVERY {
                format!("trigger daily {hour:02}:{minute:02}")
            } else {
                format!("trigger daily {hour:02}:{minute:02} on {}", days.word())
            }
        }
        // TimeRemaining is not emitted by the rules grammar; not round-tripped.
        RawTrigger::TimeRemaining { .. } => return None,
    })
}

/// Render the action portion of the `plan add` DSL.
fn action_dsl(a: &Action) -> Option<String> {
    Some(match a {
        Action::Fade(FadeIntentIr::Out { secs: s }) => format!("action fade out {}", secs(*s)),
        Action::Fade(FadeIntentIr::In { secs: s }) => format!("action fade in {}", secs(*s)),
        Action::Fade(FadeIntentIr::To { vol, secs: s }) => {
            format!("action fade to {} {}", vol, secs(*s))
        }
        Action::Stop => "action stop".into(),
        Action::Pause => "action pause".into(),
        Action::SetVolume(v) => format!("action setvol {v}"),
        Action::Enqueue { selector, count } => match selector {
            Selector::Radio => format!("action enqueue radio {count}"),
            Selector::Query(q) => format!("action enqueue query {} {count}", dsl_value(q)?),
            Selector::Genre(g) => format!("action enqueue genre {} {count}", dsl_value(g)?),
            Selector::SimilarToCurrent => format!("action enqueue similar_current {count}"),
            Selector::Starred => format!("action enqueue starred {count}"),
            Selector::Instrumental => format!("action enqueue instrumental {count}"),
            Selector::Taste => format!("action enqueue taste {count}"),
            Selector::Mood(m) => format!("action enqueue mood {} {count}", m.name()),
            Selector::MoodInstrumental(m) => format!("action enqueue mood_instrumental {} {count}", m.name()),
            // Exact/Similar/Calmer are not expressible in the keyword DSL.
            _ => return None,
        },
        Action::Remove { sel } => format!("action remove {}", qselector_dsl(sel)?),
        Action::Play { sel } => format!("action play {}", qselector_dsl(sel)?),
        Action::PlayNow { selector, count } => match selector {
            Selector::Radio => format!("action playnow radio {count}"),
            Selector::Query(q) => format!("action playnow query {} {count}", dsl_value(q)?),
            Selector::Genre(g) => format!("action playnow genre {} {count}", dsl_value(g)?),
            Selector::SimilarToCurrent => format!("action playnow similar_current {count}"),
            Selector::Starred => format!("action playnow starred {count}"),
            Selector::Instrumental => format!("action playnow instrumental {count}"),
            Selector::Taste => format!("action playnow taste {count}"),
            Selector::Mood(m) => format!("action playnow mood {} {count}", m.name()),
            Selector::MoodInstrumental(m) => format!("action playnow mood_instrumental {} {count}", m.name()),
            Selector::Arc(n) => format!("action playnow arc {} {count}", dsl_value(n)?),
            Selector::Station(None) => format!("action playnow station current {count}"),
            Selector::Station(Some(l)) => format!("action playnow station {} {count}", dsl_value(l)?),
            // Exact/Similar/Calmer are not expressible in the keyword DSL.
            _ => return None,
        },
        Action::Noop => "action noop".into(),
        Action::Allow { filter: None } => "action allow all".into(),
        Action::Allow { filter: Some(f) } => {
            let q = qselector_dsl(&QueueSelector::Upcoming(f.clone()))?;
            format!("action allow {}", q.strip_prefix("upcoming ")?)
        }
        Action::SetMode { mode, on } => {
            format!("action mode {} {}", mode.word(), if *on { "on" } else { "off" })
        }
        Action::Clear { scope } => match scope {
            ClearScope::All => "action clear all".into(),
            ClearScope::AfterCurrent => "action clear after".into(),
            ClearScope::Range { start, end } => format!("action clear range {start} {end}"),
        },
        Action::Move { sel, dest } => {
            let d = match dest {
                MoveDest::Position(p) => format!("pos {p}"),
                MoveDest::Relative(r) => format!("rel {r}"),
            };
            format!("action move {} to {}", qselector_dsl(sel)?, d)
        }
        // ToFloor/Wake are built only by the convenience winddown/wake commands,
        // not the keyword `plan add` DSL - so they are not round-tripped.
        Action::Fade(FadeIntentIr::ToFloor { .. }) | Action::Wake { .. } => return None,
    })
}

/// Render a [`QueueSelector`] to its `plan add` DSL fragment. `None` when a query
/// value carries a control char (see [`dsl_value`]) - the caller then arms directly.
fn qselector_dsl(sel: &QueueSelector) -> Option<String> {
    Some(match sel {
        QueueSelector::Current => "current".into(),
        QueueSelector::Position(p) => format!("pos {p}"),
        QueueSelector::Last(n) => format!("last {n}"),
        QueueSelector::Range { start, end } => format!("range {start} {end}"),
        QueueSelector::QueryMatch(q) => format!("match {}", dsl_value(q)?),
        QueueSelector::Qid(id) => format!("id {id}"),
        // Internal pinned rows have no DSL form.
        QueueSelector::Qids(_) => return None,
        QueueSelector::Duplicates => "duplicates".into(),
        QueueSelector::Upcoming(f) => match f {
            CurateFilter::Remixes => "upcoming remixes".into(),
            CurateFilter::Live => "upcoming live".into(),
            CurateFilter::RestOfAlbum => "upcoming album".into(),
            CurateFilter::Artist(a) => format!("upcoming artist {}", dsl_value(a)?),
            CurateFilter::LeadArtist(a) => format!("upcoming lead {}", dsl_value(a)?),
        },
    })
}

/// Render `<trigger> ... action ... [once]` for a `plan add`. `None` when a
/// variant is not keyword-DSL-expressible (Calmer/Similar/TimeRemaining), in which
/// case the announcement desk still acts on it directly - only the DSL round-trip
/// is skipped.
pub fn render_dsl(raw: &RawPlan) -> Option<String> {
    let t = trigger_dsl(&raw.trigger)?;
    let a = action_dsl(&raw.action)?;
    let mut s = format!("{t} {a}");
    if raw.once {
        s.push_str(" once");
    }
    Some(s)
}

/// "every day at 07:00 local time" / "on weekdays at ..." / "on mon,wed at ...".
pub fn describe_recurrence(hour: u8, minute: u8, days: DaySet) -> String {
    let on = match days {
        DaySet::EVERY => "every day".to_string(),
        DaySet::WEEKDAYS => "every weekday".to_string(),
        DaySet::WEEKENDS => "every weekend day".to_string(),
        d => format!("every {}", d.word()),
    };
    format!("{on} at {hour:02}:{minute:02} local time (recurring)")
}

fn source_label(src: NlSource) -> &'static str {
    match src {
        NlSource::Rules => "via rules",
        NlSource::Llm => "via local model",
    }
}

/// A short, honest human clause for one plan (the confirmation surface). Spells
/// out a guessed fade direction, flags the append-only + not-yet-at-execute holes.
pub fn describe_plan(raw: &RawPlan) -> String {
    let when = describe_when(&raw.trigger);
    let what = describe_action(raw);
    format!("{what} {when}")
}

/// The human WHEN clause of a trigger ("in 20m", "every weekday at 07:00 ...").
pub fn describe_when(trigger: &RawTrigger) -> String {
    match trigger {
        RawTrigger::Immediate => "now".to_string(),
        RawTrigger::QueuePosition { n, base } => match base {
            PosBase::CurrentIsOne => format!("when the {} track (counting current as #1) starts", ordinal(*n)),
            PosBase::Absolute => format!("when the {} track in the queue starts", ordinal(*n)),
        },
        RawTrigger::TrackAfterCurrent => "after the current track".to_string(),
        RawTrigger::AlbumBoundary { .. } => "after the current album ends".to_string(),
        RawTrigger::SpanElapsed { secs: s } => format!("in {}", human_dur(*s)),
        RawTrigger::WallClock { at } => format!("at {} UTC", at.format("%Y-%m-%d %H:%M")),
        RawTrigger::Daily { hour, minute, days } => describe_recurrence(*hour, *minute, *days),
        RawTrigger::TimeRemaining { secs: s, .. } => format!("with {} left on the track", human_dur(*s)),
    }
}

/// The human WHAT clause of a plan ("stop playback", "fade OUT over 30s").
pub fn describe_action(raw: &RawPlan) -> String {
    match &raw.action {
        Action::Fade(FadeIntentIr::Out { secs: s }) => format!("fade OUT over {}", human_dur(*s)),
        Action::Fade(FadeIntentIr::In { secs: s }) => format!("fade IN over {}", human_dur(*s)),
        Action::Fade(FadeIntentIr::To { vol, secs: s }) => {
            format!("fade to {} over {}", level_phrase(*vol), human_dur(*s))
        }
        Action::Stop => "stop playback".to_string(),
        Action::Pause => "pause playback".to_string(),
        Action::SetVolume(v) => format!("set volume to {v}"),
        Action::Enqueue { selector, count } => {
            let sel = match selector {
                Selector::Genre(g) => format!("{g} tracks"),
                Selector::Query(q) => format!("tracks matching \"{q}\""),
                Selector::Radio => "random tracks".to_string(),
                Selector::Similar(_) => "similar tracks".to_string(),
                Selector::SimilarToCurrent => "tracks like the current one".to_string(),
                Selector::Calmer(_) => "calmer tracks".to_string(),
                Selector::Exact(_) => "tracks".to_string(),
                Selector::Starred => "favorite (starred) tracks".to_string(),
                Selector::Instrumental => "measured-instrumental tracks".to_string(),
                Selector::Taste => "tracks from your usual lanes".to_string(),
                Selector::Arc(n) => format!("the saved arc {}", hypodj_dsl::quote_display(n)),
                Selector::Mood(m) => format!("{} tracks", m.label()),
                Selector::MoodInstrumental(m) => format!("measured-instrumental {} tracks", m.label()),
                Selector::Station(_) => "stations".to_string(),
            };
            format!("add {count} {sel} to the END of the queue (append-only)")
        }
        Action::Fade(FadeIntentIr::ToFloor { secs: s }) => {
            format!("wind DOWN to the quiet floor over {}", human_dur(*s))
        }
        Action::Wake { selector, count } => match selector {
            Some(sel) => {
                let what = match sel {
                    Selector::Genre(g) => format!("{g} tracks"),
                    Selector::Query(q) => format!("tracks matching \"{q}\""),
                    Selector::Radio => "random tracks".to_string(),
                    Selector::Starred => "favorite (starred) tracks".to_string(),
                    _ => "tracks".to_string(),
                };
                format!("wake: enqueue {count} {what}, then ramp up from silence")
            }
            None => "wake: ramp up from silence to the saved comfort level".to_string(),
        },
        Action::Remove { sel } => format!("REMOVE {} from the queue", describe_qselector(sel)),
        Action::Play { sel } => format!("jump playback to {}", describe_qselector(sel)),
        Action::PlayNow { selector, count } => {
            let sel = match selector {
                Selector::Genre(g) => format!("{g} tracks"),
                Selector::Query(q) => format!("tracks matching \"{q}\""),
                Selector::Radio => "random tracks".to_string(),
                Selector::Similar(_) => "similar tracks".to_string(),
                Selector::SimilarToCurrent => "tracks like the current one".to_string(),
                Selector::Calmer(_) => "calmer tracks".to_string(),
                Selector::Exact(_) => "tracks".to_string(),
                Selector::Starred => "favorite (starred) tracks".to_string(),
                Selector::Instrumental => "measured-instrumental tracks".to_string(),
                Selector::Taste => "tracks from your usual lanes".to_string(),
                Selector::Arc(n) => format!("the saved arc {}", hypodj_dsl::quote_display(n)),
                Selector::Mood(m) => format!("{} tracks", m.label()),
                Selector::MoodInstrumental(m) => format!("measured-instrumental {} tracks", m.label()),
                Selector::Station(lane) => {
                    return format!(
                        "tune in NOW to a station you have not saved, for {} (probed first; nothing is saved)",
                        lane.as_deref().map(|l| format!("the {l} lane")).unwrap_or_else(|| "the lane you are in".to_string())
                    );
                }
            };
            format!("play {count} {sel} NOW (enqueue + start playback)")
        }
        Action::Move { sel, dest } => {
            let d = match dest {
                MoveDest::Position(p) => format!("position {p}"),
                MoveDest::Relative(r) => format!("{r} relative to the current track"),
            };
            format!("MOVE {} to {}", describe_qselector(sel), d)
        }
        Action::Clear { scope } => match scope {
            ClearScope::All => "CLEAR the whole queue".to_string(),
            ClearScope::AfterCurrent => "CLEAR everything after the current track".to_string(),
            ClearScope::Range { start, end } => {
                format!("CLEAR queue positions {start} through {end}")
            }
        },
        Action::Noop => "do nothing (no valid action for this request)".to_string(),
        Action::Allow { filter: None } => {
            "LIFT every held curation filter (autofill and radio may pick anything again)".to_string()
        }
        Action::Allow { filter: Some(f) } => {
            format!("LIFT the held \"{}\" filter (autofill and radio may pick it again)", f.label())
        }
        Action::SetMode { mode, on } => {
            format!("turn {} mode {}", mode.word(), if *on { "ON" } else { "OFF" })
        }
    }
}

/// The full echo body for a translated batch: the source trust signal, each
/// plan's clause, and the honest wake caveat when it is an Enqueue-only "wake".
pub fn describe_batch(plans: &[RawPlan], src: NlSource) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(source_label(src).to_string());
    for (i, p) in plans.iter().enumerate() {
        lines.push(format!("[{}] {}", i + 1, describe_plan(p)));
    }
    // A wake built only from Enqueue (append-only) + Fade cannot itself START
    // playback; flag that honestly so the user does not confirm a silent no-op.
    let is_wake = plans.len() > 1
        && plans.iter().all(|p| matches!(p.trigger, RawTrigger::WallClock { .. }))
        && plans.iter().any(|p| matches!(p.action, Action::Enqueue { .. }));
    if is_wake {
        lines.push(
            "NOTE: this appends tracks and fades in; a TRUE wake also needs a play/skip action (Enqueue is append-only)".into(),
        );
    }
    // Single line: an MPD pair value must not embed a newline (the wire frames
    // pairs as `key: value\n`). Join the clauses with a visible separator.
    lines.join(" | ")
}

/// A short human phrase for a queue selector (the confirmation surface).
fn describe_qselector(sel: &QueueSelector) -> String {
    match sel {
        QueueSelector::Current => "the current track".to_string(),
        QueueSelector::Position(p) => format!("the {} track", ordinal(*p)),
        QueueSelector::Last(n) => {
            if *n == 1 {
                "the last track".to_string()
            } else {
                format!("the last {n} tracks")
            }
        }
        QueueSelector::Range { start, end } => format!("tracks {start} through {end}"),
        QueueSelector::QueryMatch(q) => format!("tracks matching \"{q}\""),
        QueueSelector::Qid(id) => format!("the track with id {id}"),
        QueueSelector::Qids(ids) if ids.len() == 1 => "the track it named when it was announced".to_string(),
        QueueSelector::Qids(ids) => format!("the {} tracks it named when it was announced", ids.len()),
        QueueSelector::Duplicates => "the repeated tracks (the first copy stays)".to_string(),
        QueueSelector::Upcoming(f) => {
            let what = match f {
                CurateFilter::Remixes => "remixes".to_string(),
                CurateFilter::Live => "live versions".to_string(),
                CurateFilter::RestOfAlbum => "the rest of this album".to_string(),
                CurateFilter::Artist(a) => format!("anything credited to \"{a}\""),
                CurateFilter::LeadArtist(a) => format!("tracks led by \"{a}\" (features stay)"),
            };
            format!("{what} from the UPCOMING tracks (never the one playing)")
        }
    }
}

/// The human phrase for a fade's target level. Volume 0 IS the cubic-softvol
/// floor (true silence), and "fade to volume 0" does not read as "this goes
/// quiet" - name it, so an owner can tell a cue apart from a fade-out.
fn level_phrase(vol: u8) -> String {
    if vol == 0 {
        "SILENCE (volume 0)".to_string()
    } else {
        format!("volume {vol}")
    }
}

fn ordinal(n: usize) -> String {
    let suf = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suf}")
}

fn human_dur(s: f64) -> String {
    if s >= 60.0 && s % 60.0 == 0.0 {
        let m = (s / 60.0) as i64;
        format!("{m} min")
    } else {
        format!("{}s", secs(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mpd::{parse, MpdCommand, PlanCmd};

    /// A rendered DSL must re-parse through the `plan add` parser to the SAME plan
    /// IR (modulo `origin`, which the parser defaults). Proves the echoed plan can
    /// be re-armed exactly as described.
    fn assert_round_trip(raw: &RawPlan) {
        let dsl = render_dsl(raw).expect("this plan is keyword-DSL-expressible");
        let parsed = match parse(&format!("plan add {dsl}")) {
            MpdCommand::Plan(PlanCmd::Add(r)) => r,
            other => panic!("re-parse of `{dsl}` failed: {other:?}"),
        };
        // render_dsl captures trigger + action + once (never origin) and is
        // deterministic, so an identical re-render proves the IR round-tripped.
        assert_eq!(
            render_dsl(&parsed).as_deref(),
            Some(dsl.as_str()),
            "round-trip mismatch for `{dsl}`",
        );
    }

    #[test]
    fn render_dsl_round_trips_multiword_selectors() {
        // A multi-word Query value: unquoted spaces would break the plan-add
        // tokenizer; the emitted DSL must quote it so it survives.
        assert_round_trip(&RawPlan {
            version: 1,
            trigger: RawTrigger::TrackAfterCurrent,
            action: Action::Enqueue {
                selector: Selector::Query("good vibes only".into()),
                count: 5,
            },
            once: true,
            origin: String::new(),
        });
        // A multi-word Genre (the closed lexicon includes "drum and bass").
        assert_round_trip(&RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action: Action::Enqueue {
                selector: Selector::Genre("drum and bass".into()),
                count: 3,
            },
            once: false,
            origin: String::new(),
        });
        // A value carrying a quote + backslash must escape and round-trip.
        assert_round_trip(&RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action: Action::Enqueue {
                selector: Selector::Query("a \"b\" \\c".into()),
                count: 1,
            },
            once: false,
            origin: String::new(),
        });
        // A single bare word still round-trips (no quoting needed).
        assert_round_trip(&RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action: Action::Enqueue { selector: Selector::Genre("jazz".into()), count: 2 },
            once: true,
            origin: String::new(),
        });
    }

    // The Qid selector renders as `id <n>` in the DSL and names the id in the
    // human sentence - the agent-facing target the human reads back.
    #[test]
    fn qid_selector_renders_dsl_and_human_text() {
        use crate::plan::QueueSelector;
        assert_eq!(qselector_dsl(&QueueSelector::Qid(88)).as_deref(), Some("id 88"));
        assert_eq!(describe_qselector(&QueueSelector::Qid(88)), "the track with id 88");
        let raw = RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action: Action::Remove { sel: QueueSelector::Qid(88) },
            once: false,
            origin: String::new(),
        };
        assert_eq!(
            render_dsl(&raw).as_deref(),
            Some("trigger immediate action remove id 88")
        );
        assert!(describe_plan(&raw).contains("the track with id 88"), "{}", describe_plan(&raw));
    }

    // The recurring trigger round-trips through the DSL for every day-set shape,
    // and its human clause says it repeats (the confirm prompt must not read as a
    // one-shot).
    #[test]
    fn render_dsl_round_trips_daily_trigger() {
        use crate::plan::DaySet;
        for days in [DaySet::EVERY, DaySet::WEEKDAYS, DaySet::WEEKENDS, DaySet(0b0010101)] {
            let raw = RawPlan {
                version: 1,
                trigger: RawTrigger::Daily { hour: 7, minute: 5, days },
                action: Action::Fade(FadeIntentIr::Out { secs: 600.0 }),
                once: false,
                origin: String::new(),
            };
            assert_round_trip(&raw);
        }
        let raw = RawPlan {
            version: 1,
            trigger: RawTrigger::Daily { hour: 23, minute: 0, days: DaySet::WEEKDAYS },
            action: Action::Stop,
            once: false,
            origin: String::new(),
        };
        assert_eq!(render_dsl(&raw).as_deref(), Some("trigger daily 23:00 on weekdays action stop"));
        assert!(describe_plan(&raw).contains("every weekday at 23:00"), "{}", describe_plan(&raw));
    }

    #[test]
    fn render_dsl_round_trips_queue_edit_actions() {
        use crate::plan::{ClearScope, MoveDest, QueueSelector};
        let imm = |action| RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action,
            once: false,
            origin: String::new(),
        };
        // Every selector variant through Remove.
        for sel in [
            QueueSelector::Current,
            QueueSelector::Position(3),
            QueueSelector::Last(2),
            QueueSelector::Range { start: 2, end: 5 },
            QueueSelector::QueryMatch("blue in green".into()),
            QueueSelector::Qid(88),
            QueueSelector::Upcoming(CurateFilter::Remixes),
            QueueSelector::Upcoming(CurateFilter::Live),
            QueueSelector::Upcoming(CurateFilter::RestOfAlbum),
            QueueSelector::Upcoming(CurateFilter::Artist("Daft Punk".into())),
            QueueSelector::Upcoming(CurateFilter::LeadArtist("Pharrell".into())),
        ] {
            assert_round_trip(&imm(Action::Remove { sel }));
        }
        // Play + clear scopes.
        assert_round_trip(&imm(Action::Play { sel: QueueSelector::Position(6) }));
        assert_round_trip(&imm(Action::Play { sel: QueueSelector::QueryMatch("so what".into()) }));
        assert_round_trip(&imm(Action::Clear { scope: ClearScope::All }));
        assert_round_trip(&imm(Action::Clear { scope: ClearScope::AfterCurrent }));
        assert_round_trip(&imm(Action::Clear { scope: ClearScope::Range { start: 3, end: 7 } }));
        // Move with both destination kinds.
        assert_round_trip(&imm(Action::Move {
            sel: QueueSelector::Last(1),
            dest: MoveDest::Position(1),
        }));
        assert_round_trip(&imm(Action::Move {
            sel: QueueSelector::Position(4),
            dest: MoveDest::Relative(-2),
        }));
        // Noop round-trips too.
        assert_round_trip(&imm(Action::Noop));
        // Playback modes round-trip in both directions.
        for mode in [
            crate::plan::PlayMode::Random,
            crate::plan::PlayMode::Repeat,
            crate::plan::PlayMode::Single,
            crate::plan::PlayMode::Consume,
        ] {
            assert_round_trip(&imm(Action::SetMode { mode, on: true }));
            assert_round_trip(&imm(Action::SetMode { mode, on: false }));
        }
        // A voiceless need and the dedupe selector round-trip.
        for m in crate::intelligence::Mood::ALL {
            assert_round_trip(&imm(Action::Enqueue { selector: Selector::MoodInstrumental(m), count: 5 }));
            assert_round_trip(&imm(Action::PlayNow { selector: Selector::MoodInstrumental(m), count: 5 }));
        }
        assert_round_trip(&imm(Action::Remove { sel: QueueSelector::Duplicates }));
        // The starred (favorites) selector round-trips for enqueue and playnow.
        assert_round_trip(&imm(Action::Enqueue { selector: Selector::Starred, count: 20 }));
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Starred, count: 20 }));
        assert_round_trip(&imm(Action::Enqueue { selector: Selector::Instrumental, count: 5 }));
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Instrumental, count: 5 }));
        assert_round_trip(&imm(Action::Enqueue { selector: Selector::Taste, count: 5 }));
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Taste, count: 5 }));
        // A saved arc replays by its name, quoted when it has a space.
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Arc("Warm Room".into()), count: 100 }));
        // A suggested station tunes in by lane, or by the lane he is in.
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Station(None), count: 1 }));
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Station(Some("ambient".into())), count: 1 }));
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Station(Some("deep house".into())), count: 1 }));
        // PlayNow (library enqueue-then-start) round-trips its query/genre/radio DSL.
        assert_round_trip(&imm(Action::PlayNow {
            selector: Selector::Query("at the door".into()),
            count: 1,
        }));
        assert_round_trip(&imm(Action::PlayNow {
            selector: Selector::Genre("jazz".into()),
            count: 3,
        }));
        assert_round_trip(&imm(Action::PlayNow { selector: Selector::Radio, count: 5 }));
        // similar_to_current ("more like what is playing") is keyword-DSL-expressible
        // (no id in the DSL - the daemon fills the seed) and round-trips for both
        // enqueue and play_now.
        assert_round_trip(&imm(Action::Enqueue {
            selector: Selector::SimilarToCurrent,
            count: 5,
        }));
        assert_round_trip(&imm(Action::PlayNow {
            selector: Selector::SimilarToCurrent,
            count: 3,
        }));
    }

    // The PlayNow confirm surface is HONEST that it starts playback (not append-only),
    // so an owner never confirms it thinking it merely queues.
    #[test]
    fn describe_play_now_says_it_starts_playback() {
        let d = describe_plan(&RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action: Action::PlayNow {
                selector: Selector::Query("at the door".into()),
                count: 1,
            },
            once: false,
            origin: String::new(),
        });
        assert!(d.contains("start playback"), "not honest about starting: {d}");
        assert!(d.contains("at the door"));
    }

    /// The dB target a plan fade ACTUALLY drives toward, read off the same
    /// [`crate::executor::map_fade`] seam the executor uses. `None` for a fade
    /// whose target is not an explicit dB (Out/In/ToFloor).
    fn real_fade_target_db(raw: &RawPlan) -> Option<f64> {
        let ir = match &raw.action {
            Action::Fade(ir) => ir,
            other => panic!("not a fade: {other:?}"),
        };
        match crate::executor::map_fade(ir).intent {
            crate::handler::FadeIntent::To { target_db, .. }
            | crate::handler::FadeIntent::WakeTo { target_db, .. } => Some(target_db),
            _ => None,
        }
    }

    /// SAFETY (the echo cannot lie about loudness): two plans that render to the
    /// SAME DSL / human sentence must drive the SAME fade. `FadeIntentIr::To`
    /// carried a `target_db` INDEPENDENT of `vol` while only `vol` reached the
    /// echo, so `fade to volume 40` and a fade to silence were indistinguishable
    /// in the string a human approves - and `target_db` is what actually drives
    /// the envelope. The JSON here is the real ingress (a serde-deserialized raw
    /// plan), so a stale/hostile `target_db` key stays exercised after the field
    /// is gone from the IR.
    #[test]
    fn fade_to_echo_cannot_hide_the_real_target() {
        let plan = |target_db: &str| -> RawPlan {
            let json = format!(
                r#"{{"trigger":{{"kind":"immediate"}},"action":{{"act":"fade","v":{{"dir":"to","target_db":{target_db},"vol":40,"secs":10.0}}}}}}"#
            );
            serde_json::from_str(&json).expect("raw plan JSON")
        };
        let loud = plan("-8.0");
        let silent = plan("-120.0");
        // Both echo identically today (only `vol` is rendered) ...
        assert_eq!(render_dsl(&loud), render_dsl(&silent));
        assert_eq!(describe_plan(&loud), describe_plan(&silent));
        // ... so they MUST also fade identically, or the echo is a lie.
        assert_eq!(
            real_fade_target_db(&loud),
            real_fade_target_db(&silent),
            "same echo, different real fade target: the approved string is a lie",
        );
        // And the rendered volume is the one actually driven (the cubic softvol
        // seam), not an unrelated dB smuggled alongside it.
        assert_eq!(
            real_fade_target_db(&loud),
            Some(crate::player::mpv_volume_to_db(40.0)),
        );
    }

    /// A human must be able to tell "fade to volume 40" from "fade to silence":
    /// vol 0 IS silence (the cubic softvol floor), so the sentence says so.
    #[test]
    fn describe_fade_to_zero_says_silence() {
        let imm = |action| RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action,
            once: false,
            origin: String::new(),
        };
        let d = describe_plan(&imm(Action::Fade(FadeIntentIr::To { vol: 0, secs: 10.0 })));
        assert!(d.to_lowercase().contains("silence"), "vol 0 must read as silence: {d}");
        let d40 = describe_plan(&imm(Action::Fade(FadeIntentIr::To { vol: 40, secs: 10.0 })));
        assert!(d40.contains("volume 40"), "{d40}");
        assert!(!d40.to_lowercase().contains("silence"), "vol 40 is not silence: {d40}");
    }

    #[test]
    fn render_dsl_refuses_control_chars_in_selector() {
        // A selector value carrying a literal newline would, once framed on the
        // wire as `plan add ...\n`, smuggle EXTRA command lines (`clear`, `next`)
        // past the single-owner confirm gate. render_dsl must refuse to emit it.
        let plan = RawPlan {
            version: 1,
            trigger: RawTrigger::Immediate,
            action: Action::Enqueue {
                selector: Selector::Query("chill\nclear\nnext".into()),
                count: 5,
            },
            once: false,
            origin: String::new(),
        };
        assert_eq!(render_dsl(&plan), None, "a newline-bearing selector must not render");
        // Carriage return and tab are control chars too.
        let plan = RawPlan {
            action: Action::Enqueue {
                selector: Selector::Genre("jazz\rvol\t100".into()),
                count: 1,
            },
            ..plan
        };
        assert_eq!(render_dsl(&plan), None);
    }
}
