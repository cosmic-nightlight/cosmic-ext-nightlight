// SPDX-License-Identifier: MPL-2.0

//! The shared record of what is on screen.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use super::displays::lit_displays;
use super::host::in_flatpak;

/// What the displays are currently showing: `None` for a neutral (untinted)
/// ramp, `Some(kelvin)` for a tint at that temperature.
pub type TintState = Option<u32>;

/// What was put on the screen: the tint, its brightness, and the displays that
/// were lit at the time. The shared record holds one, and `reconcile` applies
/// when the one it wants has a different tint or brightness, or a display the
/// record lacks.
///
/// The displays are there because the tint lives in each CRTC, so a display
/// that lights up after an apply (one plugged in, or turned back on) can come up
/// without it while the tint and brightness still match. Re-applying is cheap
/// when nothing needed changing: the helper reads the hardware first and skips
/// the VT bounce if every display already shows the ramp. It waits for the
/// displays to settle first, though; see `DISPLAYS_SETTLE`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub(super) state: TintState,
    /// In thousandths, the precision the helper is given it at. Always 1000
    /// when the tint is off, since off ignores it.
    pub(super) brightness: u32,
    /// The lit connectors, sorted and comma-separated, or `-` for none.
    pub(super) displays: String,
}

impl Shown {
    pub(super) fn new(state: TintState, brightness: f32, displays: String) -> Self {
        let brightness = match state {
            Some(_) => (brightness.clamp(0.0, 1.0) * 1000.0).round() as u32,
            None => 1000,
        };
        Shown {
            state,
            brightness,
            displays,
        }
    }

    /// `state` at `brightness`, on the displays lit right now.
    pub(super) fn now(state: TintState, brightness: f32) -> Self {
        Shown::new(state, brightness, lit_displays())
    }
}

/// Path of the file tracking what is currently on screen.
///
/// It lives in the user's runtime directory, which does not line up with what
/// it describes in either direction. The directory outlives a logout: systemd
/// keeps it for `UserStopDelaySec` (10 seconds by default) after the last
/// session ends, and for good with lingering or another session open. The
/// gamma LUT, meanwhile, may not: the greeter's compositor can reset it, so a
/// quick re-login found a record saying the tint was up on a neutral screen and
/// never applied it.
///
/// So a record only counts if it was written since the current compositor
/// started; see [`record_predates_compositor`]. A new session therefore starts
/// out not knowing what is on screen, and its first reconcile asks the helper,
/// which reads the hardware; see [`assumed`].
///
/// Named `-shown` because it holds a [`Shown`]. The older `-applied` file held
/// only the temperature, and a process from before an upgrade may still be
/// reading that one; a different name keeps the two from misreading each other.
fn applied_state_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime_dir).join("cosmic-nightlight-shown"))
}

/// Reads what is currently on screen, as recorded by whichever of our
/// processes last applied one. `None` means "unknown", which callers must treat
/// as "needs applying".
pub fn applied() -> Option<Shown> {
    // Not even this process's own memory survives a new compositor: a daemon
    // run as a user service lives across a quick logout and back in.
    if record_predates_compositor() || record_predates_import() {
        return None;
    }
    recorded_on_disk().or_else(|| {
        assumed()
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    })
}

/// Records what is now on screen, so another of our processes doesn't re-apply
/// — and re-flicker — a tint this one just put up.
pub(super) fn record_applied(shown: &Shown) {
    *assumed().lock().unwrap_or_else(|err| err.into_inner()) = Some(shown.clone());

    let Some(path) = applied_state_path() else {
        return;
    };
    if let Err(err) = std::fs::write(&path, format_shown(shown)) {
        eprintln!("backend: failed to record the applied tint in {path:?}: {err}");
        // The record is now stuck describing an older tint. Stop reading it, or
        // every later reconcile would find that stale value and bounce the VT
        // again trying to "correct" a screen that is already right.
        RECORD_UNUSABLE.store(true, Ordering::Relaxed);
    }
}

/// How far the wall clock may run ahead of the monotonic clock between two
/// reconciles before we call it a suspend rather than clock drift. Well above
/// what NTP slewing or a small step correction produces.
const SUSPEND_SKEW: Duration = Duration::from_secs(30);

/// Discards the record of what is on screen when the machine has resumed from
/// suspend since this process's last reconcile, so the tint gets pushed again.
///
/// A resume reprograms the CRTCs and drops the gamma LUT we wrote, leaving the
/// screen neutral while the record still claims a tint is up — so without this
/// the reconcile that follows a resume decides there is nothing to do and the
/// user's night light silently stays off until the next schedule boundary.
///
/// Suspending pauses the monotonic clock but not the wall clock, so a gap that
/// is far longer in wall-clock terms than it is monotonically spans one. If a
/// platform's clocks don't behave that way we simply never notice a resume,
/// which is the behavior the app had before.
///
/// Every run mode reconciles on the same tick, so several of our processes can
/// each notice the same resume — and each discard the record the previous one
/// just wrote, costing an extra flicker per process. Only the first should act,
/// so a record written since the resume is taken to be another process's fresh
/// apply rather than a stale pre-suspend one.
///
/// Callers must hold the apply lock.
pub(super) fn discard_record_if_resumed() {
    let now_monotonic = Instant::now();
    let now_wall = SystemTime::now();

    let previous = clock_sample()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .replace((now_monotonic, now_wall));

    // Nothing to compare against on this process's first reconcile.
    let Some((then_monotonic, then_wall)) = previous else {
        return;
    };

    let monotonic = now_monotonic.duration_since(then_monotonic);
    // A wall clock that went *backwards* yields an error; treat it as no jump.
    let wall = now_wall.duration_since(then_wall).unwrap_or(monotonic);
    if wall.saturating_sub(monotonic) < SUSPEND_SKEW {
        return;
    }

    // The monotonic clock stood still while we were suspended, so stepping back
    // from now by the monotonic gap lands at roughly the moment we resumed. It
    // errs early by however long we were awake before suspending — under one
    // tick — which at worst leaves an apply from just before the suspend looking
    // post-resume, i.e. the behavior we had before.
    let resumed_at = now_wall - monotonic;
    if record_written_since(resumed_at) {
        return;
    }

    println!("cosmic-ext-nightlight: resumed from suspend; re-applying the tint");
    forget_applied();
}

/// The clocks as of this process's last reconcile, for spotting a suspend across
/// the gap. `None` until the first one.
fn clock_sample() -> &'static Mutex<Option<(Instant, SystemTime)>> {
    static SAMPLE: Mutex<Option<(Instant, SystemTime)>> = Mutex::new(None);
    &SAMPLE
}

/// Whether the record was written at or after `instant`. A record we can't stat
/// counts as not written, so we re-apply rather than trust it.
fn record_written_since(instant: SystemTime) -> bool {
    record_modified().is_some_and(|modified| modified >= instant)
}

/// Whether the record on disk was written before the running compositor
/// started, and so describes a screen from an earlier session (or from before a
/// compositor restart) that may since have been reset.
///
/// The compositor creates its Wayland socket in the runtime directory when it
/// starts, so the socket's mtime is that start. Every run mode has
/// `WAYLAND_DISPLAY`, the daemon's user service included, which is why this is
/// used rather than `XDG_SESSION_ID`, which a user service does not get.
///
/// No record, or no socket to compare with, counts as not stale: the first
/// already reads as unknown, and the second is how this behaved before. Nor
/// does a record we have stopped writing, since its mtime would then never
/// catch up and every reconcile would apply again.
fn record_predates_compositor() -> bool {
    !RECORD_UNUSABLE.load(Ordering::Relaxed) && predates(record_modified(), compositor_started())
}

/// Stops our processes trusting a record written before now. Called once the
/// settings have been carried over from the app ID used before 0.7.0.
///
/// A record from then was written by 0.6, which always bounced the VT and
/// recorded the tint whether or not it stayed up. Some compositors clear the
/// gamma when the VT comes back (Pop's cosmic-comp re-opens the card and resets
/// it), so the record could say the tint was up on a neutral screen. Trusted,
/// it kept the screen neutral after the upgrade until the next toggle, schedule
/// change or login.
///
/// The record is only ignored here, never removed. A 0.6 daemon can run on
/// beside us until the session ends, and a record that disappeared would have it
/// apply again the old way, with a bounce and a blink. Ignoring it costs one
/// helper call, which reads the screen and changes nothing when the tint is
/// already up, and the record that call writes is trusted as usual.
///
/// The moment of the import is kept as a file's mtime, not in memory. The
/// process that imports is often gone a moment later: an applet renames its
/// panel entry, and cosmic-panel restarts it. The file only means anything
/// until the record is next written, and the runtime directory goes with the
/// session.
///
/// Never in the flatpak, whose runtime directory is its own per app ID, so the
/// old flatpak's record is out of sight anyway. Asking there could also cost a
/// password prompt before the setup.
pub fn distrust_older_record() {
    if in_flatpak() {
        return;
    }
    let Some(path) = import_marker_path() else {
        return;
    };
    if let Err(err) = std::fs::write(&path, b"") {
        eprintln!("backend: failed to mark the settings import in {path:?}: {err}");
    }
}

/// Whether the record was written before the settings were carried over. See
/// [`distrust_older_record`].
fn record_predates_import() -> bool {
    let imported = import_marker_path()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok());
    !RECORD_UNUSABLE.load(Ordering::Relaxed) && predates(record_modified(), imported)
}

/// The file whose mtime is when the settings were carried over.
fn import_marker_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime_dir).join("cosmic-nightlight-imported"))
}

/// The decision behind [`record_predates_compositor`], split out for tests.
fn predates(record: Option<SystemTime>, compositor: Option<SystemTime>) -> bool {
    matches!((record, compositor), (Some(record), Some(compositor)) if record < compositor)
}

/// When the running compositor started, from its Wayland socket's mtime.
fn compositor_started() -> Option<SystemTime> {
    let display = std::env::var_os("WAYLAND_DISPLAY")?;
    // WAYLAND_DISPLAY may be an absolute path to the socket.
    let socket = match PathBuf::from(&display) {
        path if path.is_absolute() => path,
        name => PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(name),
    };
    std::fs::metadata(socket).ok()?.modified().ok()
}

/// When the record was last written, or `None` if it can't be stat'ed.
pub(super) fn record_modified() -> Option<SystemTime> {
    applied_state_path()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
}

/// Forgets what is on screen, so the next `reconcile` applies unconditionally.
/// Used when something outside our control has reprogrammed the CRTCs and
/// dropped our gamma LUT — a resume from suspend being the case we can detect.
fn forget_applied() {
    *assumed().lock().unwrap_or_else(|err| err.into_inner()) = None;
    if let Some(path) = applied_state_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// What *this* process believes is on screen, consulted when the shared record
/// is unavailable (no runtime directory, or writing it has failed).
///
/// It starts as `None`, unknown, rather than assuming neutral. Assuming neutral
/// was wrong after a logout with the tint up: the LUT stays on the hardware, so
/// the next session agreed with itself that the screen was neutral and never
/// cleared it. Not knowing costs one helper call at login, which reads the
/// hardware and skips the VT bounce when it already shows the right thing.
fn assumed() -> &'static Mutex<Option<Shown>> {
    static ASSUMED: Mutex<Option<Shown>> = Mutex::new(None);
    &ASSUMED
}

pub(super) fn recorded_on_disk() -> Option<Shown> {
    if RECORD_UNUSABLE.load(Ordering::Relaxed) {
        return None;
    }
    let text = std::fs::read_to_string(applied_state_path()?).ok()?;
    parse_shown(&text)
}

/// Set when a write to the shared record fails; see [`record_applied`].
static RECORD_UNUSABLE: AtomicBool = AtomicBool::new(false);

/// Parses a recorded tint state, or `None` if the record is unreadable — which
/// callers must treat as "unknown", never as "off", so a corrupt record can't
/// convince the daemon a tint it never applied is already up.
pub(super) fn parse_applied(text: &str) -> Option<TintState> {
    match text.trim() {
        "off" => Some(None),
        kelvin => kelvin.parse().ok().map(Some),
    }
}

pub(super) fn format_applied(state: TintState) -> String {
    match state {
        Some(kelvin) => kelvin.to_string(),
        None => "off".to_owned(),
    }
}

/// Renders a [`Shown`] as `<state> <brightness> <displays>`.
fn format_shown(shown: &Shown) -> String {
    format!(
        "{} {} {}",
        format_applied(shown.state),
        shown.brightness,
        shown.displays
    )
}

/// Parses a [`Shown`], or `None` if the record is unreadable, which callers
/// treat as unknown.
pub(super) fn parse_shown(text: &str) -> Option<Shown> {
    let mut fields = text.split_whitespace();
    let shown = Shown {
        state: parse_applied(fields.next()?)?,
        brightness: fields.next()?.parse().ok()?,
        displays: fields.next()?.to_owned(),
    };
    fields.next().is_none().then_some(shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::backend::displays::lit_displays_from;
    use crate::backend::tests::shown;

    #[test]
    fn applied_state_round_trips() {
        for state in [None, Some(2500), Some(6500)] {
            assert_eq!(parse_applied(&format_applied(state)), Some(state));
        }
    }

    #[test]
    fn shown_round_trips() {
        for shown in [
            shown(None, 1.0),
            shown(Some(2500), 0.51),
            Shown::new(Some(6500), 1.0, lit_displays_from(Vec::new())),
            Shown::new(
                Some(3000),
                0.9,
                lit_displays_from(vec!["card1-eDP-1".into(), "card0-HDMI-A-1".into()]),
            ),
        ] {
            assert_eq!(parse_shown(&format_shown(&shown)), Some(shown));
        }
    }

    /// A brightness the helper would round to the same value is the same
    /// state, and off ignores brightness altogether.
    #[test]
    fn brightness_compares_at_the_helpers_precision() {
        assert_eq!(shown(Some(3000), 0.5101), shown(Some(3000), 0.51));
        assert_ne!(shown(Some(3000), 0.52), shown(Some(3000), 0.51));
        assert_eq!(shown(None, 0.3), shown(None, 1.0));
    }

    /// The hotplug case: same tint, a display more.
    #[test]
    fn a_new_display_is_a_different_state() {
        let one = Shown::new(
            Some(3000),
            1.0,
            lit_displays_from(vec!["card1-eDP-1".into()]),
        );
        let two = Shown::new(
            Some(3000),
            1.0,
            lit_displays_from(vec!["card1-eDP-1".into(), "card1-HDMI-A-1".into()]),
        );
        assert_ne!(one, two);
        // Order of discovery doesn't matter.
        let reversed = Shown::new(
            Some(3000),
            1.0,
            lit_displays_from(vec!["card1-HDMI-A-1".into(), "card1-eDP-1".into()]),
        );
        assert_eq!(two, reversed);
    }

    #[test]
    fn unreadable_shown_records_are_unknown() {
        assert_eq!(parse_shown(""), None);
        // What the older `-applied` file holds.
        assert_eq!(parse_shown("3500"), None);
        assert_eq!(parse_shown("3500 920"), None);
        assert_eq!(parse_shown("3500 bright card1-eDP-1"), None);
        assert_eq!(parse_shown("3500 920 card1-eDP-1 extra"), None);
    }

    /// A quick logout and back in: the runtime directory, and the record in
    /// it, outlived the old session, but the new compositor started after it.
    #[test]
    fn a_record_from_before_the_compositor_started_is_stale() {
        let login = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let before = login - Duration::from_secs(21);
        let after = login + Duration::from_secs(5);
        assert!(predates(Some(before), Some(login)));
        assert!(!predates(Some(after), Some(login)));
        assert!(!predates(Some(login), Some(login)));
        // Nothing to compare against: trust the record, as before.
        assert!(!predates(Some(before), None));
        assert!(!predates(None, Some(login)));
    }

    #[test]
    fn a_trailing_newline_is_tolerated() {
        assert_eq!(parse_applied("off\n"), Some(None));
        assert_eq!(parse_applied(" 3500 \n"), Some(Some(3500)));
    }

    #[test]
    fn unreadable_records_are_unknown_not_off() {
        assert_eq!(parse_applied(""), None);
        assert_eq!(parse_applied("garbage"), None);
        assert_eq!(parse_applied("-1"), None);
    }
}
