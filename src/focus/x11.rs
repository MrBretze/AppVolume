//! Windows in an X11 session (XFCE, MATE, Cinnamon, LXQt, Budgie, i3…), from the window
//! manager's EWMH hints, without any external tool (see [`crate::x11`]). Event-driven: the
//! X server reports changes of the active window, of the window list and of titles.

use super::{Window, set, set_available, store};
use crate::x11::{Change, X11};

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// Wait before connecting again after the X server went away.
const RETRY: Duration = Duration::from_secs(10);

type Callback = Arc<dyn Fn() + Send + Sync>;

/// An X11 session: there is an X display and no Wayland one.
pub fn is_x11_session() -> bool {
	std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
}

pub fn start(on_change: Callback) {
	let spawned = std::thread::Builder::new()
		.name("x11".into())
		.spawn(move || {
			loop {
				match track(&on_change) {
					Ok(()) => log::info!("X server connection lost; reconnecting"),
					Err(error) => log::warn!("Window tracking: {error}"),
				}
				set_available(false);
				std::thread::sleep(RETRY);
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the window thread: {error}");
	}
}

fn id(window: u32) -> String {
	format!("x11:{window:#x}")
}

/// Report window changes until the connection is lost.
fn track(on_change: &Callback) -> Result<(), String> {
	let x11 = X11::connect().ok_or("cannot connect to the X server")?;
	if !x11.has_active_window() {
		return Err("the window manager does not publish the active window (EWMH)".into());
	}
	x11.watch(x11.root());
	store::clear();
	let mut known = HashSet::new();
	sync_windows(&x11, &mut known);
	report_active(&x11, on_change);
	log::info!("Tracking windows through the X server");
	set_available(true);
	on_change();
	while let Some((window, change)) = x11.next_change() {
		match change {
			Change::ActiveWindow => report_active(&x11, on_change),
			Change::ClientList => {
				sync_windows(&x11, &mut known);
				on_change();
			}
			Change::Title if known.contains(&window) => {
				describe(&x11, window);
				on_change();
			}
			Change::Title => {}
		}
	}
	Ok(())
}

/// Store a window as it is now. Its process is read once.
fn describe(x11: &X11, window: u32) {
	let id = id(window);
	let process = store::process_of(&id).unwrap_or_else(|| {
		// X-Resource tells the owning process as the host sees it; without it, nothing
		// sure is known (`_NET_WM_PID` may be an id inside a sandbox).
		x11.host_pid(window).and_then(store::process)
	});
	store::put(
		id,
		Window {
			title: x11.title(window).chars().take(256).collect(),
			class: x11.class(window),
			desktop: x11.desktop(window),
			process,
		},
	);
}

/// Follow the window manager's window list: new windows are watched and stored, closed
/// ones forgotten.
fn sync_windows(x11: &X11, known: &mut HashSet<u32>) {
	let current: HashSet<u32> = x11.client_list().into_iter().collect();
	for &window in current.difference(known) {
		x11.watch(window);
		describe(x11, window);
	}
	for window in known.difference(&current) {
		store::remove(&id(*window));
	}
	*known = current;
}

fn report_active(x11: &X11, on_change: &Callback) {
	let Some(window) = x11.active_window() else {
		return;
	};
	// Not a managed window (a menu, a Wayland window under XWayland): the last one stays.
	if let Some(focused) = store::activate(&id(window)) {
		set(focused, on_change.as_ref());
	}
}
