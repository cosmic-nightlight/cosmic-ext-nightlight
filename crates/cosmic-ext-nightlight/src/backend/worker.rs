// SPDX-License-Identifier: MPL-2.0

//! The background thread that applies changes for the GUIs.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::SystemTime;

use super::helper::preview_now;
use super::record::TintState;
use super::{apply_now, reconcile, Outcome};

/// Queues an [`apply_now`] on a background thread.
///
/// The GUI processes must never apply on their event-loop thread: an apply
/// spawns `pkexec`, waits for polkit, and bounces the VT, which would freeze the
/// applet or settings window for about a second. Requests that arrive while an
/// apply is in flight coalesce, so flipping the toggle several times in a row
/// only applies the state it ended on.
pub fn apply_in_background(state: TintState, brightness: f32) {
    queue(Request::force(state, brightness, None));
}

/// Told whether an apply landed. See [`apply_in_background_reporting`].
pub type Report = Box<dyn FnOnce(bool) + Send>;

/// [`apply_in_background`], but says afterwards whether it worked.
///
/// For the one case that has to know: a toggle the user flipped. Turning the
/// night light on can fail — most often because the password prompt was
/// dismissed — and a toggle left sitting in the position the user clicked would
/// then be describing a screen that never changed, and a stored setting that
/// re-prompts the next time anything starts up. The GUIs use this to put the
/// toggle back.
///
/// The report is **dropped without being called** when a newer request
/// supersedes this one, since it is then the newer apply that describes the
/// screen. That covers a request replaced in the queue and one whose settings
/// moved on while it waited for the lock. Callers must treat that as "no
/// answer" and leave the toggle alone, not as a failure.
pub fn apply_in_background_reporting(state: TintState, brightness: f32, report: Report) {
    queue(Request::force(state, brightness, Some(report)));
}

/// Queues a preview of `kelvin` at `brightness` for a slider that is still
/// being dragged. See [`preview_now`]. Follow it with [`apply_in_background`]
/// when the slider is released.
pub fn preview_in_background(kelvin: u32, brightness: f32) {
    queue(Request::Preview(kelvin, brightness));
}

/// Queues a [`reconcile`] on the background thread; see [`apply_in_background`].
pub fn reconcile_in_background(state: TintState, brightness: f32) {
    queue(Request::Reconcile(state, brightness));
}

fn queue(request: Request) {
    // A missing worker, a poisoned lock, and a hung-up receiver all mean the
    // thread is gone; fall back to running the request inline rather than
    // dropping the change on the floor. Inline means on the caller's thread,
    // which for a GUI is its event loop — a bad place to spend a second, but a
    // better one than losing the change entirely.
    let Some(worker) = worker() else {
        request.run();
        return;
    };
    let Ok(sender) = worker.lock() else {
        request.run();
        return;
    };
    if let Err(returned) = sender.send(request) {
        returned.0.run();
    }
}

enum Request {
    /// A change the user asked for: apply it regardless of the record, and tell
    /// whoever asked whether it landed.
    Force {
        state: TintState,
        brightness: f32,
        report: Option<Report>,
        /// When the user asked, stamped as the request is queued rather than as
        /// it runs — the two can be a whole password prompt apart, and it is the
        /// asking that this has to date. See [`apply_now`].
        requested_at: SystemTime,
    },
    /// A scheduled change: apply it only if the screen doesn't already match.
    Reconcile(TintState, f32),
    /// A slider part-way through a drag: show it if that costs nothing.
    Preview(u32, f32),
}

impl Request {
    fn force(state: TintState, brightness: f32, report: Option<Report>) -> Self {
        Request::Force {
            state,
            brightness,
            report,
            requested_at: SystemTime::now(),
        }
    }

    /// Folds a newer request into this one, for the worker's drain loop.
    ///
    /// Usually the newer request simply wins: the earlier ones describe states
    /// the user has already moved on from, which is the whole point of draining.
    ///
    /// A [`Request::Force`] overtaken by a [`Request::Reconcile`] is the one
    /// pairing that is not that. It is not the user moving on — it is the config
    /// write the `Force` was queued beside arriving back as a watcher
    /// notification, and it takes that shape on every single change: the commit
    /// stores the setting and queues the apply, the store wakes our own
    /// subscription, and the resulting `ConfigUpdated` reconciles. Both requests
    /// carry the same freshly-stored values; only their intent differs.
    ///
    /// Letting the `Reconcile` win dropped the change. `Reconcile` applies
    /// nothing when the record already matches, and the record then held only
    /// the temperature (`record_applied`), so a brightness-only change found its
    /// temperature unchanged and returned `UpToDate` without touching the
    /// screen. That left the stored settings describing one screen and the user
    /// looking at another, and it stayed that way: every later tick reconciles
    /// the same snapshot against the same record and lands on `UpToDate` again,
    /// so nothing short of a temperature change or a resume discarding the
    /// record ever put it right.
    ///
    /// Only reachable with an apply already in flight — otherwise the worker has
    /// taken the `Force` before the watcher gets a word in — which is to say
    /// while the user is adjusting both sliders in the same second.
    ///
    /// So the newer *values* win, as they should. What survives is everything
    /// that made the `Force` a `Force`: the intent to apply regardless of the
    /// record, the moment the user asked (which dates the ask against a refusal
    /// arriving in the meantime — see [`apply_now`]), and the report owed to
    /// whoever is waiting to hear whether it landed.
    fn superseded_by(self, newer: Request) -> Request {
        match (self, newer) {
            (
                Request::Force {
                    report,
                    requested_at,
                    ..
                },
                Request::Reconcile(state, brightness),
            ) => Request::Force {
                state,
                brightness,
                report,
                requested_at,
            },
            // A preview is only a courtesy, so it never displaces real work.
            // The drag's next step, or its release, follows close behind.
            (older @ (Request::Force { .. } | Request::Reconcile(..)), Request::Preview(..)) => {
                older
            }
            (_, newer) => newer,
        }
    }

    fn run(self) {
        match self {
            Request::Force {
                state,
                brightness,
                report,
                requested_at,
            } => {
                // An overtaken apply drops its report unanswered, the same as
                // one superseded in the queue. It only got further because it
                // had left the queue before the newer change arrived.
                let landed = match apply_now(state, brightness, requested_at) {
                    Outcome::Landed => Some(true),
                    Outcome::Failed => Some(false),
                    Outcome::Overtaken => None,
                };
                if let (Some(report), Some(landed)) = (report, landed) {
                    report(landed);
                }
            }
            Request::Reconcile(state, brightness) => {
                reconcile(state, brightness);
            }
            Request::Preview(kelvin, brightness) => preview_now(kelvin, brightness),
        }
    }
}

/// The apply worker's queue, or `None` if the thread couldn't be spawned.
fn worker() -> Option<&'static Mutex<Sender<Request>>> {
    static WORKER: OnceLock<Option<Mutex<Sender<Request>>>> = OnceLock::new();

    WORKER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<Request>();
            match thread::Builder::new()
                .name("nightlight-apply".to_owned())
                .spawn(move || run_worker(receiver))
            {
                Ok(_handle) => Some(Mutex::new(sender)),
                Err(err) => {
                    eprintln!("backend: failed to spawn the apply thread ({err})");
                    None
                }
            }
        })
        .as_ref()
}

fn run_worker(receiver: Receiver<Request>) {
    while let Ok(mut request) = receiver.recv() {
        // Only the most recent request matters — the earlier ones describe
        // states the user has already moved on from. Dropping a superseded
        // `Force` drops its report unanswered, which is the intended signal:
        // its outcome would describe a screen that request never got to set.
        // See [`Request::superseded_by`] for the one pairing where the newer
        // request is not the user moving on, and does not get to win outright.
        while let Ok(newer) = receiver.try_recv() {
            request = request.superseded_by(newer);
        }
        request.run();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::backend::tests::t0;
    use std::time::Duration;

    /// Pulls the parts back out of a request, so a fold can be asserted on
    /// without `Request` needing to be comparable — it holds a boxed callback,
    /// which is neither `Debug` nor `PartialEq`.
    fn as_force(request: Request) -> (TintState, f32, Option<Report>, SystemTime) {
        match request {
            Request::Force {
                state,
                brightness,
                report,
                requested_at,
            } => (state, brightness, report, requested_at),
            Request::Reconcile(state, brightness) => {
                panic!("expected a forced apply, got a reconcile of {state:?} at {brightness}")
            }
            Request::Preview(kelvin, brightness) => {
                panic!("expected a forced apply, got a preview of {kelvin} at {brightness}")
            }
        }
    }

    /// A drag's preview arriving behind real work must not push it out of the
    /// queue: the apply the user is owed would never run.
    #[test]
    fn a_preview_does_not_displace_an_apply() {
        let force = Request::force(Some(3500), 0.9, None);
        let (state, brightness, ..) = as_force(force.superseded_by(Request::Preview(4000, 0.8)));
        assert_eq!((state, brightness), (Some(3500), 0.9));

        let reconcile = Request::Reconcile(Some(3500), 0.9);
        assert!(matches!(
            reconcile.superseded_by(Request::Preview(4000, 0.8)),
            Request::Reconcile(Some(3500), _)
        ));
    }

    /// The other way round, the release of a drag replaces its previews.
    #[test]
    fn an_apply_replaces_a_pending_preview() {
        let preview = Request::Preview(4000, 0.8);
        let (state, ..) = as_force(preview.superseded_by(Request::force(Some(3500), 0.9, None)));
        assert_eq!(state, Some(3500));

        let newer = Request::Preview(4000, 0.8).superseded_by(Request::Preview(4100, 0.8));
        assert!(matches!(newer, Request::Preview(4100, _)));
    }

    /// The queue as a brightness change actually fills it: the commit stores the
    /// setting and queues the apply, and the store wakes our own config
    /// subscription, whose `ConfigUpdated` reconciles the very same values. With
    /// an apply already in flight both are sitting there when the worker drains.
    ///
    /// The reconcile used to win, and a reconcile whose temperature matches the
    /// record applies nothing at all — so the brightness the user just chose
    /// never reached the screen, and no later tick put it there either.
    #[test]
    fn a_reconcile_does_not_cancel_an_apply_the_user_asked_for() {
        let asked = Request::Force {
            state: Some(3500),
            brightness: 1.0,
            report: None,
            requested_at: t0(),
        };

        let (state, brightness, _, _) =
            as_force(asked.superseded_by(Request::Reconcile(Some(3500), 0.6)));

        assert_eq!(state, Some(3500));
        assert_eq!(
            brightness, 0.6,
            "the newer values still win, only the intent is kept"
        );
    }

    /// The fold has to keep the moment the *user* asked, not the moment it was
    /// folded: that timestamp is what decides whether a password prompt refused
    /// in the meantime has already answered this request. See [`apply_now`].
    #[test]
    fn a_folded_apply_keeps_the_moment_the_user_asked() {
        let asked = Request::Force {
            state: None,
            brightness: 1.0,
            report: None,
            requested_at: t0(),
        };

        let (_, _, _, requested_at) =
            as_force(asked.superseded_by(Request::Reconcile(Some(4000), 1.0)));

        assert_eq!(requested_at, t0());
    }

    /// A toggle is put back when its apply doesn't land, which it only hears
    /// about through the report. Folding has to carry that along, or flipping the
    /// toggle while another apply is in flight leaves it describing a screen it
    /// may never have set.
    #[test]
    fn a_folded_apply_still_answers_its_caller() {
        let (tx, rx) = mpsc::channel();
        let asked = Request::Force {
            state: Some(3500),
            brightness: 1.0,
            report: Some(Box::new(move |ok| {
                let _ = tx.send(ok);
            })),
            requested_at: t0(),
        };

        let (_, _, report, _) = as_force(asked.superseded_by(Request::Reconcile(Some(3500), 0.6)));

        report.expect("the report survives the fold")(true);
        assert_eq!(rx.try_recv(), Ok(true));
    }

    /// Two reconciles in a row is the ordinary case for a window that both
    /// applies and ticks; the fold has to survive being applied repeatedly.
    #[test]
    fn folding_repeatedly_keeps_the_latest_values() {
        let asked = Request::Force {
            state: Some(3500),
            brightness: 1.0,
            report: None,
            requested_at: t0(),
        };

        let folded = asked
            .superseded_by(Request::Reconcile(Some(3500), 0.6))
            .superseded_by(Request::Reconcile(Some(2700), 0.4));
        let (state, brightness, _, requested_at) = as_force(folded);

        assert_eq!(state, Some(2700));
        assert_eq!(brightness, 0.4);
        assert_eq!(requested_at, t0());
    }

    /// Nothing above changes what the drain loop is for. A newer apply is the
    /// user moving on, so it wins outright — values, timestamp and all.
    #[test]
    fn a_newer_apply_supersedes_an_older_one() {
        let asked = Request::Force {
            state: Some(3500),
            brightness: 1.0,
            report: None,
            requested_at: t0(),
        };
        let newer_at = t0() + Duration::from_secs(5);

        let (state, brightness, _, requested_at) = as_force(asked.superseded_by(Request::Force {
            state: None,
            brightness: 0.5,
            report: None,
            requested_at: newer_at,
        }));

        assert_eq!(state, None);
        assert_eq!(brightness, 0.5);
        assert_eq!(requested_at, newer_at);
    }

    /// And an apply queued *after* a reconcile still replaces it, which is the
    /// direction that was never in question.
    #[test]
    fn an_apply_supersedes_the_reconcile_before_it() {
        let pending = Request::Reconcile(Some(3500), 1.0);

        let (state, brightness, _, _) = as_force(pending.superseded_by(Request::Force {
            state: Some(2700),
            brightness: 0.5,
            report: None,
            requested_at: t0(),
        }));

        assert_eq!(state, Some(2700));
        assert_eq!(brightness, 0.5);
    }
}
