// SPDX-License-Identifier: MPL-2.0

//! How long to wait after a failed apply before trying again.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use super::helper::Failure;
use super::record::{applied, format_applied, parse_applied, record_applied, Shown, TintState};

/// Deals with an apply that failed, and says whether it counts as done anyway.
///
/// Usually it doesn't: the failure is recorded and backed off from. A partial
/// apply is the exception once it has been retried a few times. Its failing
/// displays are most likely failing for good (a GPU the helper can't drive),
/// and each retry is a VT bounce that flickers every screen that did work. So
/// after [`LAST_PARTIAL_RETRY_DELAY`] the state is recorded as shown and left
/// alone, until the tint or the displays change.
///
/// Callers must hold the apply lock.
pub(super) fn settle_failure(wanted: &Shown, failure: Failure) -> bool {
    let retries_spent = failure == Failure::Partial
        && current_backoff().is_some_and(|backoff| {
            retrying(&backoff, wanted) && backoff.delay >= LAST_PARTIAL_RETRY_DELAY
        });
    if retries_spent {
        eprintln!("backend: some displays still can't be changed; leaving them as they are");
        record_applied(wanted);
        clear_backoff();
        return true;
    }
    note_failure(wanted.state, Some(wanted), failure);
    false
}

/// Whether `backoff` is a partial apply of exactly `wanted`, whose retries
/// [`settle_failure`] is counting.
///
/// The brightness and displays count as well as the tint. A brightness change
/// or a monitor plugged in while an earlier target is on its last retry is a
/// new target, and gets its own retries rather than the one left over. A record
/// with no target matches nothing, so its retries start again from the first.
fn retrying(backoff: &Backoff, wanted: &Shown) -> bool {
    backoff.failure == Failure::Partial && backoff.target.as_ref() == Some(wanted)
}

/// The longest wait before a partial apply is retried. The retry after it is
/// the last; see [`settle_failure`].
const LAST_PARTIAL_RETRY_DELAY: Duration = Duration::from_secs(40);

/// How long to wait before retrying the same state after a failed apply, and the
/// ceiling that delay doubles up to.
///
/// Something has to damp this: `reconcile` runs on a 15-second tick, and a
/// failure that persists — displays asleep, no CRTCs up yet, the session not
/// foreground — would otherwise re-spawn `pkexec` and re-bounce the VT every
/// tick, forever. These are faults that tend to clear on their own, so the first
/// retry is quick.
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(300);

/// The same, for an apply the user refused: they dismissed the password prompt,
/// or they are not in `wheel`/`sudo` and polkit turned them down.
///
/// This needs its own, far longer scale. The delays above are tuned for faults
/// that fix themselves while nobody is watching, but a dismissed prompt fixes
/// itself only when a person decides otherwise — and every retry re-opens the
/// dialog they just closed. On the five-minute ceiling above, one dismissal at
/// sunset costs around a hundred password prompts before sunrise. Starting at an
/// hour and doubling to six turns that into two or three, which is a reminder
/// rather than a siege.
///
/// It stays finite, and deliberately so: the prompt may have been dismissed by
/// accident, or mistyped. Anything the user does themselves is faster than
/// waiting it out, because neither route consults the backoff — the toggle goes
/// through `apply_now`, and the settings row through `run_host_setup`.
const FIRST_AUTH_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);
const MAX_AUTH_RETRY_DELAY: Duration = Duration::from_secs(6 * 60 * 60);

/// The apply we are currently backing off from, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Backoff {
    /// The state that failed. A request for a *different* state is always worth
    /// trying immediately — the world has changed.
    state: TintState,
    /// When it becomes worth trying again, on the **wall** clock, so the deadline
    /// means the same thing to every process that reads it. The monotonic clock
    /// cannot be shared: its zero is per-boot at best and its readings are not
    /// comparable between processes at all.
    ///
    /// Wall clock is also the honest clock for what this measures. "Re-offer in
    /// an hour" is a promise about the user's hour, and suspending the machine in
    /// the middle of it should spend that hour, not pause it.
    retry_at: SystemTime,
    delay: Duration,
    /// What went wrong, which decides how far the record reaches. Only a refusal
    /// speaks for the user, and so only a refusal can answer a request that was
    /// made before it — see [`refused_since`] and [`covers`].
    failure: Failure,
    /// The whole apply that failed, brightness and displays included, so a
    /// partial apply's retries are counted per target (see [`retrying`]).
    /// `None` for a refusal from the host setup, and in a record written by a
    /// version that did not store it.
    target: Option<Shown>,
}

/// Path of the file recording the apply every process is backing off from.
///
/// A refusal is a fact about the *user* — they dismissed the dialog, or polkit
/// will not authorize them at all — rather than about whichever process happened
/// to be the one asking. So it has to be shared, for the same reason the applied
/// record is: our processes all reconcile on the same tick and queue up on the
/// apply lock behind each other.
///
/// Without this they each learned about a refusal only by earning their own. One
/// click with the applet and the settings window both open put up two prompts:
/// the first process asked and was refused, and the second — already blocked on
/// the lock, and with nothing in the record to say the state had been refused
/// rather than never tried — walked straight into pkexec the moment the lock came
/// free. A success suppressed the duplicate and a refusal did not, which is why
/// it only ever showed up before authenticating.
///
/// Lives beside the applied record and is read and written under the apply lock,
/// so it needs no locking of its own.
fn backoff_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime_dir).join("cosmic-nightlight-backoff"))
}

/// What *this* process is backing off from, consulted when the shared record is
/// unavailable (no runtime directory, or writing it has failed) so that losing
/// the file costs us the sharing rather than the damping.
fn backoff() -> &'static Mutex<Option<Backoff>> {
    static BACKOFF: Mutex<Option<Backoff>> = Mutex::new(None);
    &BACKOFF
}

/// The backoff in force, preferring the shared record so that a refusal any of
/// our processes collected counts for all of them.
fn current_backoff() -> Option<Backoff> {
    recorded_backoff().or_else(|| {
        backoff()
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    })
}

fn recorded_backoff() -> Option<Backoff> {
    let text = std::fs::read_to_string(backoff_path()?).ok()?;
    parse_backoff(&text)
}

/// Whether applying `state` should be skipped for now after earlier failures.
pub(super) fn backing_off(state: TintState) -> bool {
    current_backoff().is_some_and(|backoff| holds(&backoff, state, SystemTime::now()))
}

/// Whether an authentication refusal has been recorded since `instant`.
///
/// This is what keeps one "no" from being spent more than once. Our processes
/// queue privileged work up behind each other on the apply lock, so by the time
/// a request reaches the front the user may already have turned down the prompt
/// belonging to the request ahead of it — and that answer covers this one too,
/// because it is the same credential being asked for either way.
///
/// Deliberately not keyed to the state: what was refused is the authentication,
/// not the tint, so a request carrying a different temperature would put up the
/// identical dialog and collect the identical answer.
pub(super) fn refused_since(instant: SystemTime) -> bool {
    current_backoff().is_some_and(|backoff| answers_a_request_from(&backoff, instant))
}

/// Whether `backoff` is a refusal that also answers a request made at
/// `requested_at`.
///
/// Split out so the ordering can be tested without a record on disk to arrange.
fn answers_a_request_from(backoff: &Backoff, requested_at: SystemTime) -> bool {
    // Only a person can answer for a person. An ordinary fault put no question
    // in front of anyone, so it speaks for nothing but itself.
    if backoff.failure != Failure::Auth {
        return false;
    }
    // The deadline was set `delay` past the moment of the refusal, so stepping
    // back by it recovers that moment without storing it twice.
    backoff
        .retry_at
        .checked_sub(backoff.delay)
        .is_some_and(|refused_at| refused_at >= requested_at)
}

/// Whether `backoff` speaks to a request for `state`.
///
/// An ordinary fault is a fact about what was attempted — a helper that rejected
/// this tint may be perfectly happy with the next one — so it holds only against
/// the state that hit it. A refusal is a fact about the user, and holds against
/// every state: any privileged call raises the same dialog and gets the same
/// answer, whatever tint it happens to be carrying.
fn covers(backoff: &Backoff, state: TintState) -> bool {
    backoff.failure == Failure::Auth || backoff.state == state
}

/// Whether `backoff` still stands against a request for `state` at `now`.
///
/// Split out so the wall clock can be supplied by a test rather than waited on.
fn holds(backoff: &Backoff, state: TintState, now: SystemTime) -> bool {
    if !covers(backoff, state) {
        return false;
    }
    // `Err`, or a remainder of zero, means the deadline has been reached: the
    // wait is over.
    let Ok(remaining) = backoff.retry_at.duration_since(now) else {
        return false;
    };
    if remaining.is_zero() {
        return false;
    }
    // A deadline further out than the longest wait we ever set cannot be one of
    // ours — the clock has been stepped backwards under a record already written,
    // by an NTP correction or a dual-boot leaving the RTC in local time. Left
    // alone it would park the tint until the clock caught up, which for a year's
    // step means forever. Treat it as expired and re-earn it if the failure is
    // still there.
    remaining <= MAX_AUTH_RETRY_DELAY
}

/// How long to wait after a failure, given how long we waited after the previous
/// one at this same state (`None` if there wasn't one, or it was for a different
/// state — a different state is always worth trying at once).
///
/// Clamped into *this* failure's range rather than carrying the last one's, so
/// the two scales cannot leak into each other: a dismissed prompt following a
/// few fast retries still waits the full hour, and an ordinary fault following a
/// dismissal doesn't inherit the hours.
fn retry_delay(previous: Option<Duration>, failure: Failure) -> Duration {
    let (first, max) = match failure {
        Failure::Auth => (FIRST_AUTH_RETRY_DELAY, MAX_AUTH_RETRY_DELAY),
        Failure::Other | Failure::Partial => (FIRST_RETRY_DELAY, MAX_RETRY_DELAY),
    };
    match previous {
        // Still failing the same way: wait twice as long as last time.
        // Saturating, because `previous` can come from the shared record, and a
        // damaged one may hold a delay too large to double.
        Some(previous) => previous.saturating_mul(2).clamp(first, max),
        None => first,
    }
}

/// Records a failed apply, so the next attempt at the same state — from this
/// process or any of the others — waits.
///
/// The previous delay is read back from the shared record too, so a failure that
/// keeps happening doubles once per attempt rather than once per attempt *per
/// process*, which would have three processes climbing three separate ladders.
///
/// `target` is the whole apply that failed, when there was one.
///
/// Callers must hold the apply lock.
fn note_failure(state: TintState, target: Option<&Shown>, failure: Failure) {
    let previous = carried_delay(current_backoff().as_ref(), state, target, failure);
    let delay = retry_delay(previous, failure);

    eprintln!(
        "backend: apply failed ({failure:?}); retrying in {}s at the earliest",
        delay.as_secs()
    );
    store_backoff(Some(Backoff {
        state,
        retry_at: SystemTime::now() + delay,
        delay,
        failure,
        target: target.cloned(),
    }));
}

/// The delay from `previous` that a new failure of `state` doubles, if any.
///
/// A partial apply only carries on from a partial apply of the same target, so
/// a new target's retries start from the first (see [`retrying`]). Every other
/// failure carries on from whatever [`covers`] it.
fn carried_delay(
    previous: Option<&Backoff>,
    state: TintState,
    target: Option<&Shown>,
    failure: Failure,
) -> Option<Duration> {
    let previous = previous.filter(|backoff| covers(backoff, state))?;
    if failure == Failure::Partial && !target.is_some_and(|target| retrying(previous, target)) {
        return None;
    }
    Some(previous.delay)
}

/// Records a refusal that came from the host setup's own prompt rather than from
/// an apply, so the applies queued behind it are answered by it too.
///
/// The state recorded is immaterial and never consulted: a refusal holds against
/// every state (see [`covers`]). It carries what is on screen so the log line
/// reads sensibly.
///
/// Callers must hold the apply lock.
pub(super) fn note_auth_refusal() {
    note_failure(applied().and_then(|shown| shown.state), None, Failure::Auth);
}

/// Clears the backoff: something just worked, so nothing is worth waiting out.
///
/// Callers must hold the apply lock.
pub(super) fn clear_backoff() {
    store_backoff(None);
}

/// Writes `backoff` to both the shared record and this process's own copy.
fn store_backoff(backoff_state: Option<Backoff>) {
    *backoff().lock().unwrap_or_else(|err| err.into_inner()) = backoff_state.clone();

    let Some(path) = backoff_path() else {
        return;
    };
    let result = match backoff_state {
        Some(backoff) => std::fs::write(&path, format_backoff(&backoff)),
        None => match std::fs::remove_file(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    };
    if let Err(err) = result {
        eprintln!("backend: failed to record the apply backoff in {path:?}: {err}");
        // Whatever is on disk now describes some older attempt, and a stale
        // deadline is worse than none: it would hold every process off a state
        // one of them may since have been asked for. Take it out of play and let
        // each process fall back to its own copy, which is what they had before
        // the record was shared.
        let _ = std::fs::remove_file(&path);
    }
}

/// Renders a backoff as `<state> <retry-at> <delay> <failure>`, the deadline in
/// seconds since the epoch so it reads the same in every process, followed by
/// `<brightness> <displays>` when it has a target. Those go last because older
/// versions stop reading after the failure.
fn format_backoff(backoff: &Backoff) -> String {
    let retry_at = backoff
        .retry_at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|since_epoch| since_epoch.as_secs())
        .unwrap_or_default();
    let failure = match backoff.failure {
        Failure::Auth => "auth",
        Failure::Other => "other",
        Failure::Partial => "partial",
    };
    let mut text = format!(
        "{} {retry_at} {} {failure}",
        format_applied(backoff.state),
        backoff.delay.as_secs()
    );
    if let Some(target) = &backoff.target {
        text.push_str(&format!(" {} {}", target.brightness, target.displays));
    }
    text
}

/// Parses a recorded backoff, or `None` if the record is unreadable — which
/// callers must treat as "nothing to wait for". Failing open is the right way
/// round here: the cost is a retry that could have waited, where failing closed
/// would park the tint on a record nobody can read.
fn parse_backoff(text: &str) -> Option<Backoff> {
    let mut fields = text.split_whitespace();
    let state = parse_applied(fields.next()?)?;
    // Checked: a record holding a time past what `SystemTime` can represent is
    // as unreadable as one holding letters, and the plain `+` panics on it.
    let retry_at =
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(fields.next()?.parse().ok()?))?;
    let delay = Duration::from_secs(fields.next()?.parse().ok()?);
    let failure = match fields.next()? {
        "auth" => Failure::Auth,
        "other" => Failure::Other,
        "partial" => Failure::Partial,
        _ => return None,
    };
    let target = match (fields.next(), fields.next()) {
        (Some(brightness), Some(displays)) => Some(Shown {
            state,
            brightness: brightness.parse().ok()?,
            displays: displays.to_owned(),
        }),
        _ => None,
    };
    Some(Backoff {
        state,
        retry_at,
        delay,
        failure,
        target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::backend::tests::t0;

    /// Replays the backoff against the reconcile tick, counting how many times a
    /// persistent failure would reach `pkexec` over `hours`. For a `Failure::Auth`
    /// that count is a count of password prompts put in front of the user.
    fn attempts_over(hours: u64, failure: Failure) -> usize {
        let mut elapsed = Duration::ZERO;
        let mut delay: Option<Duration> = None;
        let mut next_attempt = Duration::ZERO;
        let mut attempts = 0;

        while elapsed < Duration::from_secs(hours * 60 * 60) {
            if elapsed >= next_attempt {
                attempts += 1;
                let waited = retry_delay(delay, failure);
                next_attempt = elapsed + waited;
                delay = Some(waited);
            }
            elapsed += crate::TICK_INTERVAL;
        }
        attempts
    }

    /// A fault that clears on its own — a display asleep, no CRTCs up yet — is
    /// worth retrying briskly, and nobody sees the retries.
    #[test]
    fn an_ordinary_failure_retries_briskly() {
        assert_eq!(retry_delay(None, Failure::Other), FIRST_RETRY_DELAY);
        assert!(attempts_over(8, Failure::Other) > 90);
    }

    /// The regression this exists for: on the ordinary schedule, one dismissed
    /// password prompt at sunset reopened the dialog about a hundred times before
    /// sunrise.
    #[test]
    fn a_dismissed_prompt_does_not_besiege_the_user() {
        assert_eq!(retry_delay(None, Failure::Auth), FIRST_AUTH_RETRY_DELAY);
        let prompts = attempts_over(8, Failure::Auth);
        assert!(
            (1..=4).contains(&prompts),
            "a dismissed prompt should be re-offered a couple of times a night, got {prompts}"
        );
    }

    /// Each failure is damped on its own scale, however the two interleave, so a
    /// dismissal can never be retried on the five-second one.
    #[test]
    fn the_two_scales_do_not_leak_into_each_other() {
        // A dismissal after a run of fast retries still waits the full hour.
        assert_eq!(
            retry_delay(Some(FIRST_RETRY_DELAY), Failure::Auth),
            FIRST_AUTH_RETRY_DELAY
        );
        assert_eq!(
            retry_delay(Some(MAX_RETRY_DELAY), Failure::Auth),
            FIRST_AUTH_RETRY_DELAY
        );
        // An ordinary fault after a dismissal doesn't inherit the hours.
        assert_eq!(
            retry_delay(Some(MAX_AUTH_RETRY_DELAY), Failure::Other),
            MAX_RETRY_DELAY
        );
    }

    /// A refusal recorded at [`t0`], as `note_failure` would write it.
    fn refusal_at(now: SystemTime, state: TintState) -> Backoff {
        Backoff {
            state,
            retry_at: now + FIRST_AUTH_RETRY_DELAY,
            delay: FIRST_AUTH_RETRY_DELAY,
            failure: Failure::Auth,
            target: None,
        }
    }

    /// A backoff has to survive the trip through the file that shares it, or the
    /// process that reads it back learns nothing and prompts again.
    #[test]
    fn a_backoff_round_trips() {
        for state in [None, Some(2500), Some(6500)] {
            for failure in [Failure::Auth, Failure::Other, Failure::Partial] {
                let backoff = Backoff {
                    state,
                    // Truncated to the whole second the format stores.
                    retry_at: t0(),
                    delay: FIRST_AUTH_RETRY_DELAY,
                    failure,
                    target: None,
                };
                assert_eq!(
                    parse_backoff(&format_backoff(&backoff)),
                    Some(backoff.clone())
                );
                let backoff = Backoff {
                    target: Some(Shown::new(state, 0.8, "card1-eDP-1".to_owned())),
                    ..backoff
                };
                assert_eq!(
                    parse_backoff(&format_backoff(&backoff)),
                    Some(backoff.clone())
                );
            }
        }
    }

    /// A record from a version that stored no target still reads, as one with
    /// no target.
    #[test]
    fn a_backoff_without_a_target_reads_as_untargeted() {
        let backoff = parse_backoff("3500 1753000000 40 partial").expect("an older record");
        assert_eq!(backoff.target, None);
        assert_eq!(backoff.delay, LAST_PARTIAL_RETRY_DELAY);
    }

    /// A partial apply on its last retry, as `settle_failure` would find it.
    fn partial_on_last_retry(target: &Shown) -> Backoff {
        Backoff {
            state: target.state,
            retry_at: t0(),
            delay: LAST_PARTIAL_RETRY_DELAY,
            failure: Failure::Partial,
            target: Some(target.clone()),
        }
    }

    /// Only the same target spends the retries already used. A brightness
    /// change or a new display at the same tint is a new target, and gets
    /// retries of its own instead of being recorded as shown after one try.
    #[test]
    fn a_new_target_does_not_inherit_partial_retries() {
        let tried = Shown::new(Some(3500), 1.0, "card1-eDP-1".to_owned());
        let backoff = partial_on_last_retry(&tried);
        let dimmer = Shown::new(Some(3500), 0.8, "card1-eDP-1".to_owned());
        let plugged_in = Shown::new(Some(3500), 1.0, "card0-DP-1,card1-eDP-1".to_owned());

        assert!(retrying(&backoff, &tried));
        assert!(!retrying(&backoff, &dimmer));
        assert!(!retrying(&backoff, &plugged_in));

        let carried = |target: &Shown| {
            carried_delay(Some(&backoff), target.state, Some(target), Failure::Partial)
        };
        assert_eq!(carried(&tried), Some(LAST_PARTIAL_RETRY_DELAY));
        assert_eq!(carried(&dimmer), None);
        assert_eq!(carried(&plugged_in), None);
    }

    /// An ordinary fault still carries on from the last one at the same tint,
    /// whatever the target: it is about the helper, not the displays.
    #[test]
    fn an_ordinary_fault_carries_on_at_the_same_state() {
        let tried = Shown::new(Some(3500), 1.0, "card1-eDP-1".to_owned());
        let dimmer = Shown::new(Some(3500), 0.8, "card1-eDP-1".to_owned());
        let failed = Backoff {
            failure: Failure::Other,
            ..partial_on_last_retry(&tried)
        };

        assert_eq!(
            carried_delay(Some(&failed), Some(3500), Some(&dimmer), Failure::Other),
            Some(LAST_PARTIAL_RETRY_DELAY)
        );
        assert_eq!(
            carried_delay(Some(&failed), Some(4000), Some(&dimmer), Failure::Other),
            None
        );
    }

    /// An unreadable record must not park the tint: nothing to wait for beats
    /// waiting on something nobody can read.
    #[test]
    fn unreadable_backoffs_are_ignored() {
        assert_eq!(parse_backoff(""), None);
        assert_eq!(parse_backoff("garbage"), None);
        // Truncated writes, and a record from a build that wrote a format we no
        // longer understand.
        assert_eq!(parse_backoff("3500"), None);
        assert_eq!(parse_backoff("3500 1753000000"), None);
        assert_eq!(parse_backoff("3500 1753000000 3600"), None);
        assert_eq!(parse_backoff("off notanumber 3600 auth"), None);
        assert_eq!(parse_backoff("3500 1753000000 3600 sideways"), None);
        // A deadline too far out for `SystemTime` to hold.
        assert_eq!(parse_backoff(&format!("off {} 3600 auth", u64::MAX)), None);
    }

    /// A delay read back from a damaged record is clamped, not overflowed.
    #[test]
    fn a_huge_recorded_delay_still_clamps() {
        let huge = Duration::from_secs(u64::MAX);
        assert_eq!(retry_delay(Some(huge), Failure::Other), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(Some(huge), Failure::Auth), MAX_AUTH_RETRY_DELAY);
    }

    /// The two-GUI bug. One click with the applet and the settings window open:
    /// the first process is refused and records it, and the second — sitting on
    /// the apply lock behind it — must find that record rather than putting the
    /// same dialog up again.
    #[test]
    fn a_refusal_one_process_collected_holds_off_the_others() {
        let refused = refusal_at(t0(), Some(3500));
        // What the second process reads back a moment later.
        let shared = parse_backoff(&format_backoff(&refused)).expect("a record we just wrote");

        assert!(holds(&shared, Some(3500), t0() + Duration::from_secs(1)));
        // Still holding most of an hour later, and released after it.
        assert!(holds(
            &shared,
            Some(3500),
            t0() + Duration::from_secs(3_500)
        ));
        assert!(!holds(&shared, Some(3500), t0() + FIRST_AUTH_RETRY_DELAY));
    }

    /// An ordinary fault is specific to what was attempted, so a request for a
    /// different tint is a different question and worth asking at once.
    #[test]
    fn an_ordinary_fault_does_not_hold_off_a_different_state() {
        let failed = Backoff {
            state: Some(3500),
            retry_at: t0() + FIRST_RETRY_DELAY,
            delay: FIRST_RETRY_DELAY,
            failure: Failure::Other,
            target: None,
        };

        assert!(holds(&failed, Some(3500), t0()));
        assert!(!holds(&failed, Some(4000), t0()));
        assert!(!holds(&failed, None, t0()));
    }

    /// A refusal is not: what was turned down is the authentication, and every
    /// state asks for it the same way. This is what stops a temperature change
    /// made while the prompt was up from spending a second prompt on the tint
    /// the user just declined.
    #[test]
    fn a_refusal_holds_off_every_state() {
        let refused = refusal_at(t0(), Some(3500));

        assert!(holds(&refused, Some(3500), t0()));
        assert!(holds(&refused, Some(4000), t0()));
        assert!(holds(&refused, None, t0()));
    }

    /// The pile-up this exists to stop. With a password prompt already on
    /// screen, changing the temperature, the brightness, or the schedule queues
    /// more privileged work behind it — all of it decided before the user had
    /// seen any answer. Cancelling the prompt answers the lot.
    #[test]
    fn a_refusal_answers_everything_queued_before_it() {
        let clicked_toggle = t0();
        let changed_temperature = t0() + Duration::from_secs(3);
        let picked_a_schedule = t0() + Duration::from_secs(6);
        // The user cancels a few seconds after that, and the refusal is recorded
        // then rather than when the toggle was clicked.
        let refused = refusal_at(t0() + Duration::from_secs(9), Some(3500));

        for (requested_at, what) in [
            (clicked_toggle, "the toggle"),
            (changed_temperature, "the temperature"),
            (picked_a_schedule, "the schedule"),
        ] {
            assert!(
                answers_a_request_from(&refused, requested_at),
                "{what} was asked for before the refusal, so the refusal answers it"
            );
        }
    }

    /// The other half of the same rule. Acting *after* seeing the prompt close
    /// is the user trying again, which is exactly what the backoff must never
    /// swallow — a dismissal can be a slip, and clicking the toggle again has to
    /// work rather than going quiet for an hour.
    #[test]
    fn a_refusal_does_not_answer_a_request_made_after_it() {
        let refused = refusal_at(t0(), Some(3500));

        assert!(!answers_a_request_from(
            &refused,
            t0() + Duration::from_secs(1)
        ));
    }

    /// An ordinary fault never showed the user anything, so it cannot stand in
    /// for an answer from them — the queued work behind it is still worth doing.
    #[test]
    fn an_ordinary_fault_answers_nothing() {
        let failed = Backoff {
            failure: Failure::Other,
            ..refusal_at(t0() + Duration::from_secs(9), Some(3500))
        };

        assert!(!answers_a_request_from(&failed, t0()));
    }

    /// The record carries a wall-clock deadline, so a clock stepped backwards
    /// underneath it must not park the tint until the clock catches up.
    #[test]
    fn a_deadline_beyond_any_we_set_is_treated_as_expired() {
        let stepped_back = Backoff {
            retry_at: t0() + MAX_AUTH_RETRY_DELAY + Duration::from_secs(1),
            delay: MAX_AUTH_RETRY_DELAY,
            ..refusal_at(t0(), Some(3500))
        };

        assert!(!holds(&stepped_back, Some(3500), t0()));
        // The longest wait we do set is still honored, so the clamp cannot eat a
        // legitimate backoff.
        assert!(holds(
            &Backoff {
                retry_at: t0() + MAX_AUTH_RETRY_DELAY,
                ..stepped_back.clone()
            },
            Some(3500),
            t0()
        ));
    }

    /// Both scales have to actually stop growing, or a long-lived session ends up
    /// never retrying at all.
    #[test]
    fn both_scales_are_bounded() {
        let mut delay = FIRST_RETRY_DELAY;
        let mut auth = FIRST_AUTH_RETRY_DELAY;
        for _ in 0..40 {
            delay = retry_delay(Some(delay), Failure::Other);
            auth = retry_delay(Some(auth), Failure::Auth);
        }
        assert_eq!(delay, MAX_RETRY_DELAY);
        assert_eq!(auth, MAX_AUTH_RETRY_DELAY);
    }
}
