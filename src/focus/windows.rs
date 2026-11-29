//! Focused window on Windows: the foreground window, polled.

use super::{Focused, set, set_available};
use crate::audio::windows::{app_key, process_path};

use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
	EnumChildWindows, GetForegroundWindow, GetWindowThreadProcessId,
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
