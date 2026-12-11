//! Windows on KDE Plasma (Wayland and X11).
//!
//! Wayland gives no client the other apps' windows. KWin runs scripts, so the plugin
//! loads `kwin-focus.js`, which calls a D-Bus method for each window (`window`, `closed`)
//! and each activation (`activated`). No one owns that D-Bus name: the plugin reads the
//! calls with a bus monitor (see [`super::bus`]), keeping only those KWin sent.

use super::bus::{Bus, Message, Monitor};
use super::{Window, set, set_available, store};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

const SCRIPT: &str = include_str!("kwin-focus.js");
/// Name the script is loaded under in KWin (one per user session).
const SCRIPT_NAME: &str = "appvolume-focus";
const INTERFACE: &str = "com.mrbretzel.appvolume.Focus";
/// Time for the monitor to install its rules before the script reports the windows.
const MONITOR_SETUP: Duration = Duration::from_millis(500);
/// Wait before setting everything up again after KWin or the monitor went away.
const RETRY: Duration = Duration::from_secs(10);
/// Longest window title, class or id kept.
const MAX_TEXT: usize = 256;

type Callback = Arc<dyn Fn() + Send + Sync>;

pub fn is_plasma() -> bool {
	std::env::var("XDG_CURRENT_DESKTOP")
		.is_ok_and(|desktops| desktops.split(':').any(|d| d.eq_ignore_ascii_case("KDE")))
}

pub fn start(on_change: Callback) {
	let spawned = std::thread::Builder::new()
		.name("kwin".into())
		.spawn(move || {
			loop {
				match Bus::find() {
					Some(bus) => match track(bus, &on_change) {
						Ok(()) => log::info!("Window tracking stopped; restarting"),
						Err(error) => log::warn!("Window tracking: {error}"),
					},
					None => {
						log::warn!(
							"Window tracking needs busctl or dbus-send and dbus-monitor on the \
							 host; Focused mode and window names are unavailable"
						);
						return;
					}
				}
				set_available(false);
				std::thread::sleep(RETRY);
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the window thread: {error}");
	}
}

/// Write the script where KWin can read it: next to the plugin binary, a path that is the
/// same inside and outside the Flatpak sandbox (under the home directory).
fn script_path() -> Result<PathBuf, String> {
	let exe = std::env::current_exe().map_err(|e| format!("plugin path: {e}"))?;
	let path = exe
		.parent()
		.ok_or("plugin folder unknown")?
		.join("kwin-focus.js");
	if std::fs::read_to_string(&path).ok().as_deref() != Some(SCRIPT) {
		std::fs::write(&path, SCRIPT).map_err(|e| format!("{}: {e}", path.display()))?;
	}
	Ok(path)
}

/// Load the script and report window events until KWin or the monitor stops.
fn track(bus: Bus, on_change: &Callback) -> Result<(), String> {
	let script = script_path()?;
	let script = script.to_str().ok_or("plugin path is not UTF-8")?;
	// Only KWin's calls are trusted.
	let kwin = bus
		.call(
			"org.freedesktop.DBus",
			"/org/freedesktop/DBus",
			"org.freedesktop.DBus",
			"GetNameOwner",
			&["org.kde.KWin"],
		)?
		.first()
		.and_then(Value::as_str)
		.map(str::to_owned)
		.ok_or("KWin is not on the session bus")?;

	let interface_rule = format!("type='method_call',interface='{INTERFACE}'");
	let mut monitor = bus.monitor(&[
		&interface_rule,
		// KWin restarting loses the script and changes its D-Bus name.
		"type='signal',member='NameOwnerChanged',arg0='org.kde.KWin'",
	])?;
	std::thread::sleep(MONITOR_SETUP);

	let scripting = |method: &str, args: &[&str]| {
		bus.call(
			"org.kde.KWin",
			"/Scripting",
			"org.kde.kwin.Scripting",
			method,
			args,
		)
	};
	// A copy left by an earlier run of the plugin.
	let _ = scripting("unloadScript", &[SCRIPT_NAME]);
	store::clear();
	scripting("loadScript", &[script, SCRIPT_NAME])?;
	scripting("start", &[])?;
	log::info!("Tracking windows through KWin ({bus:?})");
	set_available(true);
	read_events(&mut monitor, &kwin, on_change);
	Ok(())
}

fn read_events(monitor: &mut Monitor, kwin: &str, on_change: &Callback) {
	let arity = |member: &str| match member {
		"window" => 5,
		"NameOwnerChanged" => 3,
		_ => 1,
	};
	while let Some(message) = monitor.next(arity) {
		match Event::parse(&message, kwin) {
			Some(Event::Window {
				id,
				host_pid,
				window,
			}) => {
				// Read once per window: its process does not change.
				let process = store::process_of(&id).unwrap_or_else(|| store::process(host_pid));
				store::put(id, Window { process, ..window });
				on_change();
			}
			Some(Event::Closed(id)) => {
				store::remove(&id);
				on_change();
			}
			Some(Event::Activated(id)) => {
				if let Some(focused) = store::activate(&id) {
					set(focused, on_change.as_ref());
				}
			}
			Some(Event::KwinRestarted) => {
				log::info!("KWin restarted: loading the script again");
				return;
			}
			None => {}
		}
	}
}

#[derive(Debug, PartialEq)]
enum Event {
	/// A window opened or its title changed (its process is filled in afterwards).
	Window {
		id: String,
		host_pid: u32,
		window: Window,
	},
	Closed(String),
	Activated(String),
	/// `org.kde.KWin` changed owner: KWin restarted (or quit).
	KwinRestarted,
}

impl Event {
	/// A script call if it really comes from KWin, or KWin's change of owner if it comes
	/// from the bus itself (which no client can impersonate).
	fn parse(message: &Message, kwin: &str) -> Option<Self> {
		if message.sender == "org.freedesktop.DBus" && message.member == "NameOwnerChanged" {
			let name = message.args.first()?.as_str()?;
			return (name == "org.kde.KWin").then_some(Event::KwinRestarted);
		}
		if message.sender != kwin || message.interface != INTERFACE {
			return None;
		}
		let text = |i: usize| -> Option<String> {
			Some(
				message
					.args
					.get(i)?
					.as_str()?
					.chars()
					.take(MAX_TEXT)
					.collect(),
			)
		};
		match message.member.as_str() {
			"window" => Some(Event::Window {
				host_pid: message.args.first()?.as_u64()?.try_into().ok()?,
				id: text(1)?,
				window: Window {
					title: text(2)?,
					class: text(3)?,
					desktop: text(4)?,
					process: None,
				},
			}),
			"closed" => Some(Event::Closed(text(0)?)),
			"activated" => Some(Event::Activated(text(0)?)),
			_ => None,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn message(sender: &str, member: &str, args: Vec<Value>) -> Message {
		Message {
			sender: sender.into(),
			interface: INTERFACE.into(),
			member: member.into(),
			args,
		}
	}

	#[test]
	fn trusts_only_kwin_and_the_bus() {
		let window = message(
			":1.20",
			"window",
			vec![
				Value::from(20926),
				Value::from("{87789c25}"),
				Value::from("Minecraft* Forge 1.20.1"),
				Value::from("Minecraft* 1.20.1"),
				Value::from(""),
			],
		);
		let Some(Event::Window {
			host_pid,
			window: w,
			..
		}) = Event::parse(&window, ":1.20")
		else {
			panic!("not a window event");
		};
		assert_eq!(
			(host_pid, w.title.as_str()),
			(20926, "Minecraft* Forge 1.20.1")
		);
		// Another client calling the same method is ignored.
		assert!(Event::parse(&window, ":1.99").is_none());
		assert_eq!(
			Event::parse(
				&message(":1.20", "activated", vec![Value::from("{a}")]),
				":1.20"
			),
			Some(Event::Activated("{a}".into()))
		);
		// KWin restarting, announced by the bus.
		let mut restart = message(
			"org.freedesktop.DBus",
			"NameOwnerChanged",
			vec![
				Value::from("org.kde.KWin"),
				Value::from(":1.20"),
				Value::from(""),
			],
		);
		restart.interface = "org.freedesktop.DBus".into();
		assert_eq!(Event::parse(&restart, ":1.20"), Some(Event::KwinRestarted));
		restart.sender = ":1.99".into();
		assert_eq!(Event::parse(&restart, ":1.20"), None);
	}
}
