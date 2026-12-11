//! Change notifications from the Windows audio stack: a volume changed in the Windows
//! mixer, an app that starts playing or a device plugged in reach the dials at once,
//! instead of at the next periodic refresh.
//!
//! The callbacks only signal. Microsoft documents deadlocks when a callback calls the
//! audio API, so one thread holds every registration and, when told, looks again for
//! devices and sessions to watch.

use super::{device_id, devices, endpoint_volume, enumerator, init_com, take_co_string};
use crate::audio::Flow;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::{
	IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
	AUDIO_VOLUME_NOTIFICATION_DATA, AudioSessionDisconnectReason, AudioSessionState, DEVICE_STATE,
	EDataFlow, ERole, IAudioSessionControl, IAudioSessionControl2, IAudioSessionEvents,
	IAudioSessionEvents_Impl, IAudioSessionManager2, IAudioSessionNotification,
	IAudioSessionNotification_Impl, IMMNotificationClient, IMMNotificationClient_Impl,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::core::{BOOL, GUID, Interface, PCWSTR, Ref, implement};

type Callback = Arc<dyn Fn() + Send + Sync>;

/// Time to let a burst of notifications (a device plugged in) settle before looking again.
const SETTLE: Duration = Duration::from_millis(100);

/// What the callbacks do: tell the plugin something changed, and for new or gone devices
/// and sessions, ask the watcher thread to look again.
#[derive(Clone)]
struct Signal {
	on_change: Callback,
	rescan: mpsc::Sender<()>,
}

impl Signal {
	fn changed(&self) {
		(self.on_change)();
	}

	fn rescan(&self) {
		let _ = self.rescan.send(());
		(self.on_change)();
	}
}

pub fn start(on_change: Callback) {
	let spawned = std::thread::Builder::new()
		.name("audio-events".into())
		.spawn(move || {
			init_com();
			if let Err(error) = watch(on_change) {
				log::warn!("No audio change notifications ({error}): the mixer is read every 2 s");
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the audio notification thread: {error}");
	}
}

fn watch(on_change: Callback) -> Result<(), String> {
	let (rescan, requests) = mpsc::channel();
	let signal = Signal { on_change, rescan };
	let enumerator = enumerator().map_err(|e| e.to_string())?;
	let device_events: IMMNotificationClient = DeviceEvents(signal.clone()).into();
	// SAFETY: COM call on a valid interface; the callback stays registered (and alive)
	// for the life of the plugin.
	unsafe { enumerator.RegisterEndpointNotificationCallback(&device_events) }
		.map_err(|e| e.to_string())?;
	log::info!("Watching the Windows audio devices and sessions");
	let mut watched = Watched::new(signal);
	loop {
		watched.sync();
		if requests.recv().is_err() {
			return Ok(());
		}
		std::thread::sleep(SETTLE);
		while requests.try_recv().is_ok() {}
	}
}

/// The registrations, kept so that they can be undone when their device or session goes.
struct Watched {
	signal: Signal,
	/// Volume of every device (outputs and microphones), by device id.
	endpoints: HashMap<String, (IAudioEndpointVolume, IAudioEndpointVolumeCallback)>,
	/// Session managers of the outputs (new sessions), by device id.
	managers: HashMap<String, (IAudioSessionManager2, IAudioSessionNotification)>,
	/// Sessions (volume, mute, state), by instance identifier.
	sessions: HashMap<String, (IAudioSessionControl, IAudioSessionEvents)>,
}

impl Watched {
	fn new(signal: Signal) -> Self {
		Self {
			signal,
			endpoints: HashMap::new(),
			managers: HashMap::new(),
			sessions: HashMap::new(),
		}
	}

	/// Watch the devices and sessions that appeared; stop watching those that went.
	fn sync(&mut self) {
		let mut devices_seen = HashSet::new();
		let mut sessions_seen = HashSet::new();
		for flow in [Flow::Output, Flow::Input] {
			for device in devices(flow).unwrap_or_default() {
				let Ok(id) = device_id(&device) else {
					continue;
				};
				devices_seen.insert(id.clone());
				if !self.endpoints.contains_key(&id)
					&& let Ok(endpoint) = endpoint_volume(&device)
				{
					let events: IAudioEndpointVolumeCallback =
						EndpointEvents(self.signal.clone()).into();
					// SAFETY: COM call on a valid interface; `events` is kept until
					// unregistered.
					if unsafe { endpoint.RegisterControlChangeNotify(&events) }.is_ok() {
						self.endpoints.insert(id.clone(), (endpoint, events));
					}
				}
				if flow == Flow::Input {
					continue;
				}
				if !self.managers.contains_key(&id) {
					// SAFETY: COM calls on valid interfaces; `events` is kept until
					// unregistered.
					unsafe {
						if let Ok(manager) =
							device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
						{
							let events: IAudioSessionNotification =
								SessionCreated(self.signal.clone()).into();
							if manager.RegisterSessionNotification(&events).is_ok() {
								self.managers.insert(id.clone(), (manager, events));
							}
						}
					}
				}
				if let Some(manager) = self.managers.get(&id).map(|(m, _)| m.clone()) {
					self.sync_sessions(&manager, &mut sessions_seen);
				}
			}
		}
		// SAFETY (all three): COM calls on the interfaces registered above.
		self.endpoints.retain(|id, (endpoint, events)| {
			let keep = devices_seen.contains(id);
			if !keep {
				let _ = unsafe { endpoint.UnregisterControlChangeNotify(&*events) };
			}
			keep
		});
		self.managers.retain(|id, (manager, events)| {
			let keep = devices_seen.contains(id);
			if !keep {
				let _ = unsafe { manager.UnregisterSessionNotification(&*events) };
			}
			keep
		});
		self.sessions.retain(|id, (control, events)| {
			let keep = sessions_seen.contains(id);
			if !keep {
				let _ = unsafe { control.UnregisterAudioSessionNotification(&*events) };
			}
			keep
		});
	}

	/// Watch the sessions of one output that are not watched yet. Listing them also makes
	/// the manager report new sessions (it does not until listed once).
	fn sync_sessions(&mut self, manager: &IAudioSessionManager2, seen: &mut HashSet<String>) {
		// SAFETY: COM calls on valid interfaces; each `events` is kept until unregistered;
		// the identifier string is freed by take_co_string.
		unsafe {
			let Ok(list) = manager.GetSessionEnumerator() else {
				return;
			};
			for i in 0..list.GetCount().unwrap_or(0) {
				let Ok(control) = list.GetSession(i) else {
					continue;
				};
				let Some(instance) = control
					.cast::<IAudioSessionControl2>()
					.ok()
					.and_then(|c| c.GetSessionInstanceIdentifier().ok())
					.and_then(take_co_string)
				else {
					continue;
				};
				seen.insert(instance.clone());
				if self.sessions.contains_key(&instance) {
					continue;
				}
				let events: IAudioSessionEvents = SessionEvents(self.signal.clone()).into();
				if control.RegisterAudioSessionNotification(&events).is_ok() {
					self.sessions.insert(instance, (control, events));
				}
			}
		}
	}
}

/// Devices added, removed, enabled or made the default.
#[implement(IMMNotificationClient)]
struct DeviceEvents(Signal);

impl IMMNotificationClient_Impl for DeviceEvents_Impl {
	fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
		self.0.rescan();
		Ok(())
	}

	fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
		self.0.rescan();
		Ok(())
	}

	fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
		self.0.rescan();
		Ok(())
	}

	fn OnDefaultDeviceChanged(
		&self,
		_: EDataFlow,
		_: ERole,
		_: &PCWSTR,
	) -> windows::core::Result<()> {
		self.0.changed();
		Ok(())
	}

	fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
		Ok(())
	}
}

/// A new session on an output (an app starts playing).
#[implement(IAudioSessionNotification)]
struct SessionCreated(Signal);

impl IAudioSessionNotification_Impl for SessionCreated_Impl {
	fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
		self.0.rescan();
		Ok(())
	}
}

/// A session's volume, mute or state changed.
#[implement(IAudioSessionEvents)]
struct SessionEvents(Signal);

impl IAudioSessionEvents_Impl for SessionEvents_Impl {
	fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
		self.0.changed();
		Ok(())
	}

	fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
		Ok(())
	}

	fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> windows::core::Result<()> {
		self.0.changed();
		Ok(())
	}

	fn OnChannelVolumeChanged(
		&self,
		_: u32,
		_: *const f32,
		_: u32,
		_: *const GUID,
	) -> windows::core::Result<()> {
		Ok(())
	}

	fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> windows::core::Result<()> {
		Ok(())
	}

	fn OnStateChanged(&self, _: AudioSessionState) -> windows::core::Result<()> {
		self.0.rescan();
		Ok(())
	}

	fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> windows::core::Result<()> {
		self.0.rescan();
		Ok(())
	}
}

/// A device's volume or mute changed.
#[implement(IAudioEndpointVolumeCallback)]
struct EndpointEvents(Signal);

impl IAudioEndpointVolumeCallback_Impl for EndpointEvents_Impl {
	fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
		self.0.changed();
		Ok(())
	}
}
