//! macOS backend: output devices through the Core Audio HAL (`AudioObject*` calls).
//!
//! macOS has no per-application mixer, so the "apps" a dial can pick are output devices:
//! - System ([`SYSTEM_KEY`]): whatever device is the default output. Its output mode
//!   changes the default output device.
//! - one entry per output device that has a volume control (key `device:<UID>`), for a
//!   dial that always controls the same device.
//!
//! Each entry's icon shows the kind of device (speakers, headphones, display, AirPlay,
//! virtual), from its transport type, the built-in output's data source and its name.
//!
//! Per-application volume would need Core Audio process taps (macOS 14.2+) or a virtual
//! audio driver.

use super::{
	AppStream, AudioBackend, AudioError, AudioResult, IconHint, OutputDevice, SYSTEM_KEY, Volume,
};

use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use objc2_core_audio::{
	AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
	AudioObjectHasProperty, AudioObjectID, AudioObjectIsPropertySettable,
	AudioObjectPropertyAddress, AudioObjectPropertyElement, AudioObjectPropertyScope,
	AudioObjectPropertySelector, AudioObjectSetPropertyData, kAudioDevicePropertyDataSource,
	kAudioDevicePropertyDeviceUID, kAudioDevicePropertyMute,
	kAudioDevicePropertyPreferredChannelsForStereo, kAudioDevicePropertyStreams,
	kAudioDevicePropertyTransportType, kAudioDevicePropertyVolumeScalar,
	kAudioDeviceTransportTypeAggregate, kAudioDeviceTransportTypeAirPlay,
	kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE,
	kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeDisplayPort,
	kAudioDeviceTransportTypeHDMI, kAudioDeviceTransportTypeVirtual,
	kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
	kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
	kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFRetained, CFString};

/// Prefix of the [`AppStream::key`] of a dial bound to one device; the device UID follows.
const DEVICE_PREFIX: &str = "device:";

/// `kAudioHardwarePropertyRunLoop` ('rnlp'), declared in the deprecated part of the
/// headers: setting it to NULL makes the HAL deliver notifications on its own thread
/// instead of the main run loop, which this process never runs.
const PROPERTY_RUN_LOOP: AudioObjectPropertySelector = 0x726e_6c70;

const SYSTEM_OBJECT: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

/// Data source of the built-in output when headphones are plugged in ('hdpn').
const DATA_SOURCE_HEADPHONES: u32 = 0x6864_706e;

/// Words in a device name that say it is worn (USB headsets, AirPods over Bluetooth…).
const HEADPHONE_WORDS: &[&str] = &[
	"headphone",
	"headset",
	"airpods",
	"buds",
	"casque",
	"écouteur",
	"ecouteur",
];

/// Words in a Bluetooth device name that say it is a loudspeaker, not headphones.
const SPEAKER_WORDS: &[&str] = &[
	"speaker",
	"enceinte",
	"soundlink",
	"homepod",
	"boom",
	"soundbar",
];

/// [`crate::icons::DEVICE_ICONS`] name for a device.
// Core Audio constants keep their C names.
#[allow(non_upper_case_globals)]
fn device_icon(transport: u32, data_source: Option<u32>, name: &str) -> &'static str {
	let name = name.to_lowercase();
	let says = |words: &[&str]| words.iter().any(|word| name.contains(word));
	match transport {
		kAudioDeviceTransportTypeHDMI | kAudioDeviceTransportTypeDisplayPort => "device-display",
		kAudioDeviceTransportTypeAirPlay => "device-airplay",
		kAudioDeviceTransportTypeVirtual | kAudioDeviceTransportTypeAggregate => "device-virtual",
		kAudioDeviceTransportTypeBluetooth | kAudioDeviceTransportTypeBluetoothLE => {
			if says(SPEAKER_WORDS) {
				"device-speakers"
			} else {
				"device-headphones"
			}
		}
		kAudioDeviceTransportTypeBuiltIn if data_source == Some(DATA_SOURCE_HEADPHONES) => {
			"device-headphones"
		}
		_ if says(HEADPHONE_WORDS) => "device-headphones",
		_ => "device-speakers",
	}
}

fn address(
	selector: AudioObjectPropertySelector,
	scope: AudioObjectPropertyScope,
	element: AudioObjectPropertyElement,
) -> AudioObjectPropertyAddress {
	AudioObjectPropertyAddress {
		mSelector: selector,
		mScope: scope,
		mElement: element,
	}
}

fn global(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
	address(
		selector,
		kAudioObjectPropertyScopeGlobal,
		kAudioObjectPropertyElementMain,
	)
}

fn output(
	selector: AudioObjectPropertySelector,
	element: AudioObjectPropertyElement,
) -> AudioObjectPropertyAddress {
	address(selector, kAudioObjectPropertyScopeOutput, element)
}

fn has(object: AudioObjectID, mut address: AudioObjectPropertyAddress) -> bool {
	// SAFETY: the address is a valid, initialized struct for the duration of the call.
	unsafe { AudioObjectHasProperty(object, NonNull::from(&mut address)) }
}

fn settable(object: AudioObjectID, mut address: AudioObjectPropertyAddress) -> bool {
	let mut settable = 0u8;
	// SAFETY: both pointers refer to live locals.
	let status = unsafe {
		AudioObjectIsPropertySettable(
			object,
			NonNull::from(&mut address),
			NonNull::from(&mut settable),
		)
	};
	status == 0 && settable != 0
}

/// Read a fixed-size property (`T` must be the property's plain C type).
fn get<T: Copy>(object: AudioObjectID, mut address: AudioObjectPropertyAddress) -> Option<T> {
	let mut value = MaybeUninit::<T>::uninit();
	let mut size = size_of::<T>() as u32;
	// SAFETY: `value` has room for `size` bytes; the HAL writes at most that much.
	let status = unsafe {
		AudioObjectGetPropertyData(
			object,
			NonNull::from(&mut address),
			0,
			std::ptr::null(),
			NonNull::from(&mut size),
			NonNull::new_unchecked(value.as_mut_ptr().cast::<c_void>()),
		)
	};
	// SAFETY: the HAL filled the whole value.
	(status == 0 && size as usize == size_of::<T>()).then(|| unsafe { value.assume_init() })
}

/// Read an array property, such as the device list.
fn get_array<T: Copy + Default>(
	object: AudioObjectID,
	mut address: AudioObjectPropertyAddress,
) -> Vec<T> {
	let mut size = 0u32;
	// SAFETY: pointers refer to live locals.
	let status = unsafe {
		AudioObjectGetPropertyDataSize(
			object,
			NonNull::from(&mut address),
			0,
			std::ptr::null(),
			NonNull::from(&mut size),
		)
	};
	let count = size as usize / size_of::<T>();
	if status != 0 || count == 0 {
		return Vec::new();
	}
	let mut values = vec![T::default(); count];
	let mut size = (count * size_of::<T>()) as u32;
	// SAFETY: `values` has room for `size` bytes; the HAL writes at most that much.
	let status = unsafe {
		AudioObjectGetPropertyData(
			object,
			NonNull::from(&mut address),
			0,
			std::ptr::null(),
			NonNull::from(&mut size),
			NonNull::new_unchecked(values.as_mut_ptr().cast::<c_void>()),
		)
	};
	if status != 0 {
		return Vec::new();
	}
	// The list may have shrunk between the two calls.
	values.truncate(size as usize / size_of::<T>());
	values
}

/// Read a `CFStringRef` property (name, UID). The HAL hands over a +1 reference.
fn get_string(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Option<String> {
	let pointer = get::<*const CFString>(object, address)?;
	// SAFETY: the HAL returns an owned (retained) CFString, released when dropped.
	let string = unsafe { CFRetained::from_raw(NonNull::new(pointer.cast_mut())?) };
	Some(string.to_string())
}

fn set<T: Copy>(
	object: AudioObjectID,
	mut address: AudioObjectPropertyAddress,
	value: T,
) -> AudioResult<()> {
	let mut value = value;
	// SAFETY: `value` is a live `T` of the size passed.
	let status = unsafe {
		AudioObjectSetPropertyData(
			object,
			NonNull::from(&mut address),
			0,
			std::ptr::null(),
			size_of::<T>() as u32,
			NonNull::from(&mut value).cast::<c_void>(),
		)
	};
	match status {
		0 => Ok(()),
		status => Err(AudioError::Other(format!(
			"Core Audio error {status} ({})",
			four_char_code(status)
		))),
	}
}

/// Core Audio errors are often four-character codes ('who?', '!dat'…).
fn four_char_code(status: i32) -> String {
	let bytes = status.to_be_bytes();
	if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
		String::from_utf8_lossy(&bytes).into_owned()
	} else {
		status.to_string()
	}
}

/// Elements of `selector` that a device lets us set on its output: the main element when it
/// has one, otherwise its stereo channels (many USB devices only have per-channel volume).
fn controls(device: AudioObjectID, selector: AudioObjectPropertySelector) -> Vec<u32> {
	let main = output(selector, kAudioObjectPropertyElementMain);
	if has(device, main) && settable(device, main) {
		return vec![kAudioObjectPropertyElementMain];
	}
	let stereo = get::<[u32; 2]>(
		device,
		output(kAudioDevicePropertyPreferredChannelsForStereo, 0),
	)
	.unwrap_or([1, 2]);
	let mut channels: Vec<u32> = stereo
		.into_iter()
		.filter(|&channel| {
			let address = output(selector, channel);
			has(device, address) && settable(device, address)
		})
		.collect();
	channels.dedup();
	channels
}

struct Device {
	id: AudioObjectID,
	uid: String,
	name: String,
}

impl Device {
	fn read(id: AudioObjectID) -> Option<Self> {
		let streams: Vec<AudioObjectID> = get_array(id, output(kAudioDevicePropertyStreams, 0));
		if streams.is_empty() {
			return None; // An input-only device.
		}
		let uid = get_string(id, global(kAudioDevicePropertyDeviceUID))?;
		let name = get_string(id, global(kAudioObjectPropertyName)).unwrap_or_else(|| uid.clone());
		Some(Self { id, uid, name })
	}

	/// The loudest of the volume controls, or `None` when the device has none (HDMI, AirPlay…).
	fn volume(&self) -> Option<Volume> {
		controls(self.id, kAudioDevicePropertyVolumeScalar)
			.into_iter()
			.filter_map(|element| {
				get::<f32>(self.id, output(kAudioDevicePropertyVolumeScalar, element))
			})
			.reduce(f32::max)
	}

	fn muted(&self) -> bool {
		let elements = controls(self.id, kAudioDevicePropertyMute);
		!elements.is_empty()
			&& elements.into_iter().all(|element| {
				get::<u32>(self.id, output(kAudioDevicePropertyMute, element))
					.is_some_and(|m| m != 0)
			})
	}

	fn set_volume(&self, volume: Volume) -> AudioResult<()> {
		let elements = controls(self.id, kAudioDevicePropertyVolumeScalar);
		if elements.is_empty() {
			return Err(AudioError::Other(format!(
				"{} has no volume control",
				self.name
			)));
		}
		for element in elements {
			set(
				self.id,
				output(kAudioDevicePropertyVolumeScalar, element),
				volume.clamp(0.0, 1.0),
			)?;
		}
		Ok(())
	}

	fn set_muted(&self, muted: bool) -> AudioResult<()> {
		let elements = controls(self.id, kAudioDevicePropertyMute);
		if elements.is_empty() {
			return Err(AudioError::Other(format!("{} cannot be muted", self.name)));
		}
		for element in elements {
			set(
				self.id,
				output(kAudioDevicePropertyMute, element),
				u32::from(muted),
			)?;
		}
		Ok(())
	}

	fn icon(&self) -> &'static str {
		let transport = get::<u32>(self.id, global(kAudioDevicePropertyTransportType)).unwrap_or(0);
		let data_source = get::<u32>(
			self.id,
			output(
				kAudioDevicePropertyDataSource,
				kAudioObjectPropertyElementMain,
			),
		);
		device_icon(transport, data_source, &self.name)
	}

	fn stream(&self, key: String, name: String) -> AppStream {
		AppStream {
			key,
			name,
			icon: IconHint {
				names: vec![self.icon().to_owned()],
				exe_path: None,
				may_change: true,
			},
			volume: self.volume().unwrap_or(1.0),
			muted: self.muted(),
			output_id: Some(self.uid.clone()),
			reported: vec![self.name.clone(), self.uid.clone()],
		}
	}
}

fn devices() -> AudioResult<Vec<Device>> {
	let address = global(kAudioHardwarePropertyDevices);
	if !has(SYSTEM_OBJECT, address) {
		return Err(AudioError::Unavailable(
			"Core Audio has no device list".into(),
		));
	}
	let ids: Vec<AudioObjectID> = get_array(SYSTEM_OBJECT, address);
	Ok(ids.into_iter().filter_map(Device::read).collect())
}

fn default_output() -> Option<AudioObjectID> {
	get::<AudioObjectID>(
		SYSTEM_OBJECT,
		global(kAudioHardwarePropertyDefaultOutputDevice),
	)
	.filter(|&id| id != 0)
}

/// Called by the HAL on its notification thread. `data` is the leaked `on_change` box.
unsafe extern "C-unwind" fn on_property_change(
	_object: AudioObjectID,
	_count: u32,
	_addresses: NonNull<AudioObjectPropertyAddress>,
	data: *mut c_void,
) -> i32 {
	// SAFETY: `data` is the `Box<Callback>` leaked in `watch`, never freed.
	let callback = unsafe { &*data.cast::<Callback>() };
	callback();
	0
}

type Callback = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub struct CoreAudioBackend {
	/// Client data for the HAL listeners: a leaked `Box<Callback>`, set once by `watch`.
	listener: Mutex<Option<usize>>,
	/// Properties already listened to: (device, selector, element).
	listening: Mutex<HashSet<(AudioObjectID, u32, u32)>>,
}

impl CoreAudioBackend {
	pub fn new() -> Self {
		Self::default()
	}

	fn listen(&self, object: AudioObjectID, mut address: AudioObjectPropertyAddress) {
		let Some(data) = *self.listener.lock().unwrap_or_else(|e| e.into_inner()) else {
			return;
		};
		let key = (object, address.mSelector, address.mElement);
		if !self
			.listening
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.insert(key)
		{
			return;
		}
		// SAFETY: the callback data outlives the process (leaked box).
		let status = unsafe {
			AudioObjectAddPropertyListener(
				object,
				NonNull::from(&mut address),
				Some(on_property_change),
				data as *mut c_void,
			)
		};
		if status != 0 {
			log::debug!(
				"Could not watch Core Audio property: {}",
				four_char_code(status)
			);
		}
	}

	/// Watch the volume, mute and data source (headphones plugged in) of every listed device. Devices that appear later are
	/// picked up on the next refresh; removed devices keep a harmless listener.
	fn listen_to_devices(&self, devices: &[Device]) {
		for device in devices {
			for selector in [kAudioDevicePropertyVolumeScalar, kAudioDevicePropertyMute] {
				for element in controls(device.id, selector) {
					self.listen(device.id, output(selector, element));
				}
			}
			let data_source = output(
				kAudioDevicePropertyDataSource,
				kAudioObjectPropertyElementMain,
			);
			if has(device.id, data_source) {
				self.listen(device.id, data_source);
			}
		}
	}

	fn device(&self, uid: &str) -> AudioResult<Device> {
		devices()?
			.into_iter()
			.find(|d| d.uid == uid)
			.ok_or(AudioError::NotFound)
	}

	/// The device an app key controls.
	fn device_for(&self, app_key: &str) -> AudioResult<Device> {
		if app_key == SYSTEM_KEY {
			let id = default_output().ok_or(AudioError::NotFound)?;
			Device::read(id).ok_or(AudioError::NotFound)
		} else if let Some(uid) = app_key.strip_prefix(DEVICE_PREFIX) {
			self.device(uid)
		} else {
			Err(AudioError::NotFound)
		}
	}
}

impl AudioBackend for CoreAudioBackend {
	fn apps(&self) -> AudioResult<Vec<AppStream>> {
		let devices = devices()?;
		self.listen_to_devices(&devices);
		let mut apps = Vec::new();
		let default = default_output();
		if let Some(device) = devices.iter().find(|d| Some(d.id) == default) {
			apps.push(device.stream(SYSTEM_KEY.to_owned(), device.name.clone()));
		}
		let mut named: Vec<AppStream> = devices
			.iter()
			.filter(|d| d.volume().is_some())
			.map(|d| d.stream(format!("{DEVICE_PREFIX}{}", d.uid), d.name.clone()))
			.collect();
		named.sort_by_key(|a| a.name.to_lowercase());
		apps.extend(named);
		Ok(apps)
	}

	fn outputs(&self) -> AudioResult<Vec<OutputDevice>> {
		let mut outputs: Vec<OutputDevice> = devices()?
			.into_iter()
			.map(|d| OutputDevice {
				id: d.uid,
				name: d.name,
			})
			.collect();
		outputs.sort_by_key(|o| o.name.to_lowercase());
		Ok(outputs)
	}

	fn set_volume(&self, app_key: &str, volume: Volume) -> AudioResult<()> {
		self.device_for(app_key)?.set_volume(volume)
	}

	fn set_muted(&self, app_key: &str, muted: bool) -> AudioResult<()> {
		self.device_for(app_key)?.set_muted(muted)
	}

	/// Only System can be routed: it makes the device the default output.
	fn move_to_output(&self, app_key: &str, output_id: &str) -> AudioResult<()> {
		if app_key != SYSTEM_KEY {
			return Err(AudioError::Other(
				"only System can change output on macOS".into(),
			));
		}
		let device = self.device(output_id)?;
		set(
			SYSTEM_OBJECT,
			global(kAudioHardwarePropertyDefaultOutputDevice),
			device.id,
		)
	}

	fn max_volume(&self) -> Volume {
		1.0
	}

	fn watch(&self, on_change: Arc<dyn Fn() + Send + Sync>) {
		{
			let mut listener = self.listener.lock().unwrap_or_else(|e| e.into_inner());
			if listener.is_some() {
				return;
			}
			let data: Box<Callback> = Box::new(on_change);
			*listener = Some(Box::into_raw(data) as usize);
		}
		// Notifications on the HAL's own thread (see PROPERTY_RUN_LOOP).
		if let Err(error) = set(
			SYSTEM_OBJECT,
			global(PROPERTY_RUN_LOOP),
			std::ptr::null::<c_void>(),
		) {
			log::debug!("Could not detach Core Audio notifications: {error}");
		}
		self.listen(SYSTEM_OBJECT, global(kAudioHardwarePropertyDevices));
		self.listen(
			SYSTEM_OBJECT,
			global(kAudioHardwarePropertyDefaultOutputDevice),
		);
		if let Ok(devices) = devices() {
			self.listen_to_devices(&devices);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn picks_device_icons() {
		assert_eq!(
			device_icon(kAudioDeviceTransportTypeHDMI, None, "LG UltraFine"),
			"device-display"
		);
		assert_eq!(
			device_icon(kAudioDeviceTransportTypeBluetooth, None, "AirPods Pro"),
			"device-headphones"
		);
		assert_eq!(
			device_icon(kAudioDeviceTransportTypeBluetooth, None, "JBL Boombox 3"),
			"device-speakers"
		);
		assert_eq!(
			device_icon(
				kAudioDeviceTransportTypeBuiltIn,
				Some(DATA_SOURCE_HEADPHONES),
				"MacBook Pro Speakers"
			),
			"device-headphones"
		);
		assert_eq!(
			device_icon(
				kAudioDeviceTransportTypeBuiltIn,
				None,
				"MacBook Pro Speakers"
			),
			"device-speakers"
		);
		assert_eq!(device_icon(0, None, "USB Headset"), "device-headphones");
		assert_eq!(
			device_icon(kAudioDeviceTransportTypeVirtual, None, "BlackHole 2ch"),
			"device-virtual"
		);
		for icon in ["device-display", "device-airplay", "device-virtual"] {
			assert!(
				crate::icons::DEVICE_ICONS
					.iter()
					.any(|(name, _)| *name == icon)
			);
		}
	}

	#[test]
	fn formats_four_char_codes() {
		assert_eq!(four_char_code(0x77686f3f), "who?");
		assert_eq!(four_char_code(-50), "-50");
	}
}
