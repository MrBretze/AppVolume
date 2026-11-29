//! Focused window on KDE Plasma (Wayland and X11).
//!
//! Wayland gives no client the active window. KWin can run scripts, so the plugin loads
//! `kwin-focus.js`, which calls a D-Bus method on every window activation. No one owns
//! that D-Bus name; `busctl monitor` (systemd, present on every Plasma system) shows the
//! calls with their arguments. Inside the OpenDeck Flatpak, both `busctl` commands run on
//! the host through `flatpak-spawn --host`, which the OpenDeck Flatpak allows.

use super::{Focused, set, set_available};

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

const SCRIPT: &str = include_str!("kwin-focus.js");
/// Name the script is loaded under in KWin (one per user session).
const SCRIPT_NAME: &str = "appvolume-focus";
const INTERFACE: &str = "com.mrbretzel.appvolume.Focus";
/// Time for `busctl monitor` to install its match before the script reports the current
/// window.
const MONITOR_SETUP: Duration = Duration::from_millis(500);
/// Wait before setting everything up again after KWin or `busctl` went away.
const RETRY: Duration = Duration::from_secs(10);
/// Longest monitor line read: a focus message is a few hundred bytes.
const MAX_LINE: u64 = 64 * 1024;
/// The script sends three names (window class, desktop file, resource name).
const MAX_NAMES: usize = 4;

type Callback = Arc<dyn Fn() + Send + Sync>;

pub fn start(on_change: Callback) {
	if !is_plasma() {
		log::info!("Focused mode needs KDE Plasma: the focused window is not tracked");
		return;
	}
	let spawned = std::thread::Builder::new()
		.name("focus".into())
		.spawn(move || {
			loop {
				match track(&on_change) {
					Ok(()) => log::info!("Focus tracking stopped; restarting"),
					Err(error) => log::warn!("Focus tracking: {error}"),
				}
				set_available(false);
				std::thread::sleep(RETRY);
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the focus thread: {error}");
	}
}

fn is_plasma() -> bool {
	std::env::var("XDG_CURRENT_DESKTOP")
		.is_ok_and(|desktops| desktops.split(':').any(|d| d.eq_ignore_ascii_case("KDE")))
}

/// `busctl --user …` on the host, from inside the Flatpak sandbox or not.
fn busctl(args: &[&str]) -> Command {
	let mut command = if Path::new("/.flatpak-info").exists() {
		let mut command = Command::new("flatpak-spawn");
		// --watch-bus: the host process ends with the plugin.
		command.args(["--host", "--watch-bus", "busctl"]);
		command
	} else {
		Command::new("busctl")
	};
	command.args(["--user", "--json=short"]).args(args);
	command.stdin(Stdio::null()).stderr(Stdio::null());
	// SAFETY: prctl is async-signal-safe. The child is killed when the thread that started
	// it ends, which for the monitor is the focus thread, so with the plugin: otherwise
	// `flatpak-spawn` (and through --watch-bus the host `busctl`) would outlive it.
	unsafe {
		command.pre_exec(|| {
			if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == 0 {
				Ok(())
			} else {
				Err(std::io::Error::last_os_error())
			}
		});
	}
	command
}

/// Run a `busctl call` and return its reply's arguments.
fn call(args: &[&str]) -> Result<Vec<Value>, String> {
	let output = busctl(&["call"])
		.args(args)
		.stdout(Stdio::piped())
		.output()
		.map_err(|e| format!("busctl: {e}"))?;
	if !output.status.success() {
		return Err(format!("busctl call {} failed", args.join(" ")));
	}
	let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
	Ok(reply["data"].as_array().cloned().unwrap_or_default())
}

/// The D-Bus unique name of KWin: only its calls are trusted.
fn kwin_owner() -> Result<String, String> {
	let reply = call(&[
		"org.freedesktop.DBus",
		"/org/freedesktop/DBus",
		"org.freedesktop.DBus",
		"GetNameOwner",
		"s",
		"org.kde.KWin",
	])?;
	reply
		.first()
		.and_then(Value::as_str)
		.map(str::to_owned)
		.ok_or_else(|| "KWin is not on the session bus".to_owned())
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

/// Kills the monitor when tracking stops.
struct Monitor(Child);

impl Drop for Monitor {
	fn drop(&mut self) {
		let _ = self.0.kill();
		let _ = self.0.wait();
	}
}

/// Set up the script and the monitor, then report focus changes until one of them stops.
fn track(on_change: &Callback) -> Result<(), String> {
	let script = script_path()?;
	let script = script.to_str().ok_or("plugin path is not UTF-8")?;
	let owner = kwin_owner()?;

	let mut monitor = Monitor(
		busctl(&[
			"monitor",
			&format!("--match=type='method_call',interface='{INTERFACE}',member='activated'"),
			// KWin restarting loses the script and changes its D-Bus name.
			"--match=type='signal',member='NameOwnerChanged',arg0='org.kde.KWin'",
		])
		.stdout(Stdio::piped())
		.spawn()
		.map_err(|e| format!("busctl monitor: {e}"))?,
	);
	let stdout = monitor.0.stdout.take().ok_or("no monitor output")?;
	std::thread::sleep(MONITOR_SETUP);

	let scripting = ["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting"];
	// A copy left by an earlier run of the plugin.
	let _ = call(&[&scripting[..], &["unloadScript", "s", SCRIPT_NAME]].concat());
	call(&[&scripting[..], &["loadScript", "ss", script, SCRIPT_NAME]].concat())?;
	call(&[&scripting[..], &["start"]].concat())?;
	log::info!("Tracking the focused window through KWin");
	set_available(true);

	let mut reader = BufReader::new(stdout);
	let mut line = String::new();
	loop {
		line.clear();
		let read = reader
			.by_ref()
			.take(MAX_LINE)
			.read_line(&mut line)
			.map_err(|e| format!("monitor: {e}"))?;
		if read == 0 {
			return Ok(());
		}
		match parse(&line, &owner) {
			Some(Message::Focus(focused)) => set(focused, on_change.as_ref()),
			Some(Message::KwinChanged) => {
				log::info!("KWin restarted: loading the focus script again");
				return Ok(());
			}
			None => {}
		}
	}
}

enum Message {
	Focus(Focused),
	/// `org.kde.KWin` changed owner: KWin restarted (or quit).
	KwinChanged,
}

/// A message from `busctl monitor --json=short`: a focus change if it really comes from
/// KWin, or a change of KWin's owner if it comes from the bus itself (which no client can
/// impersonate).
fn parse(line: &str, owner: &str) -> Option<Message> {
	let message: Value = serde_json::from_str(line).ok()?;
	if message["sender"] == "org.freedesktop.DBus"
		&& message["member"] == "NameOwnerChanged"
		&& message["payload"]["data"][0] == "org.kde.KWin"
	{
		return Some(Message::KwinChanged);
	}
	if message["sender"] != owner
		|| message["interface"] != INTERFACE
		|| message["member"] != "activated"
	{
		return None;
	}
	let data = message["payload"]["data"].as_array()?;
	let pid = data
		.first()
		.and_then(Value::as_u64)
		.and_then(|pid| u32::try_from(pid).ok())
		.filter(|&pid| pid > 0);
	let names = data
		.iter()
		.skip(1)
		.filter_map(Value::as_str)
		.filter(|name| !name.is_empty())
		.take(MAX_NAMES)
		.map(|name| name.chars().take(256).collect())
		.collect();
	Some(Message::Focus(Focused { pid, names }))
}

#[cfg(test)]
mod tests {
	use super::*;

	const LINE: &str = r#"{"type":"method_call","sender":":1.20","destination":"com.mrbretzel.appvolume.focus","path":"/focus","interface":"com.mrbretzel.appvolume.Focus","member":"activated","payload":{"type":"isss","data":[49822,"com.moonlight_stream.Moonlight","com.moonlight_stream.Moonlight",""]}}"#;

	#[test]
	fn parses_focus_messages_from_kwin_only() {
		let Some(Message::Focus(focused)) = parse(LINE, ":1.20") else {
			panic!("not a focus message");
		};
		assert_eq!(focused.pid, Some(49822));
		assert_eq!(
			focused.names,
			[
				"com.moonlight_stream.Moonlight",
				"com.moonlight_stream.Moonlight"
			]
		);
		// Another client calling the same method is ignored.
		assert!(parse(LINE, ":1.99").is_none());
		assert!(parse("not json", ":1.20").is_none());
		// KWin restarting, announced by the bus; a client cannot fake the bus's name.
		let restart = r#"{"type":"signal","sender":"org.freedesktop.DBus","member":"NameOwnerChanged","payload":{"type":"sss","data":["org.kde.KWin",":1.20",""]}}"#;
		assert!(matches!(
			parse(restart, ":1.20"),
			Some(Message::KwinChanged)
		));
		let fake = restart.replace("org.freedesktop.DBus\",\"member", ":1.99\",\"member");
		assert!(parse(&fake, ":1.20").is_none());
	}
}
