//! Focused window on Windows: the foreground window, polled.

use super::{Focused, Window, WindowQuery, set, set_available};
use crate::audio::windows::{app_key, process_path};

use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
	EnumChildWindows, EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow, GetWindowTextW,
	GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::BOOL;

/// How often the foreground window is checked. A check is two cheap system calls.
const POLL: Duration = Duration::from_millis(300);

pub fn start(on_change: Arc<dyn Fn() + Send + Sync>) {
	let spawned = std::thread::Builder::new()
		.name("focus".into())
		.spawn(move || {
			set_available(true);
			loop {
				if let Some(focused) = foreground() {
					set(focused, on_change.as_ref());
				}
				std::thread::sleep(POLL);
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the focus thread: {error}");
	}
}

/// A top-level window shown on the taskbar: its handle, process and title.
pub struct AppWindow {
	pub hwnd: HWND,
	pub pid: u32,
	pub title: String,
}

/// Visible, unowned top-level windows with a title, front to back.
fn app_windows() -> Vec<AppWindow> {
	let mut windows: Vec<AppWindow> = Vec::new();
	// SAFETY: the callback only runs during the call, while `windows` is alive.
	unsafe {
		let _ = EnumWindows(
			Some(collect_window),
			LPARAM(&mut windows as *mut Vec<AppWindow> as isize),
		);
	}
	windows
}

/// `EnumWindows` callback: keeps the windows an app shows on the taskbar.
unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
	// SAFETY: `lparam` is the `Vec` passed by `app_windows`, alive during the call.
	let windows = unsafe { &mut *(lparam.0 as *mut Vec<AppWindow>) };
	// SAFETY: plain queries on a window handle given by the system.
	unsafe {
		let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
		if IsWindowVisible(hwnd).as_bool() && !owned {
			let mut buffer = [0u16; 256];
			let len = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
			let title = String::from_utf16_lossy(&buffer[..len]).trim().to_owned();
			if !title.is_empty() {
				windows.push(AppWindow {
					hwnd,
					pid: window_pid(hwnd),
					title,
				});
			}
		}
	}
	BOOL(1)
}

/// The window an app's audio comes from: one of its processes' windows, else one whose
/// executable is the app's (a browser plays audio from a helper process). Front-most first.
pub fn find_window(query: &WindowQuery) -> Option<AppWindow> {
	let mut windows = app_windows();
	if let Some(i) = windows.iter().position(|w| query.pids.contains(&w.pid)) {
		return Some(windows.swap_remove(i));
	}
	let i = windows.iter().position(|w| {
		let key = app_key(process_path(w.pid).as_deref(), w.pid);
		query
			.names
			.iter()
			.any(|name| name.eq_ignore_ascii_case(&key))
	})?;
	Some(windows.swap_remove(i))
}

/// See [`super::window_of`].
pub fn window_of(query: &WindowQuery) -> Option<Window> {
	let window = find_window(query)?;
	Some(Window {
		title: window.title,
		desktop: String::new(),
		class: String::new(),
		app_id: None,
		pid: window.pid,
	})
}

fn window_pid(window: HWND) -> u32 {
	let mut pid = 0u32;
	// SAFETY: `pid` outlives the call; an invalid window leaves it at 0.
	unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
	pid
}

fn foreground() -> Option<Focused> {
	// SAFETY: no arguments; returns a null handle when no window has the focus.
	let window = unsafe { GetForegroundWindow() };
	if window.is_invalid() {
		return None;
	}
	let mut pid = window_pid(window);
	let mut exe = process_path(pid);
	// Store apps run inside ApplicationFrameHost: the app is the child window that belongs
	// to another process.
	let is_frame_host = exe
		.as_deref()
		.and_then(|p| p.file_stem())
		.is_some_and(|s| s.eq_ignore_ascii_case("applicationframehost"));
	if is_frame_host {
		let mut child = (pid, 0u32);
		// SAFETY: the callback only runs during the call, while `child` is alive.
		unsafe {
			let _ = EnumChildWindows(
				Some(window),
				Some(find_child_process),
				LPARAM(&mut child as *mut (u32, u32) as isize),
			);
		}
		if child.1 != 0 {
			pid = child.1;
			exe = process_path(pid);
		}
	}
	(pid != 0).then(|| Focused {
		pid: Some(pid),
		app_id: None,
		names: vec![app_key(exe.as_deref(), pid)],
	})
}

/// `EnumChildWindows` callback: stops at the first child window of another process.
/// `lparam` points to (frame host pid, found pid).
unsafe extern "system" fn find_child_process(window: HWND, lparam: LPARAM) -> BOOL {
	// SAFETY: `lparam` is the `(u32, u32)` passed by `foreground`, alive during the call.
	let child = unsafe { &mut *(lparam.0 as *mut (u32, u32)) };
	let pid = window_pid(window);
	if pid != 0 && pid != child.0 {
		child.1 = pid;
		return BOOL(0);
	}
	BOOL(1)
}
