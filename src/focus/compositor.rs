//! Windows on Wayland compositors that list them to their user: Sway (and i3-compatible
//! ones) through `swaymsg`, Hyprland through `hyprctl`. Both tools come with their
//! compositor; the plugin runs them on the host every [`POLL`] and keeps what changed.

use super::{Window, set, set_available, store};

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

/// How often the windows are read.
const POLL: Duration = Duration::from_millis(1000);
/// Largest answer read (a window tree).
const MAX_ANSWER: u64 = 8 * 1024 * 1024;
/// Longest title or class kept.
const MAX_TEXT: usize = 256;

type Callback = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub enum Compositor {
	Sway,
	Hyprland,
}

/// A window as the compositor lists it.
#[derive(Debug, PartialEq)]
struct Listed {
	id: String,
	/// Its process id, as the host sees it.
	host_pid: u32,
	title: String,
	class: String,
	focused: bool,
}

impl Compositor {
	/// The compositor of this session, from the variables it sets.
	pub fn detect() -> Option<Self> {
		if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
			Some(Compositor::Hyprland)
		} else if std::env::var_os("SWAYSOCK").is_some() {
			Some(Compositor::Sway)
		} else {
			None
		}
	}

	/// The command that lists the windows, and the variables it needs.
	fn command(self) -> (&'static [&'static str], &'static [&'static str]) {
		match self {
			Compositor::Sway => (&["swaymsg", "-r", "-t", "get_tree"], &["SWAYSOCK"]),
			Compositor::Hyprland => (
				&["hyprctl", "-j", "clients"],
				&["HYPRLAND_INSTANCE_SIGNATURE"],
			),
		}
	}

	fn list(self) -> Option<Vec<Listed>> {
		let (args, vars) = self.command();
		let out = crate::host::output_with_env(args, vars, MAX_ANSWER)?;
		let json: Value = serde_json::from_slice(&out).ok()?;
		Some(match self {
			Compositor::Sway => sway_windows(&json),
			Compositor::Hyprland => hyprland_windows(&json),
		})
	}
}

pub fn start(compositor: Compositor, on_change: Callback) {
	let spawned = std::thread::Builder::new()
		.name("compositor".into())
		.spawn(move || {
			store::clear();
			let mut known: HashSet<String> = HashSet::new();
			let mut available = false;
			loop {
				match compositor.list() {
					Some(windows) => {
						if !available {
							log::info!("Tracking windows through {compositor:?}");
							set_available(true);
							available = true;
						}
						if sync(&windows, &mut known) {
							on_change();
						}
						if let Some(active) = windows.iter().find(|w| w.focused)
							&& let Some(focused) = store::activate(&active.id)
						{
							set(focused, on_change.as_ref());
						}
					}
					None if available => {
						log::warn!("{compositor:?} no longer lists its windows");
						set_available(false);
						available = false;
					}
					None => {}
				}
				std::thread::sleep(POLL);
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the window thread: {error}");
	}
}

/// Store new and changed windows, forget closed ones. Returns whether anything changed.
fn sync(windows: &[Listed], known: &mut HashSet<String>) -> bool {
	let mut changed = false;
	for listed in windows {
		let stored = store::window(&listed.id);
		if stored
			.as_ref()
			.is_some_and(|w| w.title == listed.title && w.class == listed.class)
		{
			continue;
		}
		// Read once per window: its process does not change.
		let process = match stored {
			Some(window) => window.process,
			None => store::process(listed.host_pid),
		};
		store::put(
			listed.id.clone(),
			Window {
				title: listed.title.clone(),
				desktop: String::new(),
				class: listed.class.clone(),
				process,
			},
		);
		changed = true;
	}
	let current: HashSet<String> = windows.iter().map(|w| w.id.clone()).collect();
	for gone in known.difference(&current) {
		store::remove(gone);
		changed = true;
	}
	*known = current;
	changed
}

fn text(value: &Value) -> String {
	value
		.as_str()
		.unwrap_or_default()
		.chars()
		.take(MAX_TEXT)
		.collect()
}

/// The windows of `swaymsg -t get_tree`: nodes with a process, whatever their depth.
fn sway_windows(tree: &Value) -> Vec<Listed> {
	let mut windows = Vec::new();
	let mut stack = vec![tree];
	while let Some(node) = stack.pop() {
		for key in ["nodes", "floating_nodes"] {
			if let Some(children) = node[key].as_array() {
				stack.extend(children);
			}
		}
		let Some(host_pid) = node["pid"].as_u64().and_then(|p| u32::try_from(p).ok()) else {
			continue;
		};
		// Wayland windows have an app id; XWayland ones an X11 class.
		let class = match node["app_id"].as_str() {
			Some(app_id) => app_id.to_owned(),
			None => text(&node["window_properties"]["class"]),
		};
		windows.push(Listed {
			id: format!("sway:{}", node["id"]),
			host_pid,
			title: text(&node["name"]),
			class,
			focused: node["focused"].as_bool().unwrap_or(false),
		});
	}
	windows
}

/// The windows of `hyprctl -j clients`; the focused one has `focusHistoryID` 0.
fn hyprland_windows(clients: &Value) -> Vec<Listed> {
	clients
		.as_array()
		.into_iter()
		.flatten()
		.filter(|c| c["mapped"].as_bool() != Some(false))
		.filter_map(|client| {
			Some(Listed {
				id: format!("hyprland:{}", client["address"].as_str()?),
				host_pid: client["pid"].as_u64().and_then(|p| u32::try_from(p).ok())?,
				title: text(&client["title"]),
				class: text(&client["class"]),
				focused: client["focusHistoryID"].as_i64() == Some(0),
			})
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn reads_sway_trees() {
		let tree = json!({
			"id": 1, "type": "root", "nodes": [{
				"id": 4, "type": "output", "nodes": [{
					"id": 5, "type": "workspace",
					"nodes": [
						{ "id": 7, "type": "con", "pid": 3000, "app_id": "firefox", "name": "Firefox", "focused": true, "nodes": [] },
					],
					"floating_nodes": [
						{ "id": 9, "type": "floating_con", "pid": 20926, "app_id": null, "name": "Minecraft* 1.20.1",
						  "window_properties": { "class": "Minecraft* 1.20.1" }, "focused": false, "nodes": [] },
					]
				}]
			}]
		});
		let mut windows = sway_windows(&tree);
		windows.sort_by_key(|w| w.host_pid);
		assert_eq!(windows.len(), 2);
		assert_eq!(
			(windows[0].class.as_str(), windows[0].focused),
			("firefox", true)
		);
		assert_eq!(windows[1].class, "Minecraft* 1.20.1");
		assert_eq!(windows[1].id, "sway:9");
	}

	#[test]
	fn reads_hyprland_clients() {
		let clients = json!([
			{ "address": "0x55a1", "mapped": true, "class": "firefox", "title": "Firefox", "pid": 3000, "focusHistoryID": 1 },
			{ "address": "0x55b2", "mapped": true, "class": "discord", "title": "Discord", "pid": 3100, "focusHistoryID": 0 },
			{ "address": "0x55c3", "mapped": false, "class": "x", "title": "", "pid": 1, "focusHistoryID": 2 },
		]);
		let windows = hyprland_windows(&clients);
		assert_eq!(windows.len(), 2);
		assert!(windows[1].focused && windows[1].class == "discord");
		assert_eq!(windows[0].id, "hyprland:0x55a1");
	}
}
