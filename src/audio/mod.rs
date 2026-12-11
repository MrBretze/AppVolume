//! Platform-independent view of the system mixer.
//!
//! Each platform module implements [`AudioBackend`]. All methods are blocking and are
//! called from `tokio::task::spawn_blocking` (see [`crate::state`]).

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod unsupported;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

/// [`AppStream::key`] shared by desktop-environment and system sounds, shown as "System".
/// Which apps count as system is set in `app-names.json` (see [`crate::names`]).
pub const SYSTEM_KEY: &str = "system";

/// Playback or capture: which kind of audio device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
	/// Speakers, headphones…
	Output,
	/// Microphones.
	Input,
}

impl Flow {
	/// Prefix of the [`AppStream::key`] of a device entry; the device id follows.
	fn prefix(self) -> &'static str {
		match self {
			Flow::Output => "output:",
			Flow::Input => "input:",
		}
	}

	/// Key of the entry that follows the default device.
	pub fn default_key(self) -> &'static str {
		match self {
			Flow::Output => "output:default",
			Flow::Input => "input:default",
		}
	}

	/// The flow of a device entry's key (`None`: an app).
	pub fn of_key(key: &str) -> Option<Self> {
		[Flow::Output, Flow::Input]
			.into_iter()
			.find(|flow| key.starts_with(flow.prefix()))
	}
}

/// The entry is an audio device (output or input), not an app.
pub fn is_device_key(key: &str) -> bool {
	Flow::of_key(key).is_some()
}

/// The entry follows a default device (output or input).
pub fn is_default_device_key(key: &str) -> bool {
	Flow::of_key(key).is_some_and(|flow| key == flow.default_key())
}

/// What a key controls.
enum Target<'a> {
	App(&'a str),
	/// A device: `None` is the default one.
	Device(Flow, Option<&'a str>),
}

fn target(key: &str) -> Target<'_> {
	match Flow::of_key(key) {
		Some(flow) if key == flow.default_key() => Target::Device(flow, None),
		Some(flow) => Target::Device(flow, key.strip_prefix(flow.prefix())),
		None => Target::App(key),
	}
}

/// Set the volume of an app or of a device (see [`device_entries`]).
pub fn set_volume(backend: &dyn AudioBackend, key: &str, volume: Volume) -> AudioResult<()> {
	match target(key) {
		Target::App(key) => backend.set_volume(key, volume),
		Target::Device(flow, id) => backend.set_device_volume(flow, id, volume),
	}
}

/// Mute or unmute an app or a device.
pub fn set_muted(backend: &dyn AudioBackend, key: &str, muted: bool) -> AudioResult<()> {
	match target(key) {
		Target::App(key) => backend.set_muted(key, muted),
		Target::Device(flow, id) => backend.set_device_muted(flow, id, muted),
	}
}

/// Route an app to an output, or make a device the default one (the default-device
/// entries). A dial bound to one device has nothing to route.
pub fn move_to_output(backend: &dyn AudioBackend, key: &str, device_id: &str) -> AudioResult<()> {
	match target(key) {
		Target::App(key) => backend.move_to_output(key, device_id),
		Target::Device(flow, None) => backend.set_default_device(flow, device_id),
		Target::Device(_, Some(_)) => Err(AudioError::Other(
			"a dial bound to one device cannot change device".into(),
		)),
	}
}

/// What an audio device is, shown as its icon (see [`crate::icons::DEVICE_ICONS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
	Speakers,
	Headphones,
	/// HDMI or DisplayPort: a monitor or a TV.
	Display,
	AirPlay,
	/// Software devices: virtual cables, aggregates, effect sinks.
	Virtual,
	/// Any input device that is not virtual.
	Microphone,
}

/// Words in a device name that say it is worn (USB headsets, AirPods over Bluetooth…).
const HEADPHONE_WORDS: &[&str] = &[
	"headphone",
	"headset",
	"airpods",
	"buds",
	"casque",
	"écouteur",
	"ecouteur",
	"kopfhörer",
];
/// Words in a device name that say it is a loudspeaker (for Bluetooth devices, which are
/// otherwise taken as headphones).
const SPEAKER_WORDS: &[&str] = &[
	"speaker",
	"enceinte",
	"soundlink",
	"homepod",
	"boom",
	"soundbar",
	"lautsprecher",
];

impl DeviceKind {
	pub fn icon_name(self) -> &'static str {
		match self {
			DeviceKind::Speakers => "device-speakers",
			DeviceKind::Headphones => "device-headphones",
			DeviceKind::Display => "device-display",
			DeviceKind::AirPlay => "device-airplay",
			DeviceKind::Virtual => "device-virtual",
			DeviceKind::Microphone => "device-microphone",
		}
	}

	/// The kind a device name tells, if any.
	pub fn from_name(name: &str) -> Option<Self> {
		let name = name.to_lowercase();
		let says = |words: &[&str]| words.iter().any(|word| name.contains(word));
		if says(&["hdmi", "displayport", "display audio"]) {
			Some(DeviceKind::Display)
		} else if says(HEADPHONE_WORDS) {
			Some(DeviceKind::Headphones)
		} else if says(&["airplay"]) {
			Some(DeviceKind::AirPlay)
		} else if says(&[
			"virtual",
			"vb-audio",
			"voicemeeter",
			"blackhole",
			"loopback",
		]) {
			Some(DeviceKind::Virtual)
		} else if says(SPEAKER_WORDS) {
			Some(DeviceKind::Speakers)
		} else {
			None
		}
	}

	/// The kind of an input device: virtual sources keep their icon, every other one is a
	/// microphone (a headset's included).
	pub fn input(self) -> Self {
		match self {
			DeviceKind::Virtual => DeviceKind::Virtual,
			_ => DeviceKind::Microphone,
		}
	}

	/// A Bluetooth device: headphones unless its name says loudspeaker. (Windows reads
	/// the device's form factor instead.)
	#[cfg_attr(target_os = "windows", allow(dead_code))]
	pub fn bluetooth(name: &str) -> Self {
		match DeviceKind::from_name(name) {
			Some(DeviceKind::Speakers) => DeviceKind::Speakers,
			_ => DeviceKind::Headphones,
		}
	}
}

/// An audio device with its volume, for dials in Device mode.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceLevel {
	pub id: String,
	pub name: String,
	pub volume: Volume,
	pub muted: bool,
	pub kind: DeviceKind,
	/// The system's default device of its flow.
	pub is_default: bool,
}

/// The entries a Device-mode dial chooses from, for one flow: the default device
/// (whichever it is), then every device by name. They share the app list (keys
/// `output:…` and `input:…`).
pub fn device_entries(flow: Flow, mut levels: Vec<DeviceLevel>) -> Vec<AppStream> {
	levels.sort_by_key(|l| l.name.to_lowercase());
	let entry = |level: &DeviceLevel, key: String| AppStream {
		key,
		name: level.name.clone(),
		icon: IconHint {
			names: vec![level.kind.icon_name().to_owned()],
			exe_path: None,
			// The default device changes; a jack switches to headphones.
			may_change: true,
			window: None,
		},
		volume: level.volume,
		muted: level.muted,
		output_id: Some(level.id.clone()),
		reported: vec![level.name.clone()],
		pids: Vec::new(),
		app_id: None,
	};
	levels
		.iter()
		.find(|l| l.is_default)
		.map(|l| entry(l, flow.default_key().to_owned()))
		.into_iter()
		.chain(
			levels
				.iter()
				.map(|l| entry(l, format!("{}{}", flow.prefix(), l.id))),
		)
		.collect()
}

/// Longest window title used as an app's name: twice what the LCD's name line shows
/// (~16 characters, cut with an ellipsis). A longer one (a web page in a browser) gives way
/// to the app's own name.
const MAX_WINDOW_NAME: usize = 32;

/// A window title short enough to name its app (see [`MAX_WINDOW_NAME`]).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn window_name(title: &str) -> Option<String> {
	(title.chars().count() <= MAX_WINDOW_NAME).then(|| title.to_owned())
}

/// Name to show for an app: system sounds get the translated "System".
pub fn display_name<'a>(key: &str, name: &'a str) -> &'a str {
	if key == SYSTEM_KEY {
		crate::i18n::t("system")
	} else {
		name
	}
}

/// Volume is linear in the mixer's own scale: `1.0` is 100 %.
pub type Volume = f32;

/// One application, which may own several audio streams (all controlled together).
#[derive(Clone, Debug, PartialEq)]
pub struct AppStream {
	/// Stable identifier used to remember the app across restarts (lowercase binary name).
	pub key: String,
	/// Human-readable name shown on the LCD.
	pub name: String,
	/// Hints used to find the app's icon.
	pub icon: IconHint,
	/// Current volume (`1.0` = 100 %).
	pub volume: Volume,
	pub muted: bool,
	/// [`OutputDevice::id`] the app currently plays to, if known.
	pub output_id: Option<String>,
	/// Names the app reports (app id, executable, stream name…), as matched against
	/// `app-names.json`. Only used for diagnostics (`--list`).
	pub reported: Vec<String>,
	/// Processes playing the app's streams, to match the focused window (see
	/// [`crate::focus`]). Empty when unknown. For a Flatpak app, ids inside its sandbox.
	pub pids: Vec<u32>,
	/// The Flatpak app it belongs to (Linux).
	pub app_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IconHint {
	/// Candidate icon names (freedesktop icon theme names, `.desktop` ids, binary names) or absolute paths.
	pub names: Vec<String>,
	/// Executable path (Windows: the icon is extracted from it).
	pub exe_path: Option<PathBuf>,
	/// The icon can change while the app key stays the same (macOS: System follows the
	/// default device, a built-in output switches to headphones): reload it whenever the
	/// hint changes. Other icons are loaded once per key.
	pub may_change: bool,
	/// The app's window: its icon comes first (Linux: its desktop file, else its X11 icon;
	/// Windows: the window's icon).
	pub window: Option<WindowIcon>,
}

/// What finds a window's icon (see [`crate::focus::Window`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowIcon {
	pub desktop: String,
	pub class: String,
	/// The window's process id, as the process sees it (its `_NET_WM_PID`), if known.
	pub pid: Option<u32>,
}

/// What [`AudioBackend::mixer`] reads.
pub struct Mixer {
	/// Apps, then devices (`output:…`, `input:…` keys).
	pub apps: Vec<AppStream>,
	/// Outputs an app can be moved to.
	pub outputs: Vec<OutputDevice>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputDevice {
	/// Backend-specific identifier (PulseAudio sink name, Windows endpoint id, Core Audio device UID).
	pub id: String,
	/// Human-readable name shown on the LCD.
	pub name: String,
}

#[derive(Debug)]
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub enum AudioError {
	/// The mixer cannot be reached at all (e.g. no PulseAudio socket inside the Flatpak sandbox).
	Unavailable(String),
	/// The platform has no per-application mixer support.
	#[cfg_attr(
		any(target_os = "linux", target_os = "windows", target_os = "macos"),
		allow(dead_code)
	)]
	Unsupported,
	/// The requested app or device does not exist (anymore).
	NotFound,
	Other(String),
}

impl fmt::Display for AudioError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			AudioError::Unavailable(reason) => write!(f, "audio server unavailable: {reason}"),
			AudioError::Unsupported => write!(
				f,
				"per-application volume is not supported on this platform"
			),
			AudioError::NotFound => write!(f, "application or device not found"),
			AudioError::Other(reason) => write!(f, "{reason}"),
		}
	}
}

impl std::error::Error for AudioError {}

pub type AudioResult<T> = Result<T, AudioError>;

pub trait AudioBackend: Send + Sync + 'static {
	/// Applications currently owning at least one playback stream, sorted by name.
	fn apps(&self) -> AudioResult<Vec<AppStream>>;

	/// Available playback devices.
	fn outputs(&self) -> AudioResult<Vec<OutputDevice>>;

	/// Set the volume of every stream of the app.
	fn set_volume(&self, app_key: &str, volume: Volume) -> AudioResult<()>;

	/// Mute or unmute every stream of the app.
	fn set_muted(&self, app_key: &str, muted: bool) -> AudioResult<()>;

	/// Route every stream of the app to the given output device.
	fn move_to_output(&self, app_key: &str, output_id: &str) -> AudioResult<()>;

	/// Highest volume the backend accepts (`1.0` when it cannot amplify).
	fn max_volume(&self) -> Volume;

	/// The platform has a per-application mixer (not macOS: there, dials control devices).
	fn per_app(&self) -> bool {
		true
	}

	/// Playback or capture devices with their volume, for Device mode.
	fn device_levels(&self, _flow: Flow) -> AudioResult<Vec<DeviceLevel>> {
		Err(AudioError::Unsupported)
	}

	/// Set the volume of a device (`None`: the default one).
	fn set_device_volume(
		&self,
		_flow: Flow,
		_id: Option<&str>,
		_volume: Volume,
	) -> AudioResult<()> {
		Err(AudioError::Unsupported)
	}

	/// Mute or unmute a device (`None`: the default one).
	fn set_device_muted(&self, _flow: Flow, _id: Option<&str>, _muted: bool) -> AudioResult<()> {
		Err(AudioError::Unsupported)
	}

	/// Make a device the system's default one of its flow.
	fn set_default_device(&self, _flow: Flow, _id: &str) -> AudioResult<()> {
		Err(AudioError::Unsupported)
	}

	/// Everything the plugin shows, in one read: the apps, then the devices as
	/// `output:…` and `input:…` entries (see [`device_entries`]), and the outputs output
	/// mode lists.
	fn mixer(&self) -> AudioResult<Mixer> {
		let mut apps = self.apps()?;
		let mut outputs = None;
		for flow in [Flow::Output, Flow::Input] {
			match self.device_levels(flow) {
				Ok(levels) => {
					if flow == Flow::Output {
						// The same read gives the output list.
						let mut list: Vec<OutputDevice> = levels
							.iter()
							.map(|l| OutputDevice {
								id: l.id.clone(),
								name: l.name.clone(),
							})
							.collect();
						list.sort_by_key(|o| o.name.to_lowercase());
						outputs = Some(list);
					}
					apps.extend(device_entries(flow, levels));
				}
				Err(AudioError::Unsupported) => {}
				Err(error) => log::debug!("{flow:?} devices: {error}"),
			}
		}
		let outputs = match outputs {
			Some(outputs) => outputs,
			None => self.outputs()?,
		};
		Ok(Mixer { apps, outputs })
	}

	/// Start watching the mixer and call `on_change` whenever something changes.
	/// Backends without change notifications rely on the periodic refresh instead.
	fn watch(&self, _on_change: Arc<dyn Fn() + Send + Sync>) {}
}

/// Create the backend for the current platform.
pub fn backend() -> Arc<dyn AudioBackend> {
	#[cfg(target_os = "linux")]
	return Arc::new(linux::PulseBackend::new());
	#[cfg(target_os = "windows")]
	return Arc::new(windows::WasapiBackend::new());
	#[cfg(target_os = "macos")]
	return Arc::new(macos::CoreAudioBackend::new());
	#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
	return Arc::new(unsupported::UnsupportedBackend);
}

/// Group streams that belong to the same app and sort the result by display name.
/// Shared by backends that discover one entry per stream.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub(crate) fn group_streams(streams: Vec<AppStream>) -> Vec<AppStream> {
	let mut apps: Vec<AppStream> = Vec::new();
	for stream in streams {
		if let Some(app) = apps.iter_mut().find(|a| a.key == stream.key) {
			// The loudest stream represents the app; a single unmuted stream makes it unmuted.
			app.volume = app.volume.max(stream.volume);
			app.muted &= stream.muted;
			if app.output_id.is_none() {
				app.output_id = stream.output_id;
			}
			for name in stream.icon.names {
				if !app.icon.names.contains(&name) {
					app.icon.names.push(name);
				}
			}
			if app.icon.exe_path.is_none() {
				app.icon.exe_path = stream.icon.exe_path;
			}
			for name in stream.reported {
				if !app.reported.contains(&name) {
					app.reported.push(name);
				}
			}
			for pid in stream.pids {
				if !app.pids.contains(&pid) {
					app.pids.push(pid);
				}
			}
		} else {
			apps.push(stream);
		}
	}
	apps.sort_by(|a, b| {
		a.name
			.to_lowercase()
			.cmp(&b.name.to_lowercase())
			.then(a.key.cmp(&b.key))
	});
	apps
}

#[cfg(test)]
mod tests {
	use super::*;

	fn stream(key: &str, name: &str, volume: Volume, muted: bool) -> AppStream {
		AppStream {
			key: key.into(),
			name: name.into(),
			icon: IconHint {
				names: vec![key.into()],
				exe_path: None,
				may_change: false,
				window: None,
			},
			volume,
			muted,
			output_id: None,
			reported: Vec::new(),
			pids: Vec::new(),
			app_id: None,
		}
	}

	#[test]
	fn device_entries_start_with_the_default_output() {
		let level = |id: &str, name: &str, is_default| DeviceLevel {
			id: id.into(),
			name: name.into(),
			volume: 0.5,
			muted: false,
			kind: DeviceKind::Speakers,
			is_default,
		};
		let entries = device_entries(
			Flow::Output,
			vec![
				level("b", "Speakers", false),
				level("a", "Headphones", true),
			],
		);
		let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
		assert_eq!(keys, ["output:default", "output:a", "output:b"]);
		assert_eq!(entries[0].name, "Headphones");
		assert!(entries.iter().all(|e| is_device_key(&e.key)));
		assert!(is_default_device_key("output:default"));
		let mics = device_entries(Flow::Input, vec![level("m", "Mic", true)]);
		assert_eq!(mics[0].key, "input:default");
		assert_eq!(Flow::of_key("input:m"), Some(Flow::Input));
		assert!(!is_device_key("firefox"));
		assert!(!is_default_device_key("input:m"));
	}

	#[test]
	fn long_window_titles_give_way_to_the_app_name() {
		assert_eq!(
			window_name("Minecraft* Forge 1.20.1").as_deref(),
			Some("Minecraft* Forge 1.20.1")
		);
		let page =
			"Le duo qu’on n’a PAS VU VENIR - Anyme et Gilbert Montagné - YouTube — Zen Browser";
		assert_eq!(window_name(page), None);
	}

	#[test]
	fn device_kinds_from_names() {
		let kind = DeviceKind::from_name;
		assert_eq!(
			kind("Navi 21/23 HDMI/DP Audio Controller Stéréo numérique (HDMI)"),
			Some(DeviceKind::Display)
		);
		assert_eq!(
			kind("USB Audio Front Headphones"),
			Some(DeviceKind::Headphones)
		);
		assert_eq!(
			kind("CABLE Input (VB-Audio Virtual Cable)"),
			Some(DeviceKind::Virtual)
		);
		assert_eq!(kind("USB Audio Speakers"), Some(DeviceKind::Speakers));
		assert_eq!(kind("GoXLR System"), None);
		assert_eq!(DeviceKind::bluetooth("AirPods Pro"), DeviceKind::Headphones);
		assert_eq!(DeviceKind::bluetooth("JBL Boombox 3"), DeviceKind::Speakers);
	}

	#[test]
	fn groups_streams_of_the_same_app() {
		let apps = group_streams(vec![
			stream("firefox", "Firefox", 0.4, true),
			stream("discord", "Discord", 1.0, false),
			stream("firefox", "Firefox", 0.8, false),
		]);
		assert_eq!(apps.len(), 2);
		assert_eq!(apps[0].key, "discord");
		assert_eq!(apps[1].key, "firefox");
		assert_eq!(apps[1].volume, 0.8);
		assert!(!apps[1].muted);
	}
}
