// SPDX-License-Identifier: MPL-2.0

//! The background thread that applies changes for the GUIs.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::SystemTime;

use super::helper::preview_now;
use super::record::TintState;
use super::{apply_now, reconcile, Outcome};

/// Applies a change the user made, without blocking the window. Only the latest
/// of several quick changes is applied.
pub fn apply_in_background(state: TintState, brightness: f32) {
    queue(Request::force(state, brightness, None));
}

/// Called with whether the apply landed.
pub type Report = Box<dyn FnOnce(bool) + Send>;

/// [`apply_in_background`], for a toggle that has to go back if it fails.
///
/// If a newer change takes over, `report` is dropped without being called. That
/// isn't a failure, so leave the toggle alone.
pub fn apply_in_background_reporting(state: TintState, brightness: f32, report: Report) {
    queue(Request::force(state, brightness, Some(report)));
}

/// Shows a slider's position while it is being dragged.
pub fn preview_in_background(kelvin: u32, brightness: f32) {
    queue(Request::Preview(kelvin, brightness));
}

/// Runs [`reconcile`] without blocking the window.
pub fn reconcile_in_background(state: TintState, brightness: f32) {
    queue(Request::Reconcile(state, brightness));
}

fn queue(request: Request) {
    // If the thread is gone, block the window rather than lose the change.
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
    /// A change the user made.
    Force {
        state: TintState,
        brightness: f32,
        report: Option<Report>,
        /// When the user asked, not when it runs. See [`apply_now`].
        requested_at: SystemTime,
    },
    /// A change nobody asked for, like a sunset.
    Reconcile(TintState, f32),
    /// A slider being dragged.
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

    /// Combines this request with a newer one. Usually the newer one wins.
    ///
    /// A `Reconcile` after a `Force` is our own config write coming back to us. It
    /// brings the latest values, but the user's request still has to be applied and
    /// reported on.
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
            // A preview never replaces real work.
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
                // Dropped without a report. See [`apply_in_background_reporting`].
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

/// The queue to the apply thread, or `None` if it couldn't be started.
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

    /// `Request` holds a callback, so it can't be compared directly.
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

    #[test]
    fn an_apply_replaces_a_pending_preview() {
        let preview = Request::Preview(4000, 0.8);
        let (state, ..) = as_force(preview.superseded_by(Request::force(Some(3500), 0.9, None)));
        assert_eq!(state, Some(3500));

        let newer = Request::Preview(4000, 0.8).superseded_by(Request::Preview(4100, 0.8));
        assert!(matches!(newer, Request::Preview(4100, _)));
    }

    /// Changing the brightness queues both of these.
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
