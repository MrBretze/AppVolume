//! Focused window on KDE Plasma (Wayland and X11).
//!
//! Wayland gives no client the active window. KWin can run scripts, so the plugin loads
//! `kwin-focus.js`, which calls a D-Bus method on every window activation. No one owns
//! that D-Bus name; `busctl monitor` (systemd, present on every Plasma system) shows the
//! calls with their arguments. Inside the OpenDeck Flatpak, both `busctl` commands run on
//! the host through `flatpak-spawn --host`, which the OpenDeck Flatpak allows.

use super::{Focused, Window, WindowQuery, set, set_available};

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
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
/// Longest window title kept.
const MAX_TITLE: usize = 256;
/// Most windows kept (the script reports closed ones, this only bounds a misbehaving one).
const MAX_WINDOWS: usize = 512;

/// An open window and when it last became active or changed.
struct Tracked {
	window: Window,
	host_pid: u32,
	seq: u64,
}

/// The open windows, by KWin's id.
static WINDOWS: Mutex<Option<HashMap<String, Tracked>>> = Mutex::new(None);
static SEQ: AtomicU64 = AtomicU64::new(0);

/// See [`super::window_of`].
pub fn window_of(query: &WindowQuery) -> Option<Window> {
	let windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
	let windows = windows.as_ref()?;
	let same_app = |w: &Window| w.app_id.as_deref() == query.app_id;
	let own_process = |t: &&Tracked| same_app(&t.window) && query.pids.contains(&t.window.pid);
	let named = |t: &&Tracked| {
		same_app(&t.window)
			&& (query.app_id.is_some()
				|| query.names.iter().any(|name| {
					[&t.window.class, &t.window.desktop]
						.iter()
						.any(|n| !n.is_empty() && n.eq_ignore_ascii_case(name))
				}))
	};
	let latest = |filter: &dyn Fn(&&Tracked) -> bool| {
		windows
			.values()
			.filter(|t| !t.window.title.is_empty())
			.filter(filter)
			.max_by_key(|t| t.seq)
			.map(|t| t.window.clone())
	};
	latest(&own_process).or_else(|| latest(&named))
}

/// The Flatpak app id of a host process and its process id inside its sandbox, from
/// `/proc/<pid>/status` (`NSpid`) and `/proc/<pid>/cgroup` (`app-flatpak-<id>-<n>.scope`).
fn resolve(host_pid: u32) -> (Option<String>, u32) {
	let status = format!("/proc/{host_pid}/status");
	let cgroup = format!("/proc/{host_pid}/cgroup");
	let text = if crate::host::sandboxed() {
		crate::host::output(&["cat", "--", &status, &cgroup], 64 * 1024)
			.map(|out| String::from_utf8_lossy(&out).into_owned())
	} else {
		std::fs::read_to_string(&status)
			.ok()
			.map(|s| s + &std::fs::read_to_string(&cgroup).unwrap_or_default())
	};
	parse_proc(&text.unwrap_or_default(), host_pid)
}

fn parse_proc(text: &str, host_pid: u32) -> (Option<String>, u32) {
	let inner_pid = text
		.lines()
		.find_map(|l| l.strip_prefix("NSpid:"))
		.and_then(|pids| pids.split_whitespace().last()?.parse().ok())
		.unwrap_or(host_pid);
	let app_id = text.lines().find_map(|line| {
		let scope = line.rsplit('/').next()?.strip_suffix(".scope")?;
		let rest = scope.strip_prefix("app-flatpak-")?;
		let (id, instance) = rest.rsplit_once('-')?;
		instance
			.chars()
			.all(|c| c.is_ascii_digit())
			.then(|| id.to_owned())
	});
	(app_id, inner_pid)
}

fn update_windows(f: impl FnOnce(&mut HashMap<String, Tracked>)) {
	let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
	f(windows.get_or_insert_with(HashMap::new));
}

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
	let mut command = crate::host::command(&["busctl", "--user", "--json=short"]);
	command.args(args);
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
			&format!("--match=type='method_call',interface='{INTERFACE}'"),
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
	// The script lists the open windows again.
	update_windows(HashMap::clear);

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
			Some(Message::Focus(mut focused)) => {
				if let Some(pid) = focused.pid {
					let seq = SEQ.fetch_add(1, Ordering::Relaxed);
					let mut sandbox = None;
					update_windows(|windows| {
						for tracked in windows.values_mut().filter(|t| t.host_pid == pid) {
							tracked.seq = seq;
							sandbox = Some((tracked.window.app_id.clone(), tracked.window.pid));
						}
					});
					// The process id as the audio streams of a Flatpak app report it.
					let (app_id, inner) = sandbox.unwrap_or_else(|| resolve(pid));
					focused.app_id = app_id;
					focused.pid = Some(inner);
				}
				set(focused, on_change.as_ref());
			}
			Some(Message::Window {
				id,
				host_pid,
				title,
				class,
				desktop,
			}) => {
				// Resolved once per window: the process does not change.
				let known = WINDOWS
					.lock()
					.unwrap_or_else(|e| e.into_inner())
					.as_ref()
					.and_then(|w| w.get(&id))
					.map(|t| (t.window.app_id.clone(), t.window.pid));
				let (app_id, pid) = known.unwrap_or_else(|| resolve(host_pid));
				let window = Window {
					title,
					desktop,
					class,
					app_id,
					pid,
				};
				let seq = SEQ.fetch_add(1, Ordering::Relaxed);
				update_windows(|windows| {
					if windows.len() >= MAX_WINDOWS && !windows.contains_key(&id) {
						windows.clear();
					}
					windows.insert(
						id,
						Tracked {
							window,
							host_pid,
							seq,
						},
					);
				});
				on_change();
			}
			Some(Message::Closed(id)) => {
				update_windows(|windows| {
					windows.remove(&id);
				});
				on_change();
			}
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
	/// A window opened or its title changed.
	Window {
		id: String,
		host_pid: u32,
		title: String,
		class: String,
		desktop: String,
	},
	Closed(String),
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
	if message["sender"] != owner || message["interface"] != INTERFACE {
		return None;
	}
	let data = message["payload"]["data"].as_array()?;
	let text = |i: usize, max: usize| -> Option<String> {
		Some(data.get(i)?.as_str()?.chars().take(max).collect())
	};
	match message["member"].as_str()? {
		"activated" => {}
		"window" => {
			let host_pid = data.first()?.as_u64().and_then(|p| u32::try_from(p).ok())?;
			return Some(Message::Window {
				host_pid,
				id: text(1, 64)?,
				title: text(2, MAX_TITLE)?,
				class: text(3, MAX_TITLE)?,
				desktop: text(4, MAX_TITLE)?,
			});
		}
		"closed" => return Some(Message::Closed(text(0, 64)?)),
		_ => return None,
	}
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
	Some(Message::Focus(Focused {
		pid,
		app_id: None,
		names,
	}))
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

		let window = r#"{"type":"method_call","sender":":1.20","interface":"com.mrbretzel.appvolume.Focus","member":"window","payload":{"type":"issss","data":[20926,"{87789c25}","Minecraft* Forge 1.20.1","Minecraft* 1.20.1",""]}}"#;
		let Some(Message::Window {
			host_pid, title, ..
		}) = parse(window, ":1.20")
		else {
			panic!("not a window message");
		};
		assert_eq!(
			(host_pid, title.as_str()),
			(20926, "Minecraft* Forge 1.20.1")
		);
	}

	#[test]
	fn reads_the_sandbox_of_a_process() {
		let text = "Name:\tjava\nNSpid:\t20926\t557\n0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.prismlauncher.PrismLauncher-760974034.scope\n";
		assert_eq!(
			parse_proc(text, 20926),
			(Some("org.prismlauncher.PrismLauncher".into()), 557)
		);
		// Outside Flatpak.
		let native = "NSpid:\t23141\n0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-code-15984.scope\n";
		assert_eq!(parse_proc(native, 23141), (None, 23141));
	}
}
