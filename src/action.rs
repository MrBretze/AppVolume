//! The single action of the plugin: one per-application volume dial.

use crate::audio::is_device_key;
use crate::dial::{self, Dial};
use crate::state::{self, PLUGIN};

use openaction::*;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// Per-dial settings saved by OpenDeck.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
	/// Which app the dial controls: a chosen one, the focused one, or one from a list.
	pub mode: DialMode,
	/// Key of the app the dial controls (see [`crate::audio::AppStream::key`]). In list
	/// mode, the list entry the dial is on.
	pub app: Option<String>,
	/// Its display name, shown while the app is not playing.
	pub app_name: Option<String>,
	/// One application and Focused modes: apps this dial never goes to (unticked in the
	/// settings). Every other app, new ones included, is allowed.
	pub disabled_apps: Vec<ListedApp>,
	/// List mode: the apps a click goes through, in order.
	pub apps: Vec<ListedApp>,
	/// Device list mode: the devices a click goes through, in order (keys `output:…`,
	/// `input:…`, defaults included).
	pub device_list: Vec<ListedApp>,
	/// Device mode: key of the output device (`None`: the default output). In device list
	/// mode, the list entry the dial is on.
	pub device: Option<String>,
	/// Its name, shown while the device is missing.
	pub device_name: Option<String>,
	/// What a short click does in volume mode.
	pub click: ClickAction,
	/// How the icon changes when the dial switches apps.
	pub app_switch_effect: crate::animation::AppSwitchEffect,
	/// When the app stops playing (or the device is unplugged), switch to another one
	/// that plays, as a "next app" click would. Not in Focused mode.
	pub auto_switch: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DialMode {
	/// One app, chosen in the settings or with a click (automatic by position if none).
	#[default]
	Fixed,
	/// The app in the foreground; the last one that plays audio while the focused app
	/// does not. A click mutes.
	Focused,
	/// A click goes to the next app of [`Settings::apps`] that is playing.
	List,
	/// An output device: the default one, or [`Settings::device`]. With
	/// [`DialMode::DeviceList`], the only modes on macOS, which has no per-application mixer.
	Device,
	/// A click goes to the next device of [`Settings::device_list`] that is present.
	DeviceList,
}

/// An app (or device) of one of the lists of [`Settings`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListedApp {
	pub key: String,
	pub name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClickAction {
	/// Switch to the next app that is playing audio.
	#[default]
	NextApp,
	/// Mute / unmute the app.
	Mute,
}

/// Sent to the property inspector so it can list the apps and adapt its options.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InspectorState<'a> {
	event: &'static str,
	apps: Vec<InspectorApp<'a>>,
	/// Devices for Device mode: outputs then inputs, each with its default first (keys
	/// `output:…`, `input:…`).
	devices: Vec<InspectorApp<'a>>,
	/// The platform has a per-application mixer (false on macOS: Device mode only).
	per_app: bool,
	/// Highest volume the mixer accepts, in percent (100 on Windows, 150 on Linux).
	backend_max_volume: u32,
	/// The focused window is tracked: Focused mode works.
	focus_available: bool,
}

#[derive(Serialize)]
struct InspectorApp<'a> {
	key: &'a str,
	name: &'a str,
}

/// Property inspectors open now (see [`update_inspectors`]).
static INSPECTORS: Mutex<Vec<InstanceId>> = Mutex::new(Vec::new());
/// The state last sent to them, to send only changes.
static LAST_STATE: Mutex<Option<serde_json::Value>> = Mutex::new(None);

/// What the property inspector needs: apps, devices and platform abilities.
fn inspector_state() -> serde_json::Value {
	let apps = PLUGIN.apps();
	let state = InspectorState {
		event: "appList",
		apps: apps
			.iter()
			.filter(|a| !is_device_key(&a.key))
			.map(|a| InspectorApp {
				key: &a.key,
				name: crate::audio::display_name(&a.key, &a.name),
			})
			.collect(),
		devices: apps
			.iter()
			.filter(|a| is_device_key(&a.key))
			.map(|a| InspectorApp {
				key: &a.key,
				name: &a.name,
			})
			.collect(),
		per_app: PLUGIN.backend.per_app(),
		backend_max_volume: (PLUGIN.backend.max_volume() * 100.0).round() as u32,
		focus_available: crate::focus::available(),
	};
	serde_json::to_value(&state).unwrap_or_default()
}

async fn send_inspector_state(instance: &Instance, state: &serde_json::Value) {
	if let Err(error) = instance.send_to_property_inspector(state).await {
		log::warn!("Could not reach the property inspector: {error}");
	}
}

/// Send the open property inspectors the apps and devices when they changed (apps start
/// and stop playing, devices are plugged in), instead of having them ask over and over.
pub async fn update_inspectors() {
	let open = INSPECTORS.lock().unwrap_or_else(|e| e.into_inner()).clone();
	if open.is_empty() {
		return;
	}
	let state = inspector_state();
	{
		let mut last = LAST_STATE.lock().unwrap_or_else(|e| e.into_inner());
		if last.as_ref() == Some(&state) {
			return;
		}
		*last = Some(state.clone());
	}
	for id in open {
		if let Some(instance) = openaction::get_instance(id).await {
			send_inspector_state(&instance, &state).await;
		}
	}
}

/// Send the state to one inspector now (it just opened or asked).
async fn refresh_inspector(instance: &Instance) {
	let state = inspector_state();
	*LAST_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(state.clone());
	send_inspector_state(instance, &state).await;
}

pub struct AppVolumeAction;

#[async_trait]
impl Action for AppVolumeAction {
	const UUID: ActionUuid = "com.mrbretzel.appvolume.dial";
	type Settings = Settings;

	async fn will_appear(
		&self,
		instance: &Instance,
		settings: &Self::Settings,
	) -> OpenActionResult<()> {
		let slot = instance.coordinates.map(|c| c.column as usize).unwrap_or(0);
		log::info!(
			"Dial {} appeared (app: {:?})",
			instance.instance_id,
			settings.app
		);
		PLUGIN.dials.insert(
			instance.instance_id.clone(),
			Dial::new(settings, slot, PLUGIN.backend.per_app()),
		);
		state::request_redraw();
		Ok(())
	}

	async fn will_disappear(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
	) -> OpenActionResult<()> {
		log::debug!("Dial {} disappeared", instance.instance_id);
		PLUGIN.dials.remove(&instance.instance_id);
		INSPECTORS
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.retain(|id| id != &instance.instance_id);
		Ok(())
	}

	async fn dial_rotate(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
		ticks: i16,
		pressed: bool,
	) -> OpenActionResult<()> {
		log::debug!(
			"Dial {} rotate ticks={ticks} pressed={pressed}",
			instance.instance_id
		);
		dial::on_rotate(instance, ticks, pressed);
		Ok(())
	}

	async fn dial_down(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
	) -> OpenActionResult<()> {
		log::debug!("Dial {} down", instance.instance_id);
		dial::on_down(instance);
		Ok(())
	}

	async fn dial_up(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
	) -> OpenActionResult<()> {
		log::debug!("Dial {} up", instance.instance_id);
		dial::on_up(instance).await;
		Ok(())
	}

	async fn touch_tap(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
		position: (u16, u16),
		hold: bool,
	) -> OpenActionResult<()> {
		log::debug!(
			"Dial {} touch at {position:?} hold={hold}",
			instance.instance_id
		);
		dial::on_touch(instance, hold).await;
		Ok(())
	}

	async fn did_receive_settings(
		&self,
		instance: &Instance,
		settings: &Self::Settings,
	) -> OpenActionResult<()> {
		log::debug!("Dial {} settings: {settings:?}", instance.instance_id);
		if let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) {
			dial.apply_settings(settings);
		}
		state::request_redraw();
		Ok(())
	}

	async fn property_inspector_did_appear(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
	) -> OpenActionResult<()> {
		{
			let mut open = INSPECTORS.lock().unwrap_or_else(|e| e.into_inner());
			if !open.contains(&instance.instance_id) {
				open.push(instance.instance_id.clone());
			}
		}
		refresh_inspector(instance).await;
		Ok(())
	}

	async fn property_inspector_did_disappear(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
	) -> OpenActionResult<()> {
		INSPECTORS
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.retain(|id| id != &instance.instance_id);
		Ok(())
	}

	async fn send_to_plugin(
		&self,
		instance: &Instance,
		_settings: &Self::Settings,
		payload: &serde_json::Value,
	) -> OpenActionResult<()> {
		if payload["cmd"] == "getApps" {
			refresh_inspector(instance).await;
		}
		Ok(())
	}
}
