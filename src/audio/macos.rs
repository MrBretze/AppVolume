//! macOS backend: output devices through the Core Audio HAL (`AudioObject*` calls).
//!
//! macOS has no per-application mixer ([`AudioBackend::per_app`] is false), so every dial
//! is in Device mode: it controls the default output or input, or one device (see
//! [`super::device_entries`]). The default device's output mode changes the default
//! device.
//!
//! Each device's icon shows its kind (speakers, headphones, display, AirPlay, virtual),
//! from its transport type, the built-in output's data source and its name.
//!
//! Per-application volume would need Core Audio process taps (macOS 14.2+) or a virtual
//! audio driver.

use super::{
	AppStream, AudioBackend, AudioError, AudioResult, DeviceKind, DeviceLevel, Flow, OutputDevice,
	Volume,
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
	kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
	kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMain, kAudioObjectPropertyName,
	kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
	kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFRetained, CFString};

/// `kAudioHardwarePropertyRunLoop` ('rnlp'), declared in the deprecated part of the
/// headers: setting it to NULL makes the HAL deliver notifications on its own thread
/// instead of the main run loop, which this process never runs.
const PROPERTY_RUN_LOOP: AudioObjectPropertySelector = 0x726e_6c70;

const SYSTEM_OBJECT: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

/// Data source of the built-in output when headphones are plugged in ('hdpn').
const DATA_SOURCE_HEADPHONES: u32 = 0x6864_706e;

/// What a device is, from its transport type, the built-in output's data source and its name.
// Core Audio constants keep their C names.
#[allow(non_upper_case_globals)]
fn device_kind(transport: u32, data_source: Option<u32>, name: &str) -> DeviceKind {
	match transport {
		kAudioDeviceTransportTypeHDMI | kAudioDeviceTransportTypeDisplayPort => DeviceKind::Display,
		kAudioDeviceTransportTypeAirPlay => DeviceKind::AirPlay,
		kAudioDeviceTransportTypeVirtual | kAudioDeviceTransportTypeAggregate => {
			DeviceKind::Virtual
		}
		kAudioDeviceTransportTypeBluetooth | kAudioDeviceTransportTypeBluetoothLE => {
			DeviceKind::bluetooth(name)
		}
		kAudioDeviceTransportTypeBuiltIn if data_source == Some(DATA_SOURCE_HEADPHONES) => {
			DeviceKind::Headphones
		}
		_ => match DeviceKind::from_name(name) {
			Some(DeviceKind::Headphones) => DeviceKind::Headphones,
			_ => DeviceKind::Speakers,
		},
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

/// The property scope of a flow's streams and controls.
fn scope(flow: Flow) -> AudioObjectPropertyScope {
	match flow {
		Flow::Output => kAudioObjectPropertyScopeOutput,
		Flow::Input => kAudioObjectPropertyScopeInput,
	}
}

/// The system property holding the default device of a flow.
fn default_selector(flow: Flow) -> AudioObjectPropertySelector {
	match flow {
		Flow::Output => kAudioHardwarePropertyDefaultOutputDevice,
		Flow::Input => kAudioHardwarePropertyDefaultInputDevice,
	}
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

/// Elements of `selector` that a device lets us set in `scope`: the main element when it
/// has one, otherwise its stereo channels (many USB devices only have per-channel volume).
fn controls(
	device: AudioObjectID,
	scope: AudioObjectPropertyScope,
	selector: AudioObjectPropertySelector,
) -> Vec<u32> {
	let main = address(selector, scope, kAudioObjectPropertyElementMain);
	if has(device, main) && settable(device, main) {
		return vec![kAudioObjectPropertyElementMain];
	}
	let stereo = get::<[u32; 2]>(
		device,
		address(kAudioDevicePropertyPreferredChannelsForStereo, scope, 0),
	)
	.unwrap_or([1, 2]);
	let mut channels: Vec<u32> = stereo
		.into_iter()
		.filter(|&channel| {
			let address = address(selector, scope, channel);
			has(device, address) && settable(device, address)
		})
		.collect();
	channels.dedup();
	channels
}

/// A device seen from one side: a device with both playback and capture (a headset) is
/// read once per flow.
struct Device {
	id: AudioObjectID,
	uid: String,
	name: String,
	flow: Flow,
}

impl Device {
	/// `None` when the device has no stream of that flow.
	fn read(id: AudioObjectID, flow: Flow) -> Option<Self> {
		let streams: Vec<AudioObjectID> =
			get_array(id, address(kAudioDevicePropertyStreams, scope(flow), 0));
		if streams.is_empty() {
			return None;
		}
		let uid = get_string(id, global(kAudioDevicePropertyDeviceUID))?;
		let name = get_string(id, global(kAudioObjectPropertyName)).unwrap_or_else(|| uid.clone());
		Some(Self {
			id,
			uid,
			name,
			flow,
		})
	}

	fn at(
		&self,
		selector: AudioObjectPropertySelector,
		element: AudioObjectPropertyElement,
	) -> AudioObjectPropertyAddress {
		address(selector, scope(self.flow), element)
	}

	fn controls(&self, selector: AudioObjectPropertySelector) -> Vec<u32> {
		controls(self.id, scope(self.flow), selector)
	}

	/// The loudest of the volume controls, or `None` when the device has none (HDMI, AirPlay…).
	fn volume(&self) -> Option<Volume> {
		self.controls(kAudioDevicePropertyVolumeScalar)
			.into_iter()
			.filter_map(|element| {
				get::<f32>(self.id, self.at(kAudioDevicePropertyVolumeScalar, element))
			})
			.reduce(f32::max)
	}

	fn muted(&self) -> bool {
		let elements = self.controls(kAudioDevicePropertyMute);
		!elements.is_empty()
			&& elements.into_iter().all(|element| {
				get::<u32>(self.id, self.at(kAudioDevicePropertyMute, element))
					.is_some_and(|m| m != 0)
			})
	}

	fn set_volume(&self, volume: Volume) -> AudioResult<()> {
		let elements = self.controls(kAudioDevicePropertyVolumeScalar);
		if elements.is_empty() {
			return Err(AudioError::Other(format!(
				"{} has no volume control",
				self.name
			)));
		}
		for element in elements {
			set(
				self.id,
				self.at(kAudioDevicePropertyVolumeScalar, element),
				volume.clamp(0.0, 1.0),
			)?;
		}
		Ok(())
	}

	fn set_muted(&self, muted: bool) -> AudioResult<()> {
		let elements = self.controls(kAudioDevicePropertyMute);
		if elements.is_empty() {
			return Err(AudioError::Other(format!("{} cannot be muted", self.name)));
		}
		for element in elements {
			set(
				self.id,
				self.at(kAudioDevicePropertyMute, element),
				u32::from(muted),
			)?;
		}
		Ok(())
	}

	fn kind(&self) -> DeviceKind {
		let transport = get::<u32>(self.id, global(kAudioDevicePropertyTransportType)).unwrap_or(0);
		let data_source = get::<u32>(
			self.id,
			self.at(
				kAudioDevicePropertyDataSource,
				kAudioObjectPropertyElementMain,
			),
		);
		let kind = device_kind(transport, data_source, &self.name);
		match self.flow {
			Flow::Output => kind,
			Flow::Input => kind.input(),
		}
	}
}

fn devices(flow: Flow) -> AudioResult<Vec<Device>> {
	let address = global(kAudioHardwarePropertyDevices);
	if !has(SYSTEM_OBJECT, address) {
		return Err(AudioError::Unavailable(
			"Core Audio has no device list".into(),
		));
	}
	let ids: Vec<AudioObjectID> = get_array(SYSTEM_OBJECT, address);
	Ok(ids
		.into_iter()
		.filter_map(|id| Device::read(id, flow))
		.collect())
}

fn default_device(flow: Flow) -> Option<AudioObjectID> {
	get::<AudioObjectID>(SYSTEM_OBJECT, global(default_selector(flow))).filter(|&id| id != 0)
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
	/// Properties already listened to: (device, selector, scope, element).
	listening: Mutex<HashSet<(AudioObjectID, u32, u32, u32)>>,
}

impl CoreAudioBackend {
	pub fn new() -> Self {
		Self::default()
	}

	fn listen(&self, object: AudioObjectID, mut address: AudioObjectPropertyAddress) {
		let Some(data) = *self.listener.lock().unwrap_or_else(|e| e.into_inner()) else {
			return;
		};
		let key = (object, address.mSelector, address.mScope, address.mElement);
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

	/// Watch the volume, mute and data source (headphones plugged in) of every listed
	/// device. Devices that appear later are picked up on the next refresh; removed devices
	/// keep a harmless listener.
	fn listen_to_devices(&self, devices: &[Device]) {
		for device in devices {
			for selector in [kAudioDevicePropertyVolumeScalar, kAudioDevicePropertyMute] {
				for element in device.controls(selector) {
					self.listen(device.id, device.at(selector, element));
				}
			}
			let data_source = device.at(
				kAudioDevicePropertyDataSource,
				kAudioObjectPropertyElementMain,
			);
			if has(device.id, data_source) {
				self.listen(device.id, data_source);
			}
		}
	}

	fn device(&self, flow: Flow, uid: &str) -> AudioResult<Device> {
		devices(flow)?
			.into_iter()
			.find(|d| d.uid == uid)
			.ok_or(AudioError::NotFound)
	}

	/// A device by UID, or the default one of `flow`.
	fn device_or_default(&self, flow: Flow, uid: Option<&str>) -> AudioResult<Device> {
		match uid {
			Some(uid) => self.device(flow, uid),
			None => {
				let id = default_device(flow).ok_or(AudioError::NotFound)?;
				Device::read(id, flow).ok_or(AudioError::NotFound)
			}
		}
	}
}

impl AudioBackend for CoreAudioBackend {
	/// No per-application mixer: see the module documentation.
	fn apps(&self) -> AudioResult<Vec<AppStream>> {
		Ok(Vec::new())
	}

	fn per_app(&self) -> bool {
		false
	}

	fn device_levels(&self, flow: Flow) -> AudioResult<Vec<DeviceLevel>> {
		let devices = devices(flow)?;
		self.listen_to_devices(&devices);
		let default = default_device(flow);
		Ok(devices
			.iter()
			.map(|d| DeviceLevel {
				id: d.uid.clone(),
				name: d.name.clone(),
				volume: d.volume().unwrap_or(1.0),
				muted: d.muted(),
				kind: d.kind(),
				is_default: Some(d.id) == default,
			})
			.collect())
	}

	fn set_device_volume(&self, flow: Flow, uid: Option<&str>, volume: Volume) -> AudioResult<()> {
		self.device_or_default(flow, uid)?.set_volume(volume)
	}

	fn set_device_muted(&self, flow: Flow, uid: Option<&str>, muted: bool) -> AudioResult<()> {
		self.device_or_default(flow, uid)?.set_muted(muted)
	}

	fn set_default_device(&self, flow: Flow, uid: &str) -> AudioResult<()> {
		let device = self.device(flow, uid)?;
		set(SYSTEM_OBJECT, global(default_selector(flow)), device.id)
	}

	fn outputs(&self) -> AudioResult<Vec<OutputDevice>> {
		let mut outputs: Vec<OutputDevice> = devices(Flow::Output)?
			.into_iter()
			.map(|d| OutputDevice {
				id: d.uid,
				name: d.name,
			})
			.collect();
		outputs.sort_by_key(|o| o.name.to_lowercase());
		Ok(outputs)
	}

	fn set_volume(&self, _app_key: &str, _volume: Volume) -> AudioResult<()> {
		Err(AudioError::NotFound)
	}

	fn set_muted(&self, _app_key: &str, _muted: bool) -> AudioResult<()> {
		Err(AudioError::NotFound)
	}

	fn move_to_output(&self, _app_key: &str, _output_id: &str) -> AudioResult<()> {
		Err(AudioError::NotFound)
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
		for flow in [Flow::Output, Flow::Input] {
			self.listen(SYSTEM_OBJECT, global(default_selector(flow)));
			if let Ok(devices) = devices(flow) {
				self.listen_to_devices(&devices);
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn picks_device_kinds() {
		use DeviceKind::*;
		assert_eq!(
			device_kind(kAudioDeviceTransportTypeHDMI, None, "LG UltraFine"),
			Display
		);
		assert_eq!(
			device_kind(kAudioDeviceTransportTypeBluetooth, None, "AirPods Pro"),
			Headphones
		);
		assert_eq!(
			device_kind(kAudioDeviceTransportTypeBluetooth, None, "JBL Boombox 3"),
			Speakers
		);
		assert_eq!(
			device_kind(
				kAudioDeviceTransportTypeBuiltIn,
				Some(DATA_SOURCE_HEADPHONES),
				"MacBook Pro Speakers"
			),
			Headphones
		);
		assert_eq!(
			device_kind(
				kAudioDeviceTransportTypeBuiltIn,
				None,
				"MacBook Pro Speakers"
			),
			Speakers
		);
		assert_eq!(device_kind(0, None, "USB Headset"), Headphones);
		assert_eq!(
			device_kind(kAudioDeviceTransportTypeVirtual, None, "BlackHole 2ch"),
			Virtual
		);
	}

	#[test]
	fn formats_four_char_codes() {
		assert_eq!(four_char_code(0x77686f3f), "who?");
		assert_eq!(four_char_code(-50), "-50");
	}
}
