// SPDX-License-Identifier: MPL-2.0

//! How long to wait after a failed apply before trying again.
//!
//! The wait is shared by all our processes, so that one dismissed password
//! prompt doesn't lead to another from the next process in line.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use super::helper::Failure;
use super::lock::locked;
use super::record::{
    applied, format_applied, parse_applied, record_applied, runtime_file, Shown, TintState,
};

/// Records a failed apply. Returns true if it should count as done anyway.
///
/// That is only for a partial apply that has used up its retries. The displays
/// that failed probably always will, and each retry flickers the others.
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

/// Whether `backoff` is for a partial apply of exactly `wanted`. Anything else
/// gets its own set of retries.
fn retrying(backoff: &Backoff, wanted: &Shown) -> bool {
    backoff.failure == Failure::Partial && backoff.target.as_ref() == Some(wanted)
}

/// The last retry of a partial apply comes after this wait.
const LAST_PARTIAL_RETRY_DELAY: Duration = Duration::from_secs(40);

/// For problems that tend to clear up on their own. The wait doubles each time.
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(300);

/// For a password prompt the user dismissed. Every retry opens it again, so
/// these are rare. The user's own clicks don't wait for this.
const FIRST_AUTH_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);
const MAX_AUTH_RETRY_DELAY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Backoff {
    state: TintState,
    /// On the wall clock, which all our processes agree on.
    retry_at: SystemTime,
    delay: Duration,
    failure: Failure,
    /// What was being applied. `None` when the host setup was refused, and in
    /// records from older versions.
    target: Option<Shown>,
}

fn backoff_path() -> Option<PathBuf> {
    runtime_file("cosmic-nightlight-backoff")
}

/// This process's own copy, for when the file can't be used.
static BACKOFF: Mutex<Option<Backoff>> = Mutex::new(None);

fn current_backoff() -> Option<Backoff> {
    recorded_backoff().or_else(|| locked(&BACKOFF).clone())
}

fn recorded_backoff() -> Option<Backoff> {
    let text = std::fs::read_to_string(backoff_path()?).ok()?;
    parse_backoff(&text)
}

/// Whether to hold off applying `state` after an earlier failure.
pub(super) fn backing_off(state: TintState) -> bool {
    current_backoff().is_some_and(|backoff| holds(&backoff, state, SystemTime::now()))
}

/// Whether the user has refused a password prompt since `instant`.
pub(super) fn refused_since(instant: SystemTime) -> bool {
    current_backoff().is_some_and(|backoff| answers_a_request_from(&backoff, instant))
}

fn answers_a_request_from(backoff: &Backoff, requested_at: SystemTime) -> bool {
    if backoff.failure != Failure::Auth {
        return false;
    }
    // This is when the prompt was refused.
    backoff
        .retry_at
        .checked_sub(backoff.delay)
        .is_some_and(|refused_at| refused_at >= requested_at)
}

/// Whether `backoff` is about `state`. A refused prompt covers every state,
/// since they all ask for the same password.
fn covers(backoff: &Backoff, state: TintState) -> bool {
    backoff.failure == Failure::Auth || backoff.state == state
}

fn holds(backoff: &Backoff, state: TintState, now: SystemTime) -> bool {
    if !covers(backoff, state) {
        return false;
    }
    let Ok(remaining) = backoff.retry_at.duration_since(now) else {
        return false;
    };
    if remaining.is_zero() {
        return false;
    }
    // We never wait longer than this, so the clock must have been set back.
    remaining <= MAX_AUTH_RETRY_DELAY
}

/// The next wait, given the previous one. Kept within the range for `failure`,
/// so a dismissed prompt is never retried after a few seconds.
fn retry_delay(previous: Option<Duration>, failure: Failure) -> Duration {
    let (first, max) = match failure {
        Failure::Auth => (FIRST_AUTH_RETRY_DELAY, MAX_AUTH_RETRY_DELAY),
        Failure::Other | Failure::Partial => (FIRST_RETRY_DELAY, MAX_RETRY_DELAY),
    };
    match previous {
        // Saturating, because a damaged record can hold a huge number.
        Some(previous) => previous.saturating_mul(2).clamp(first, max),
        None => first,
    }
}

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

/// The wait a new failure should build on, if there is one.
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

/// Records that the user refused the host setup's own prompt. Callers must hold
/// the apply lock.
pub(super) fn note_auth_refusal() {
    note_failure(applied().and_then(|shown| shown.state), None, Failure::Auth);
}

/// Callers must hold the apply lock.
pub(super) fn clear_backoff() {
    store_backoff(None);
}

fn store_backoff(backoff: Option<Backoff>) {
    *locked(&BACKOFF) = backoff.clone();

    let Some(path) = backoff_path() else {
        return;
    };
    let result = match backoff {
        Some(backoff) => std::fs::write(&path, format_backoff(&backoff)),
        None => match std::fs::remove_file(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    };
    if let Err(err) = result {
        eprintln!("backend: failed to record the apply backoff in {path:?}: {err}");
        // An outdated wait is worse than none.
        let _ = std::fs::remove_file(&path);
    }
}

/// `<state> <retry-at> <delay> <failure>`, then `<brightness> <displays>` if
/// there is a target. Older versions stop reading before those.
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

/// Returns `None` for an unreadable record, which means no wait.
fn parse_backoff(text: &str) -> Option<Backoff> {
    let mut fields = text.split_whitespace();
    let state = parse_applied(fields.next()?)?;
    // A plain `+` panics if the number is too large.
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

    /// How many times a failure that never clears would be tried over `hours`.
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

    #[test]
    fn an_ordinary_failure_retries_briskly() {
        assert_eq!(retry_delay(None, Failure::Other), FIRST_RETRY_DELAY);
        assert!(attempts_over(8, Failure::Other) > 90);
    }

    /// Retrying at the ordinary pace would show about a hundred prompts a night.
    #[test]
    fn a_dismissed_prompt_does_not_besiege_the_user() {
        assert_eq!(retry_delay(None, Failure::Auth), FIRST_AUTH_RETRY_DELAY);
        let prompts = attempts_over(8, Failure::Auth);
        assert!(
            (1..=4).contains(&prompts),
            "a dismissed prompt should be re-offered a couple of times a night, got {prompts}"
        );
    }

    #[test]
    fn the_two_scales_do_not_leak_into_each_other() {
        assert_eq!(
            retry_delay(Some(FIRST_RETRY_DELAY), Failure::Auth),
            FIRST_AUTH_RETRY_DELAY
        );
        assert_eq!(
            retry_delay(Some(MAX_RETRY_DELAY), Failure::Auth),
            FIRST_AUTH_RETRY_DELAY
        );
        assert_eq!(
            retry_delay(Some(MAX_AUTH_RETRY_DELAY), Failure::Other),
            MAX_RETRY_DELAY
        );
    }

    fn refusal_at(now: SystemTime, state: TintState) -> Backoff {
        Backoff {
            state,
            retry_at: now + FIRST_AUTH_RETRY_DELAY,
            delay: FIRST_AUTH_RETRY_DELAY,
            failure: Failure::Auth,
            target: None,
        }
    }

    #[test]
    fn a_backoff_round_trips() {
        for state in [None, Some(2500), Some(6500)] {
            for failure in [Failure::Auth, Failure::Other, Failure::Partial] {
                let backoff = Backoff {
                    state,
                    // The format stores whole seconds.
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

    #[test]
    fn a_backoff_without_a_target_reads_as_untargeted() {
        let backoff = parse_backoff("3500 1753000000 40 partial").expect("an older record");
        assert_eq!(backoff.target, None);
        assert_eq!(backoff.delay, LAST_PARTIAL_RETRY_DELAY);
    }

    fn partial_on_last_retry(target: &Shown) -> Backoff {
        Backoff {
            state: target.state,
            retry_at: t0(),
            delay: LAST_PARTIAL_RETRY_DELAY,
            failure: Failure::Partial,
            target: Some(target.clone()),
        }
    }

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

    #[test]
    fn unreadable_backoffs_are_ignored() {
        assert_eq!(parse_backoff(""), None);
        assert_eq!(parse_backoff("garbage"), None);
        assert_eq!(parse_backoff("3500"), None);
        assert_eq!(parse_backoff("3500 1753000000"), None);
        assert_eq!(parse_backoff("3500 1753000000 3600"), None);
        assert_eq!(parse_backoff("off notanumber 3600 auth"), None);
        assert_eq!(parse_backoff("3500 1753000000 3600 sideways"), None);
        // Too far out for `SystemTime` to hold.
        assert_eq!(parse_backoff(&format!("off {} 3600 auth", u64::MAX)), None);
    }

    #[test]
    fn a_huge_recorded_delay_still_clamps() {
        let huge = Duration::from_secs(u64::MAX);
        assert_eq!(retry_delay(Some(huge), Failure::Other), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(Some(huge), Failure::Auth), MAX_AUTH_RETRY_DELAY);
    }

    /// One click with two windows open must not show two prompts.
    #[test]
    fn a_refusal_one_process_collected_holds_off_the_others() {
        let refused = refusal_at(t0(), Some(3500));
        // What the second process reads.
        let shared = parse_backoff(&format_backoff(&refused)).expect("a record we just wrote");

        assert!(holds(&shared, Some(3500), t0() + Duration::from_secs(1)));
        assert!(holds(
            &shared,
            Some(3500),
            t0() + Duration::from_secs(3_500)
        ));
        assert!(!holds(&shared, Some(3500), t0() + FIRST_AUTH_RETRY_DELAY));
    }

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

    #[test]
    fn a_refusal_holds_off_every_state() {
        let refused = refusal_at(t0(), Some(3500));

        assert!(holds(&refused, Some(3500), t0()));
        assert!(holds(&refused, Some(4000), t0()));
        assert!(holds(&refused, None, t0()));
    }

    /// Everything changed while a prompt is up was asked for before the answer, so
    /// cancelling the prompt cancels it all.
    #[test]
    fn a_refusal_answers_everything_queued_before_it() {
        let clicked_toggle = t0();
        let changed_temperature = t0() + Duration::from_secs(3);
        let picked_a_schedule = t0() + Duration::from_secs(6);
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

    /// Clicking again after dismissing a prompt has to work.
    #[test]
    fn a_refusal_does_not_answer_a_request_made_after_it() {
        let refused = refusal_at(t0(), Some(3500));

        assert!(!answers_a_request_from(
            &refused,
            t0() + Duration::from_secs(1)
        ));
    }

    #[test]
    fn an_ordinary_fault_answers_nothing() {
        let failed = Backoff {
            failure: Failure::Other,
            ..refusal_at(t0() + Duration::from_secs(9), Some(3500))
        };

        assert!(!answers_a_request_from(&failed, t0()));
    }

    /// The clock was set back after the record was written.
    #[test]
    fn a_deadline_beyond_any_we_set_is_treated_as_expired() {
        let stepped_back = Backoff {
            retry_at: t0() + MAX_AUTH_RETRY_DELAY + Duration::from_secs(1),
            delay: MAX_AUTH_RETRY_DELAY,
            ..refusal_at(t0(), Some(3500))
        };

        assert!(!holds(&stepped_back, Some(3500), t0()));
        // The longest wait we do set still counts.
        assert!(holds(
            &Backoff {
                retry_at: t0() + MAX_AUTH_RETRY_DELAY,
                ..stepped_back.clone()
            },
            Some(3500),
            t0()
        ));
    }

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
