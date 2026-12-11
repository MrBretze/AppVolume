//! The open windows (Linux), as the KWin script or the X server report them, and the
//! process behind each.

use super::{Focused, Process, Window, WindowQuery, window_rank};

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Most windows kept (closed windows are reported, this only bounds a misbehaving source).
const MAX_WINDOWS: usize = 512;
/// Largest `/proc` excerpt read for one process.
const MAX_PROC_BYTES: u64 = 64 * 1024;

/// A window and when it last became active or changed (a counter, larger is later).
struct Tracked {
	window: Window,
	seq: u64,
}

/// The open windows, by the id their source gives them.
static WINDOWS: Mutex<Option<HashMap<String, Tracked>>> = Mutex::new(None);
static SEQ: AtomicU64 = AtomicU64::new(0);

fn with_windows<T>(f: impl FnOnce(&mut HashMap<String, Tracked>) -> T) -> T {
	let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
	f(windows.get_or_insert_with(HashMap::new))
}

/// Add a window or update it (its title changed).
pub fn put(id: String, window: Window) {
	let seq = SEQ.fetch_add(1, Ordering::Relaxed);
	with_windows(|windows| {
		if windows.len() >= MAX_WINDOWS && !windows.contains_key(&id) {
			windows.clear();
		}
		windows.insert(id, Tracked { window, seq });
	});
}

pub fn remove(id: &str) {
	with_windows(|windows| windows.remove(id));
}

/// Forget every window (the source is about to list them again).
pub fn clear() {
	with_windows(HashMap::clear);
}

/// A known window.
pub fn window(id: &str) -> Option<Window> {
	with_windows(|windows| windows.get(id).map(|t| t.window.clone()))
}

/// The process of a known window, so that it is read once per window.
pub fn process_of(id: &str) -> Option<Option<Process>> {
	with_windows(|windows| windows.get(id).map(|t| t.window.process.clone()))
}

/// A window became active: it is now the latest. `None` if it is not known (a dialog).
pub fn activate(id: &str) -> Option<Focused> {
	let seq = SEQ.fetch_add(1, Ordering::Relaxed);
	with_windows(|windows| {
		let tracked = windows.get_mut(id)?;
		tracked.seq = seq;
		Some(Focused::of(&tracked.window))
	})
}

/// See [`super::window_of`].
pub fn find(query: &WindowQuery) -> Option<Window> {
	with_windows(|windows| {
		windows
			.values()
			.filter(|t| !t.window.title.is_empty())
			.filter_map(|t| Some(((window_rank(&t.window, query)?, t.seq), t)))
			.max_by_key(|(rank, _)| *rank)
			.map(|(_, t)| t.window.clone())
	})
}

/// Prints the process's status, a separator, its cgroups, a separator and its
/// `/.flatpak-info` (`$1`: the pid). Missing files print nothing.
const PROC_SCRIPT: &str = r#"
cat "/proc/$1/status" 2>/dev/null; echo '@@'
cat "/proc/$1/cgroup" 2>/dev/null; echo '@@'
cat "/proc/$1/root/.flatpak-info" 2>/dev/null
exit 0
"#;

/// The process with id `host_pid` (as the host sees it): its Flatpak app and its id inside
/// its sandbox. `None` if it cannot be read (it ended).
pub fn process(host_pid: u32) -> Option<Process> {
	let text = if crate::host::sandboxed() {
		let pid = host_pid.to_string();
		let out = crate::host::output(&["sh", "-c", PROC_SCRIPT, "sh", &pid], MAX_PROC_BYTES)?;
		String::from_utf8_lossy(&out).into_owned()
	} else {
		let read = |name: &str| {
			std::fs::read_to_string(format!("/proc/{host_pid}/{name}")).unwrap_or_default()
		};
		[read("status"), read("cgroup"), read("root/.flatpak-info")].join("@@\n")
	};
	parse_process(&text, host_pid)
}

fn parse_process(text: &str, host_pid: u32) -> Option<Process> {
	let mut parts = text.split("@@");
	let (status, cgroup, flatpak_info) = (parts.next()?, parts.next()?, parts.next()?);
	// The last id is the one inside the innermost pid namespace (the Flatpak sandbox).
	let pid = status
		.lines()
		.find_map(|l| l.strip_prefix("NSpid:"))
		.map(|pids| {
			pids.split_whitespace()
				.last()
				.and_then(|p| p.parse().ok())
				.unwrap_or(host_pid)
		})?;
	Some(Process {
		app_id: flatpak_app(flatpak_info).or_else(|| scope_app(cgroup)),
		pid,
	})
}

/// `name=` of the `[Application]` section of a Flatpak sandbox's `/.flatpak-info`.
fn flatpak_app(info: &str) -> Option<String> {
	let mut in_application = false;
	for line in info.lines().map(str::trim) {
		if line.starts_with('[') {
			in_application = line == "[Application]";
		} else if in_application && let Some(name) = line.strip_prefix("name=") {
			return Some(name.to_owned()).filter(|n| !n.is_empty());
		}
	}
	None
}

/// The app of a systemd scope `app-flatpak-<id>-<n>.scope` (when `/.flatpak-info` cannot
/// be read).
fn scope_app(cgroup: &str) -> Option<String> {
	cgroup.lines().find_map(|line| {
		let scope = line.rsplit('/').next()?.strip_suffix(".scope")?;
		let (id, instance) = scope.strip_prefix("app-flatpak-")?.rsplit_once('-')?;
		instance
			.chars()
			.all(|c| c.is_ascii_digit())
			.then(|| id.to_owned())
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_the_sandbox_of_a_process() {
		let status = "Name:\tjava\nNSpid:\t20926\t557\n";
		let scope = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.prismlauncher.PrismLauncher-760974034.scope\n";
		let info = "[Application]\nname=org.prismlauncher.PrismLauncher\nruntime=runtime/x\n";
		let prism = Some(Process {
			app_id: Some("org.prismlauncher.PrismLauncher".into()),
			pid: 557,
		});
		// From /.flatpak-info, from the systemd scope (no access to the sandbox's root).
		assert_eq!(
			parse_process(&format!("{status}@@\n{scope}@@\n{info}"), 20926),
			prism
		);
		assert_eq!(
			parse_process(&format!("{status}@@\n{scope}@@\n"), 20926),
			prism
		);
		// Without systemd: only /.flatpak-info tells.
		assert_eq!(
			parse_process(&format!("{status}@@\n0::/\n@@\n{info}"), 20926),
			prism
		);
		// Outside Flatpak.
		let native = "NSpid:\t23141\n@@\n0::/user.slice/app-code-15984.scope\n@@\n";
		assert_eq!(
			parse_process(native, 23141),
			Some(Process {
				app_id: None,
				pid: 23141
			})
		);
		// The process ended.
		assert_eq!(parse_process("@@\n@@\n", 1), None);
	}
}
