//! The X server (Linux), spoken to directly with the pure-Rust `x11rb`: no `xprop` or C
//! library needed. It tells, through the window manager's EWMH hints, which windows are
//! open, which one is active, their titles, classes and icons, and through the X-Resource
//! extension which process owns each window.
//!
//! Reachable in an X11 session, and for XWayland apps outside the Flatpak sandbox (the
//! OpenDeck Flatpak gets the X socket only in an X11 session).

use image::RgbaImage;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::res::{self, ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{
	Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

/// Largest icon side kept: the dial's pixmap is 56 px.
const MAX_ICON_SIDE: u32 = 256;
/// Longest property read, in 32-bit units (an icon set up to 256 px in several sizes).
const MAX_PROPERTY: u32 = 1 << 20;

/// Atoms of the EWMH and toolkit hints read here.
struct Atoms {
	active_window: Atom,
	client_list: Atom,
	net_wm_name: Atom,
	net_wm_pid: Atom,
	net_wm_icon: Atom,
	utf8_string: Atom,
	gtk_application_id: Atom,
	kde_desktop_file: Atom,
}

pub struct X11 {
	conn: RustConnection,
	root: Window,
	atoms: Atoms,
	/// The server has the X-Resource extension (which client process owns a window).
	xres: bool,
}

impl X11 {
	/// Connect to `$DISPLAY`, if there is one and it accepts the connection.
	pub fn connect() -> Option<Self> {
		std::env::var_os("DISPLAY")?;
		let (conn, screen) = x11rb::connect(None).ok()?;
		let root = conn.setup().roots.get(screen)?.root;
		let atom = |name: &[u8]| -> Option<Atom> {
			Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom)
		};
		let atoms = Atoms {
			active_window: atom(b"_NET_ACTIVE_WINDOW")?,
			client_list: atom(b"_NET_CLIENT_LIST")?,
			net_wm_name: atom(b"_NET_WM_NAME")?,
			net_wm_pid: atom(b"_NET_WM_PID")?,
			net_wm_icon: atom(b"_NET_WM_ICON")?,
			utf8_string: atom(b"UTF8_STRING")?,
			gtk_application_id: atom(b"_GTK_APPLICATION_ID")?,
			kde_desktop_file: atom(b"_KDE_NET_WM_DESKTOP_FILE")?,
		};
		let xres = conn
			.extension_information(res::X11_EXTENSION_NAME)
			.ok()
			.flatten()
			.is_some();
		Some(Self {
			conn,
			root,
			atoms,
			xres,
		})
	}

	fn property(&self, window: Window, atom: Atom, kind: impl Into<Atom>) -> Option<Vec<u8>> {
		let reply = self
			.conn
			.get_property(false, window, atom, kind, 0, MAX_PROPERTY)
			.ok()?
			.reply()
			.ok()?;
		(reply.format != 0).then_some(reply.value)
	}

	fn property32(&self, window: Window, atom: Atom, kind: impl Into<Atom>) -> Vec<u32> {
		let Ok(Ok(reply)) = self
			.conn
			.get_property(false, window, atom, kind, 0, MAX_PROPERTY)
			.map(|cookie| cookie.reply())
		else {
			return Vec::new();
		};
		reply.value32().map(Iterator::collect).unwrap_or_default()
	}

	fn text(&self, window: Window, atom: Atom, kind: impl Into<Atom>) -> Option<String> {
		let value = self.property(window, atom, kind)?;
		let text = String::from_utf8_lossy(&value)
			.trim_end_matches('\0')
			.to_owned();
		(!text.is_empty()).then_some(text)
	}

	/// The window manager publishes the active window (EWMH).
	pub fn has_active_window(&self) -> bool {
		self.property(self.root, self.atoms.active_window, AtomEnum::WINDOW)
			.is_some()
	}

	pub fn active_window(&self) -> Option<Window> {
		self.property32(self.root, self.atoms.active_window, AtomEnum::WINDOW)
			.first()
			.copied()
			.filter(|&w| w != 0)
	}

	/// The windows the window manager manages (those on the taskbar and more).
	pub fn client_list(&self) -> Vec<Window> {
		self.property32(self.root, self.atoms.client_list, AtomEnum::WINDOW)
	}

	pub fn title(&self, window: Window) -> String {
		self.text(window, self.atoms.net_wm_name, self.atoms.utf8_string)
			.or_else(|| self.text(window, AtomEnum::WM_NAME.into(), AtomEnum::STRING))
			.unwrap_or_default()
	}

	/// The class part of `WM_CLASS` (after the instance name).
	pub fn class(&self, window: Window) -> String {
		self.property(window, AtomEnum::WM_CLASS.into(), AtomEnum::STRING)
			.map(|value| {
				let value = String::from_utf8_lossy(&value).into_owned();
				let mut parts = value.split('\0');
				let instance = parts.next().unwrap_or_default();
				parts
					.next()
					.filter(|c| !c.is_empty())
					.unwrap_or(instance)
					.to_owned()
			})
			.unwrap_or_default()
	}

	/// The desktop file id GTK and KDE apps put on their windows.
	pub fn desktop(&self, window: Window) -> String {
		self.text(
			window,
			self.atoms.gtk_application_id,
			self.atoms.utf8_string,
		)
		.or_else(|| self.text(window, self.atoms.kde_desktop_file, self.atoms.utf8_string))
		.unwrap_or_default()
	}

	/// `_NET_WM_PID`: the process id as the app sees itself (inside its sandbox for a
	/// Flatpak app).
	pub fn net_wm_pid(&self, window: Window) -> Option<u32> {
		self.property32(window, self.atoms.net_wm_pid, AtomEnum::CARDINAL)
			.first()
			.copied()
	}

	/// The id of the process that owns the window, as the host sees it (X-Resource).
	pub fn host_pid(&self, window: Window) -> Option<u32> {
		if !self.xres {
			return None;
		}
		let spec = ClientIdSpec {
			client: window,
			mask: ClientIdMask::LOCAL_CLIENT_PID,
		};
		let reply = self.conn.res_query_client_ids(&[spec]).ok()?.reply().ok()?;
		reply.ids.first()?.value.first().copied()
	}

	/// The icon the window draws itself (`_NET_WM_ICON`).
	pub fn icon(&self, window: Window) -> Option<RgbaImage> {
		largest_icon(&self.property32(window, self.atoms.net_wm_icon, AtomEnum::CARDINAL))
	}

	/// The client window of class `class` and, if given, whose `_NET_WM_PID` is `pid`.
	pub fn find(&self, pid: Option<u32>, class: &str) -> Option<Window> {
		self.client_list().into_iter().find(|&w| {
			self.class(w) == class && pid.is_none_or(|pid| self.net_wm_pid(w) == Some(pid))
		})
	}

	/// Receive the window's property changes (titles; on the root, the active window and
	/// the client list).
	pub fn watch(&self, window: Window) {
		let events = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
		let _ = self.conn.change_window_attributes(window, &events);
		let _ = self.conn.flush();
	}

	pub fn root(&self) -> Window {
		self.root
	}

	/// The next property change: the window and the property, blocking. `None`: the
	/// connection is lost.
	pub fn next_change(&self) -> Option<(Window, Change)> {
		loop {
			match self.conn.wait_for_event().ok()? {
				Event::PropertyNotify(event) => {
					let change = if event.atom == self.atoms.active_window {
						Change::ActiveWindow
					} else if event.atom == self.atoms.client_list {
						Change::ClientList
					} else if event.atom == self.atoms.net_wm_name
						|| event.atom == u32::from(AtomEnum::WM_NAME)
					{
						Change::Title
					} else {
						continue;
					};
					return Some((event.window, change));
				}
				// Errors for windows that closed in the meantime, and other events.
				_ => continue,
			}
		}
	}
}

/// What [`X11::next_change`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
	ActiveWindow,
	ClientList,
	Title,
}

/// `_NET_WM_ICON` (`w, h, ARGB…, w, h, ARGB…`) → its largest icon up to 256 px, else its
/// smallest.
pub fn largest_icon(values: &[u32]) -> Option<RgbaImage> {
	let mut icons = Vec::new();
	let mut rest = values;
	while let [w, h, tail @ ..] = rest {
		let (w, h) = (*w, *h);
		let len = (w as usize).checked_mul(h as usize)?;
		if w == 0 || h == 0 || w > 1024 || h > 1024 || tail.len() < len {
			break;
		}
		icons.push((w, h, &tail[..len]));
		rest = &tail[len..];
	}
	let (w, h, pixels) = icons
		.iter()
		.filter(|(w, _, _)| *w <= MAX_ICON_SIDE)
		.max_by_key(|(w, _, _)| *w)
		.or_else(|| icons.iter().min_by_key(|(w, _, _)| *w))?;
	let rgba = pixels
		.iter()
		.flat_map(|argb| {
			let [a, r, g, b] = argb.to_be_bytes();
			[r, g, b, a]
		})
		.collect();
	RgbaImage::from_raw(*w, *h, rgba)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn picks_the_largest_icon() {
		// A 1×1 red and a 2×1 blue-green icon: the larger wins.
		let icon = largest_icon(&[1, 1, 0xffff_0000, 2, 1, 0xff00_00ff, 0xff00_ff00]).unwrap();
		assert_eq!(icon.dimensions(), (2, 1));
		assert_eq!(icon.get_pixel(0, 0).0, [0, 0, 255, 255]);
		assert_eq!(icon.get_pixel(1, 0).0, [0, 255, 0, 255]);
		assert!(largest_icon(&[]).is_none());
		// Truncated data is not read past.
		assert!(largest_icon(&[4, 4, 1, 2]).is_none());
	}
}
