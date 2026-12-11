//! The application in the foreground, for dials in Focused mode
//! ([`crate::action::DialMode::Focused`]).
//!
//! - Linux: KDE Plasma only. A small KWin script reports each window activation over
//!   D-Bus (see `kwin.rs`). Other desktops have no API for the active window under Wayland.
//! - Windows: the foreground window, polled.
//! - macOS: not tracked (the dials control output devices there).
//!
//! The same sources tell which window an app's audio comes from ([`window_of`]): its
//! title and icon name the app on the dial.

use crate::audio::{AppStream, SYSTEM_KEY, is_device_key};

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

#[cfg(target_os = "linux")]
mod kwin;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

/// The focused window's process and the names it reports (Linux: window class and
/// desktop file; Windows: executable name).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Focused {
	/// The window's process id as the process sees it (inside its sandbox for a Flatpak
	/// app, like audio streams report it).
	pub pid: Option<u32>,
	/// Flatpak app id of that process: process ids inside two sandboxes can be equal.
	pub app_id: Option<String>,
	pub names: Vec<String>,
}

/// An app's window, whose title and icon name the app on the dial.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
	pub title: String,
	/// Desktop file id (Linux), which names the window's icon.
	pub desktop: String,
	/// Window class (X11 `WM_CLASS`, Wayland app id).
	pub class: String,
	/// Flatpak app id of the window's process.
	pub app_id: Option<String>,
	/// The window's process id, as that process sees it: inside its sandbox for a Flatpak
	/// app, like the process ids audio streams report.
	pub pid: u32,
}

/// What ties an audio stream to its window.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub struct WindowQuery<'a> {
	/// Flatpak app id of the stream's process (Linux).
	#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
	pub app_id: Option<&'a str>,
	/// Process ids the stream reports.
	pub pids: &'a [u32],
	/// Names it reports (executable…), for apps outside Flatpak whose audio comes from
	/// another process than their window.
	pub names: &'a [String],
}

/// The window an app's audio comes from: one of its processes' windows, else (Linux) a
/// window of the same Flatpak app or whose class or desktop file is one of its names. The
/// most recently active or changed one wins. (macOS dials control devices: no windows.)
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn window_of(query: &WindowQuery) -> Option<Window> {
	#[cfg(target_os = "linux")]
	return kwin::window_of(query);
	#[cfg(target_os = "windows")]
	return windows::window_of(query);
	#[cfg(not(any(target_os = "linux", target_os = "windows")))]
	{
		let _ = query;
		None
	}
}

static CURRENT: RwLock<Option<Focused>> = RwLock::new(None);
static AVAILABLE: AtomicBool = AtomicBool::new(false);

/// The foreground window is being tracked on this system.
pub fn available() -> bool {
	AVAILABLE.load(Ordering::Relaxed)
}

/// The window in the foreground, if known.
pub fn current() -> Option<Focused> {
	CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn set_available(available: bool) {
	AVAILABLE.store(available, Ordering::Relaxed);
}

/// Record a newly focused window; `on_change` runs when it differs from the last one.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn set(focused: Focused, on_change: &(dyn Fn() + Send + Sync)) {
	{
		let mut current = CURRENT.write().unwrap_or_else(|e| e.into_inner());
		if current.as_ref() == Some(&focused) {
			return;
		}
		log::debug!("Focused window: {focused:?}");
		*current = Some(focused);
	}
	on_change();
}

/// Start tracking the foreground window. `on_change` runs (on another thread) whenever it
/// changes.
pub fn start(on_change: Arc<dyn Fn() + Send + Sync>) {
	#[cfg(target_os = "linux")]
	kwin::start(on_change);
	#[cfg(target_os = "windows")]
	windows::start(on_change);
	#[cfg(not(any(target_os = "linux", target_os = "windows")))]
	drop(on_change);
}

/// Ways a name may be written: lowercase letters and digits only ("Google-chrome" and
/// "Google Chrome" match), and for reverse-DNS ids also their last part
/// ("org.mozilla.firefox" matches "firefox").
fn forms(name: &str) -> Vec<String> {
	let compact = |s: &str| -> String {
		s.chars()
			.filter(|c| c.is_alphanumeric())
			.flat_map(char::to_lowercase)
			.collect()
	};
	let mut forms = vec![compact(name)];
	if let Some((_, last)) = name.rsplit_once('.')
		&& name.matches('.').count() >= 2
	{
		forms.push(compact(last));
	}
	// Short forms ("tv", "go") would match unrelated apps.
	forms.retain(|f| f.chars().count() >= 3);
	forms
}

/// The focused window belongs to `app`: same process, or a name in common.
pub fn matches(app: &AppStream, focused: &Focused) -> bool {
	if app.key == SYSTEM_KEY || is_device_key(&app.key) {
		return false;
	}
	let same_sandbox = focused.app_id.as_ref().is_none_or(|id| {
		app.reported
			.iter()
			.any(|name| name.eq_ignore_ascii_case(id))
	});
	if same_sandbox && focused.pid.is_some_and(|pid| app.pids.contains(&pid)) {
		return true;
	}
	// The name shown counts too: the one `app-names.json` or a desktop file gives.
	let app_forms: HashSet<String> = [&app.key, &app.name]
		.into_iter()
		.chain(&app.reported)
		.flat_map(|name| forms(name))
		.collect();
	focused
		.names
		.iter()
		.flat_map(|name| forms(name).into_iter().chain(first_word(name)))
		.any(|form| app_forms.contains(&form))
}

/// The first word of a window class that holds a title ("Factorio 1.1.110" →
/// "factorio"), when there is more after it.
fn first_word(name: &str) -> Option<String> {
	let word: String = name
		.chars()
		.take_while(|c| c.is_alphanumeric())
		.flat_map(char::to_lowercase)
		.collect();
	(word.chars().count() >= 4 && word.len() < name.len()).then_some(word)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::audio::IconHint;

	fn app(key: &str, reported: &[&str], pids: &[u32]) -> AppStream {
		AppStream {
			key: key.into(),
			name: key.into(),
			icon: IconHint::default(),
			volume: 1.0,
			muted: false,
			output_id: None,
			reported: reported.iter().map(|s| (*s).to_owned()).collect(),
			pids: pids.to_vec(),
		}
	}

	fn focused(pid: Option<u32>, names: &[&str]) -> Focused {
		Focused {
			pid,
			app_id: None,
			names: names.iter().map(|s| (*s).to_owned()).collect(),
		}
	}

	#[test]
	fn matches_windows_to_apps() {
		let moonlight = app(
			"moonlight",
			&["com.moonlight_stream.Moonlight", "moonlight", "Moonlight"],
			&[2],
		);
		let chrome = app("chrome", &["chrome", "Google Chrome"], &[4100]);
		let firefox = app("firefox", &["firefox", "Firefox"], &[3000]);

		// Flatpak app: its desktop file is the app id the audio stream reports.
		let window = focused(Some(49822), &["com.moonlight_stream.Moonlight"]);
		assert!(matches(&moonlight, &window));
		assert!(!matches(&firefox, &window));
		// Window class written differently from the stream's application name.
		assert!(matches(&chrome, &focused(None, &["Google-chrome"])));
		// Reverse-DNS desktop file of a native app.
		assert!(matches(&firefox, &focused(None, &["org.mozilla.firefox"])));
		// A game whose window class is its title, under the name the app is shown with.
		let mut game = app("java", &["java"], &[2]);
		game.name = "Minecraft".into();
		assert!(matches(
			&game,
			&focused(Some(14431), &["Minecraft* 1.20.1"])
		));
		assert!(!matches(&firefox, &focused(None, &["Minecraft* 1.20.1"])));
		// The same process id inside another Flatpak sandbox is another app.
		let zen = app("zen", &["app.zen_browser.zen", "zen"], &[2]);
		let musify = Focused {
			pid: Some(2),
			app_id: Some("com.gokadzev.musify".into()),
			names: Vec::new(),
		};
		assert!(!matches(&zen, &musify));
		let zen_window = Focused {
			app_id: Some("app.zen_browser.zen".into()),
			..musify
		};
		assert!(matches(&zen, &zen_window));
		// Same process.
		assert!(matches(&firefox, &focused(Some(3000), &["something-else"])));
		// System sounds never follow the focus.
		let system = app(SYSTEM_KEY, &["plasmashell"], &[]);
		assert!(!matches(&system, &focused(None, &["plasmashell"])));
	}

	#[test]
	fn short_names_do_not_match() {
		let tv = app("tv", &["tv"], &[]);
		assert!(!matches(&tv, &focused(None, &["org.example.tv"])));
	}
}
