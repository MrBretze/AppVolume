//! Windows on Windows: the foreground window, reported by the system as it changes
//! (`SetWinEventHook`), and the apps' top-level windows ([`WindowList`]).

use super::{Focused, Process, Window, WindowQuery, set, set_available};
use crate::audio::windows::{app_key, process_path};

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
	CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND,
	EnumChildWindows, EnumWindows, GW_OWNER, GetForegroundWindow, GetMessageW, GetWindow,
	GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, MSG, OBJID_WINDOW, TranslateMessage,
	WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use windows::core::BOOL;

type Callback = Arc<dyn Fn() + Send + Sync>;

/// What the event hooks call: they are plain functions, so it is kept here.
static ON_CHANGE: OnceLock<Callback> = OnceLock::new();
/// When a title change last caused a refresh: titles that change all the time (a clock, a
/// progress) cause one at most every [`TITLE_THROTTLE`].
static LAST_TITLE_REFRESH: Mutex<Option<Instant>> = Mutex::new(None);
const TITLE_THROTTLE: Duration = Duration::from_millis(500);

pub fn start(on_change: Callback) {
	if ON_CHANGE.set(on_change).is_err() {
		return;
	}
	let spawned = std::thread::Builder::new()
		.name("focus".into())
		.spawn(watch_events);
	if let Err(error) = spawned {
		log::error!("Could not start the focus thread: {error}");
	}
}

/// Hook the foreground and title changes, then run the message loop that delivers them.
fn watch_events() {
	let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
	let hook = |event: u32| {
		// SAFETY: an out-of-context hook with a plain function; it lives as long as this
		// thread, which runs the message loop below forever.
		unsafe { SetWinEventHook(event, event, None, Some(on_event), 0, 0, flags) }
	};
	let hooks = [hook(EVENT_SYSTEM_FOREGROUND), hook(EVENT_OBJECT_NAMECHANGE)];
	if hooks.iter().any(|hook| hook.is_invalid()) {
		log::warn!("Could not watch the foreground window");
		return;
	}
	set_available(true);
	report_foreground();
	let mut message = MSG::default();
	// SAFETY: the standard message loop of this thread.
	unsafe {
		while GetMessageW(&mut message, None, 0, 0).as_bool() {
			let _ = TranslateMessage(&message);
			DispatchMessageW(&message);
		}
	}
}

/// WinEvent callback, run by the message loop of the focus thread.
unsafe extern "system" fn on_event(
	_hook: HWINEVENTHOOK,
	event: u32,
	window: HWND,
	object: i32,
	child: i32,
	_thread: u32,
	_time: u32,
) {
	if event == EVENT_SYSTEM_FOREGROUND {
		report_foreground();
		return;
	}
	// A window's own title, not a control's text.
	if object != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || window.is_invalid() {
		return;
	}
	{
		let mut last = LAST_TITLE_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
		if last.is_some_and(|at| at.elapsed() < TITLE_THROTTLE) {
			return;
		}
		*last = Some(Instant::now());
	}
	if let Some(on_change) = ON_CHANGE.get() {
		on_change();
	}
}

fn report_foreground() {
	if let (Some(focused), Some(on_change)) = (foreground(), ON_CHANGE.get()) {
		set(focused, on_change.as_ref());
	}
}

/// A top-level window shown on the taskbar: its handle, process and title.
pub struct AppWindow {
	pub hwnd: HWND,
	pub pid: u32,
	pub title: String,
}

/// The apps' top-level windows, read once (front to back), to match many audio sessions
/// against them.
pub struct WindowList {
	windows: Vec<AppWindow>,
	/// App key (see [`app_key`]) of each window's process, read when first needed.
	keys: Mutex<HashMap<u32, String>>,
}

impl WindowList {
	/// Visible, unowned top-level windows with a title.
	pub fn current() -> Self {
		let mut windows: Vec<AppWindow> = Vec::new();
		// SAFETY: the callback only runs during the call, while `windows` is alive.
		unsafe {
			let _ = EnumWindows(
				Some(collect_window),
				LPARAM(&mut windows as *mut Vec<AppWindow> as isize),
			);
		}
		Self {
			windows,
			keys: Mutex::new(HashMap::new()),
		}
	}

	fn key(&self, pid: u32) -> String {
		self.keys
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.entry(pid)
			.or_insert_with(|| app_key(process_path(pid).as_deref(), pid))
			.clone()
	}

	/// The window an app's audio comes from: one of its processes' windows, else the
	/// front-most one of its executable (a browser plays audio from a helper process).
	pub fn find(&self, query: &WindowQuery) -> Option<&AppWindow> {
		self.windows
			.iter()
			.find(|w| query.pids.contains(&w.pid))
			.or_else(|| {
				self.windows.iter().find(|w| {
					let key = self.key(w.pid);
					query
						.names
						.iter()
						.any(|name| name.eq_ignore_ascii_case(&key))
				})
			})
	}

	/// [`WindowList::find`] as a [`Window`].
	pub fn window_of(&self, query: &WindowQuery) -> Option<Window> {
		let window = self.find(query)?;
		Some(Window {
			title: window.title.clone(),
			desktop: String::new(),
			class: String::new(),
			process: Some(Process {
				app_id: None,
				pid: window.pid,
			}),
		})
	}
}

/// `EnumWindows` callback: keeps the windows an app shows on the taskbar.
unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
	// SAFETY: `lparam` is the `Vec` passed by `WindowList::current`, alive during the call.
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
		process: Some(Process { app_id: None, pid }),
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
