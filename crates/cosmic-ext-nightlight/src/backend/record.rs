// SPDX-License-Identifier: MPL-2.0

//! The shared record of what is on screen, so our processes don't repeat each
//! other's changes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use super::displays::lit_displays;
use super::host::in_flatpak;
use super::lock::locked;

/// A tint in Kelvin, or `None` for no tint.
pub type TintState = Option<u32>;

/// What was put on the screen, and on which displays.
///
/// The displays matter because one that lights up later can come up without the
/// tint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub(super) state: TintState,
    /// In thousandths. Always 1000 when the tint is off.
    pub(super) brightness: u32,
    /// The lit connectors, sorted and comma-separated, or [`NO_DISPLAYS`].
    ///
    /// [`NO_DISPLAYS`]: super::displays::NO_DISPLAYS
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

    pub(super) fn now(state: TintState, brightness: f32) -> Self {
        Shown::new(state, brightness, lit_displays())
    }
}

/// Path of a file our processes share in the session's runtime directory.
pub(super) fn runtime_file(name: impl AsRef<Path>) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(name))
}

/// When the file at `path` was last written, or `None` if that can't be told.
pub(super) fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// The record itself. The older `-applied` file has a different format, and
/// processes from before an upgrade may still read it.
fn applied_state_path() -> Option<PathBuf> {
    runtime_file("cosmic-nightlight-shown")
}

/// What is on screen, or `None` if we don't know and should apply.
pub fn applied() -> Option<Shown> {
    // Our own memory can be stale too. The daemon outlives a quick logout.
    if record_is_stale() {
        return None;
    }
    recorded_on_disk().or_else(|| locked(&ASSUMED).clone())
}

/// Records what is now on screen.
pub(super) fn record_applied(shown: &Shown) {
    *locked(&ASSUMED) = Some(shown.clone());

    let Some(path) = applied_state_path() else {
        return;
    };
    if let Err(err) = std::fs::write(&path, format_shown(shown)) {
        eprintln!("backend: failed to record the applied tint in {path:?}: {err}");
        // The file still says the old thing, so stop reading it. Otherwise every
        // tick would try to correct a screen that is already right.
        RECORD_UNUSABLE.store(true, Ordering::Relaxed);
    }
}

/// How far the wall clock must run ahead of the monotonic clock to count as a
/// suspend. Clock corrections are smaller than this.
const SUSPEND_SKEW: Duration = Duration::from_secs(30);

/// Forgets the record after a resume from suspend, which clears the tint.
///
/// The monotonic clock stops during a suspend and the wall clock doesn't, so a
/// gap between them gives it away. Callers must hold the apply lock.
pub(super) fn discard_record_if_resumed() {
    let now_monotonic = Instant::now();
    let now_wall = SystemTime::now();

    let previous = locked(&LAST_RECONCILE).replace((now_monotonic, now_wall));

    let Some((then_monotonic, then_wall)) = previous else {
        return;
    };

    let monotonic = now_monotonic.duration_since(then_monotonic);
    let wall = now_wall.duration_since(then_wall).unwrap_or(monotonic);
    if wall.saturating_sub(monotonic) < SUSPEND_SKEW {
        return;
    }

    // About when we resumed. If the record is newer than that, another of our
    // processes noticed first and has already applied.
    let resumed_at = now_wall - monotonic;
    if record_modified().is_some_and(|written| written >= resumed_at) {
        return;
    }

    println!("cosmic-ext-nightlight: resumed from suspend; re-applying the tint");
    forget_applied();
}

/// Both clocks at this process's last reconcile.
static LAST_RECONCILE: Mutex<Option<(Instant, SystemTime)>> = Mutex::new(None);

/// Whether the record is from before the compositor started, or from before the
/// settings were carried over (see [`distrust_older_record`]).
///
/// The runtime directory can outlive a logout, but the tint may not.
fn record_is_stale() -> bool {
    if RECORD_UNUSABLE.load(Ordering::Relaxed) {
        return false;
    }
    let written = record_modified();
    let imported = import_marker_path().and_then(|path| modified(&path));
    predates(written, compositor_started()) || predates(written, imported)
}

/// Marks records written before now as not to be trusted. Called after the
/// settings are carried over from before 0.7.0.
///
/// Version 0.6 recorded a tint even if the compositor had cleared it. The record
/// isn't deleted, because a 0.6 daemon still running would then apply it again.
/// The flatpak can't see the old record, so there is nothing to mark.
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

/// Its mtime is when the settings were carried over.
fn import_marker_path() -> Option<PathBuf> {
    runtime_file("cosmic-nightlight-imported")
}

/// Whether `record` is known to be older than `event`.
fn predates(record: Option<SystemTime>, event: Option<SystemTime>) -> bool {
    matches!((record, event), (Some(record), Some(event)) if record < event)
}

/// The compositor creates its Wayland socket when it starts.
fn compositor_started() -> Option<SystemTime> {
    let display = std::env::var_os("WAYLAND_DISPLAY")?;
    // It may be an absolute path.
    let socket = match PathBuf::from(&display) {
        path if path.is_absolute() => path,
        name => runtime_file(name)?,
    };
    modified(&socket)
}

pub(super) fn record_modified() -> Option<SystemTime> {
    modified(&applied_state_path()?)
}

fn forget_applied() {
    *locked(&ASSUMED) = None;
    if let Some(path) = applied_state_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// This process's own copy, for when the file can't be used.
///
/// Starts out unknown. A tint from the last session can still be showing.
static ASSUMED: Mutex<Option<Shown>> = Mutex::new(None);

pub(super) fn recorded_on_disk() -> Option<Shown> {
    if RECORD_UNUSABLE.load(Ordering::Relaxed) {
        return None;
    }
    let text = std::fs::read_to_string(applied_state_path()?).ok()?;
    parse_shown(&text)
}

/// Set when the record can't be written. See [`record_applied`].
static RECORD_UNUSABLE: AtomicBool = AtomicBool::new(false);

/// Returns `None` for an unreadable record, which must not be taken for "off".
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

/// `<state> <brightness> <displays>`
fn format_shown(shown: &Shown) -> String {
    format!(
        "{} {} {}",
        format_applied(shown.state),
        shown.brightness,
        shown.displays
    )
}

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

    #[test]
    fn brightness_compares_at_the_helpers_precision() {
        assert_eq!(shown(Some(3000), 0.5101), shown(Some(3000), 0.51));
        assert_ne!(shown(Some(3000), 0.52), shown(Some(3000), 0.51));
        assert_eq!(shown(None, 0.3), shown(None, 1.0));
    }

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
        // Order doesn't matter.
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

    /// The runtime directory survived a quick logout and login.
    #[test]
    fn a_record_from_before_the_compositor_started_is_stale() {
        let login = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let before = login - Duration::from_secs(21);
        let after = login + Duration::from_secs(5);
        assert!(predates(Some(before), Some(login)));
        assert!(!predates(Some(after), Some(login)));
        assert!(!predates(Some(login), Some(login)));
        // Nothing to compare against, so trust the record.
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
