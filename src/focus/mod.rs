//! Windows: which one is in the foreground (for dials in Focused mode,
//! [`crate::action::DialMode::Focused`]), and which one an app's audio comes from
//! ([`window_of`]), whose title and icon name the app on the dial.
//!
//! - Linux, KDE Plasma (Wayland or X11): a KWin script reports the windows over D-Bus
//!   (`kwin.rs`).
//! - Linux, Sway and Hyprland: their own window lists (`compositor.rs`).
//! - Linux, other desktops in an X11 session (XFCE, MATE, Cinnamon, LXQt, i3…): the X
//!   server's window manager hints (`x11.rs`).
//! - Linux, other Wayland desktops (GNOME…): Wayland gives no app the other apps' windows,
//!   so nothing is tracked there.
//! - Windows: the foreground window and title changes, reported by the system
//!   (`SetWinEventHook`), and the apps' top-level windows.
//! - macOS: not tracked (the dials control audio devices there).

use crate::audio::{AppStream, SYSTEM_KEY, is_device_key};

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

#[cfg(target_os = "linux")]
mod bus;
#[cfg(target_os = "linux")]
mod compositor;
#[cfg(target_os = "linux")]
mod kwin;
#[cfg(target_os = "linux")]
mod store;
#[cfg(target_os = "windows")]
pub(crate) mod windows;
#[cfg(target_os = "linux")]
mod x11;

/// A process, as audio streams report it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
	/// The Flatpak app it belongs to.
	pub app_id: Option<String>,
	/// Its process id as it sees itself: inside its sandbox for a Flatpak app, where two
	/// apps can have the same one.
	pub pid: u32,
}

/// An app's window.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
	pub title: String,
	/// Desktop file id (Linux), which names the window's icon.
	pub desktop: String,
	/// Window class (X11 `WM_CLASS`, Wayland app id).
	pub class: String,
	/// Its process, when known.
	pub process: Option<Process>,
}

/// The window in the foreground: its process and the names it goes by (Linux: window class
/// and desktop file; Windows: executable name).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Focused {
	pub process: Option<Process>,
	pub names: Vec<String>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Focused {
	fn of(window: &Window) -> Self {
		Self {
			process: window.process.clone(),
			names: [&window.class, &window.desktop]
				.into_iter()
				.filter(|name| !name.is_empty())
				.cloned()
				.collect(),
		}
	}
}

/// What ties an audio stream to its window.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub struct WindowQuery<'a> {
	/// Flatpak app id of the stream's process (Linux).
	pub app_id: Option<&'a str>,
	/// Process ids the stream reports.
	pub pids: &'a [u32],
	/// Names the app goes by (executable, name…), for apps outside Flatpak whose audio
	/// comes from another process than their window (browsers).
	pub names: &'a [String],
}

/// The window an app's audio comes from. The most recently active or changed of the best
/// matches wins (see [`window_rank`]). The Windows backend reads its windows once for all
/// sessions instead ([`windows::WindowList`]).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn window_of(query: &WindowQuery) -> Option<Window> {
	#[cfg(target_os = "linux")]
	return store::find(query);
	#[cfg(target_os = "windows")]
	return windows::WindowList::current().window_of(query);
	#[cfg(not(any(target_os = "linux", target_os = "windows")))]
	{
		let _ = query;
		None
	}
}

/// How well `window` matches the app of `query`, best first: 3, one of its processes'
/// windows; 2, a window of the same Flatpak app; 1, a window whose class or desktop file
/// is one of its names. `None`: not its window.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn window_rank(window: &Window, query: &WindowQuery) -> Option<u8> {
	if let Some(process) = &window.process {
		let same_app = process.app_id.as_deref() == query.app_id;
		if same_app && query.pids.contains(&process.pid) {
			return Some(3);
		}
		if same_app && query.app_id.is_some() {
			return Some(2);
		}
		if process.app_id.is_some() && query.app_id.is_some() {
			// Two different Flatpak apps.
			return None;
		}
	}
	let names: HashSet<String> = query.names.iter().flat_map(|n| forms(n)).collect();
	[&window.class, &window.desktop]
		.into_iter()
		.flat_map(|name| forms(name))
		.any(|form| names.contains(&form))
		.then_some(1)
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

/// Start tracking windows. `on_change` runs (on another thread) whenever the foreground
/// window or a window title changes.
pub fn start(on_change: Arc<dyn Fn() + Send + Sync>) {
	#[cfg(target_os = "linux")]
	{
		if kwin::is_plasma() {
			kwin::start(on_change);
		} else if let Some(compositor) = compositor::Compositor::detect() {
			compositor::start(compositor, on_change);
		} else if x11::is_x11_session() {
			x11::start(on_change);
		} else {
			log::info!(
				"Windows are not tracked on this desktop (a Wayland desktop other than \
				 KDE Plasma, Sway or Hyprland): Focused mode and window names are unavailable"
			);
		}
	}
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

/// The focused window belongs to `app`: one of its processes, the same Flatpak app, or a
/// name in common.
pub fn matches(app: &AppStream, focused: &Focused) -> bool {
	if app.key == SYSTEM_KEY || is_device_key(&app.key) {
		return false;
	}
	if let Some(process) = &focused.process {
		let same_app = process.app_id == app.app_id;
		if same_app && (process.app_id.is_some() || app.pids.contains(&process.pid)) {
			return true;
		}
		if process.app_id.is_some() && app.app_id.is_some() {
			// Two different Flatpak apps.
			return false;
		}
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

	fn app(key: &str, app_id: Option<&str>, reported: &[&str], pids: &[u32]) -> AppStream {
		AppStream {
			key: key.into(),
			name: key.into(),
			icon: IconHint::default(),
			volume: 1.0,
			muted: false,
			output_id: None,
			reported: reported.iter().map(|s| (*s).to_owned()).collect(),
			pids: pids.to_vec(),
			app_id: app_id.map(str::to_owned),
		}
	}

	fn focused(process: Option<(Option<&str>, u32)>, names: &[&str]) -> Focused {
		Focused {
			process: process.map(|(app_id, pid)| Process {
				app_id: app_id.map(str::to_owned),
				pid,
			}),
			names: names.iter().map(|s| (*s).to_owned()).collect(),
		}
	}

	#[test]
	fn matches_windows_to_apps() {
		let moonlight = app(
			"moonlight",
			Some("com.moonlight_stream.Moonlight"),
			&["com.moonlight_stream.Moonlight", "moonlight"],
			&[2],
		);
		let chrome = app("chrome", None, &["chrome", "Google Chrome"], &[4100]);
		let firefox = app("firefox", None, &["firefox", "Firefox"], &[3000]);

		// A Flatpak app's window, whatever process its audio comes from.
		let window = focused(Some((Some("com.moonlight_stream.Moonlight"), 7)), &[]);
		assert!(matches(&moonlight, &window));
		assert!(!matches(&firefox, &window));
		// Window class written differently from the stream's application name.
		assert!(matches(&chrome, &focused(None, &["Google-chrome"])));
		// Reverse-DNS desktop file of a native app.
		assert!(matches(&firefox, &focused(None, &["org.mozilla.firefox"])));
		// A game whose window class is its title, under the name the app is shown with.
		let mut game = app("java", None, &["java"], &[20926]);
		game.name = "Minecraft".into();
		assert!(matches(&game, &focused(None, &["Minecraft* 1.20.1"])));
		assert!(!matches(&firefox, &focused(None, &["Minecraft* 1.20.1"])));
		// The same process id inside another Flatpak sandbox is another app.
		let zen = app("zen", Some("app.zen_browser.zen"), &["zen"], &[2]);
		assert!(!matches(
			&zen,
			&focused(Some((Some("com.gokadzev.musify"), 2)), &[])
		));
		assert!(matches(
			&zen,
			&focused(Some((Some("app.zen_browser.zen"), 2)), &[])
		));
		// Same process outside Flatpak.
		assert!(matches(&firefox, &focused(Some((None, 3000)), &["other"])));
		// System sounds never follow the focus.
		let system = app(SYSTEM_KEY, None, &["plasmashell"], &[]);
		assert!(!matches(&system, &focused(None, &["plasmashell"])));
	}

	#[test]
	fn short_names_do_not_match() {
		let tv = app("tv", None, &["tv"], &[]);
		assert!(!matches(&tv, &focused(None, &["org.example.tv"])));
	}

	#[test]
	fn ranks_windows() {
		let window = |app_id: Option<&str>, pid, class: &str| Window {
			title: "t".into(),
			desktop: String::new(),
			class: class.into(),
			process: Some(Process {
				app_id: app_id.map(str::to_owned),
				pid,
			}),
		};
		let names = ["java".to_owned()];
		let query = WindowQuery {
			app_id: Some("org.prismlauncher.PrismLauncher"),
			pids: &[557],
			names: &names,
		};
		let prism = Some("org.prismlauncher.PrismLauncher");
		assert_eq!(
			window_rank(&window(prism, 557, "Minecraft* 1.20.1"), &query),
			Some(3)
		);
		assert_eq!(
			window_rank(&window(prism, 2, "org.prismlauncher.PrismLauncher"), &query),
			Some(2)
		);
		assert_eq!(
			window_rank(&window(Some("app.zen_browser.zen"), 557, "java"), &query),
			None
		);
		// A native window named like the app.
		let native = WindowQuery {
			app_id: None,
			pids: &[4100],
			names: &["Google Chrome".to_owned()],
		};
		assert_eq!(
			window_rank(&window(None, 4000, "Google-chrome"), &native),
			Some(1)
		);
		assert_eq!(window_rank(&window(None, 4100, "x"), &native), Some(3));
	}
}
