//! Per-dial state and what pressing / turning a dial does.
//!
//! Volume mode: turn = volume, click = next app (of the list in list mode; mute in focused
//! mode), long press = output mode.
//! Output mode: turn = browse outputs, click = move the app there, long press = cancel.

use crate::action::{ClickAction, DialMode, ListedApp, Settings};
use crate::animation::{self, AppSwitchEffect, IconChange, Transition, Tween};
use crate::audio::{AppStream, Flow, is_default_device_key, is_device_key};
use crate::config;
use crate::marquee::Marquee;
use crate::render::Screen;
use crate::state::{self, PLUGIN};

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use openaction::{Instance, InstanceId};
use serde_json::{Map, Value, json};

/// Time between two frames of the "output changed" check animation.
const CONFIRM_FRAME: Duration = animation::FRAME;
/// Time a press must last before the hold ring shows, so that clicks do not flash it.
const HOLD_HINT: Duration = Duration::from_millis(150);
/// How long the "output changed" screen stays (animation, then the result held still).
const CONFIRM_DURATION: Duration = Duration::from_millis(1400);

static PRESS_IDS: AtomicU64 = AtomicU64::new(0);

/// "Output changed" screen shown after a successful output change.
pub struct Confirmation {
	pub output_name: String,
	/// A new default microphone, not an output.
	pub input: bool,
	started: Instant,
}

impl Confirmation {
	/// Index into the check animation frames.
	pub fn frame(&self) -> usize {
		let frame = self.started.elapsed().as_millis() / CONFIRM_FRAME.as_millis();
		(frame as usize).min(crate::icons::CHECK_FRAME_COUNT - 1)
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
	Volume,
	Output,
}

pub struct Dial {
	pub mode: Mode,
	/// How the dial picks its app (persisted in the action settings).
	dial_mode: DialMode,
	/// App chosen by the user, or the list entry the dial is on (persisted).
	app_key: Option<String>,
	app_name: Option<String>,
	/// Apps this dial never goes to.
	disabled: Vec<ListedApp>,
	/// List mode: the apps a click goes through.
	listed: Vec<ListedApp>,
	/// Device list mode: the devices a click goes through.
	listed_devices: Vec<ListedApp>,
	/// Device mode: the device chosen (`None`: the default output), and its name.
	device: Option<String>,
	device_name: Option<String>,
	/// The platform has a per-application mixer: without one (macOS), every dial is in
	/// Device mode.
	per_app: bool,
	click: ClickAction,
	app_switch_effect: AppSwitchEffect,
	/// See [`Settings::auto_switch`].
	auto_switch: bool,
	/// Since when the dial's app has not been playing, for [`switch_inactive_dials`].
	inactive_since: Option<Instant>,
	/// Which app to show while none was chosen, so dials start on different apps.
	default_slot: usize,
	/// Index into the output list while in output mode.
	pub output_cursor: usize,
	press: Option<Press>,
	last_input: Instant,
	/// Shown instead of the volume while set, for [`CONFIRM_DURATION`].
	pub confirm: Option<Confirmation>,
	/// Scene and icon of the last screen (see [`Screen::scene`]).
	scene: Option<String>,
	scene_icon: Option<String>,
	transition: Option<Transition>,
	/// Volume bar and mute dimming of the shown app.
	pub(crate) bar: Option<Tween>,
	pub(crate) mute: Option<Tween>,
	/// Feedback effects on the screen (limit, mute, output browsing).
	pub(crate) effects: animation::Effects,
	/// The name on the screen, when it is too long and scrolls.
	marquee: Option<Marquee>,
	/// When something on the screen moves next (see [`state::render_dials`]).
	pub(crate) next_frame: Option<Instant>,
	/// Image last sent for OpenDeck's window (`Some(None)`: the default one).
	pub(crate) sent_image: Option<Option<state::ActionImage>>,
	/// Layout and feedback values last sent to the device (see [`state::render_dials`]).
	pub(crate) sent_layout: Option<&'static str>,
	pub(crate) sent: Map<String, Value>,
}

struct Press {
	id: u64,
	started: Instant,
	/// The dial was turned while held: neither a click nor a long press.
	rotated: bool,
	long_fired: bool,
}

impl Dial {
	pub fn new(settings: &Settings, default_slot: usize, per_app: bool) -> Self {
		Self {
			mode: Mode::Volume,
			dial_mode: settings.mode,
			app_key: settings.app.clone(),
			app_name: settings.app_name.clone(),
			disabled: settings.disabled_apps.clone(),
			listed: settings.apps.clone(),
			listed_devices: settings.device_list.clone(),
			device: settings.device.clone(),
			device_name: settings.device_name.clone(),
			per_app,
			click: settings.click,
			app_switch_effect: settings.app_switch_effect,
			auto_switch: settings.auto_switch,
			inactive_since: None,
			default_slot,
			output_cursor: 0,
			press: None,
			last_input: Instant::now(),
			confirm: None,
			scene: None,
			scene_icon: None,
			transition: None,
			bar: None,
			mute: None,
			effects: animation::Effects::default(),
			marquee: None,
			next_frame: None,
			sent_image: None,
			sent_layout: None,
			sent: Map::new(),
		}
	}

	/// How the dial picks its app: always a device mode without a per-application mixer.
	fn dial_mode(&self) -> DialMode {
		match self.dial_mode {
			DialMode::Device | DialMode::DeviceList => self.dial_mode,
			_ if !self.per_app => DialMode::Device,
			mode => mode,
		}
	}

	/// List modes: the listed apps or devices, and the key of the entry the dial is on.
	fn list(&self) -> Option<(&[ListedApp], Option<&str>)> {
		match self.dial_mode() {
			DialMode::List => Some((&self.listed, self.app_key.as_deref())),
			DialMode::DeviceList => Some((&self.listed_devices, self.device.as_deref())),
			_ => None,
		}
	}

	/// The app is unticked in the dial's settings.
	fn is_disabled(&self, key: &str) -> bool {
		self.disabled.iter().any(|app| app.key == key)
	}

	/// The entries this dial's mode picks from: output devices in Device mode, the apps
	/// allowed on this dial otherwise (both come in the same list, see [`crate::audio::output_entries`]).
	fn pool<'a>(&self, entries: &'a [AppStream]) -> Vec<&'a AppStream> {
		let devices = matches!(self.dial_mode(), DialMode::Device | DialMode::DeviceList);
		entries
			.iter()
			.filter(|e| is_device_key(&e.key) == devices && !self.is_disabled(&e.key))
			.collect()
	}

	/// The app (or device) this dial controls, if it is currently playing (present).
	pub fn selected_app<'a>(&self, apps: &'a [AppStream]) -> Option<&'a AppStream> {
		match self.remembered_app(apps) {
			Some((key, _)) => apps.iter().find(|a| a.key == key),
			// A list mode with an empty list controls nothing.
			None if self.list().is_some() => None,
			// Automatic: a different app per dial position.
			None => {
				let pool = self.pool(apps);
				(!pool.is_empty()).then(|| pool[self.default_slot % pool.len()])
			}
		}
	}

	/// Key and display name of the app the dial is on, even when it is not playing.
	/// `None`: automatic (by position).
	pub fn remembered_app(&self, apps: &[AppStream]) -> Option<(String, String)> {
		match self.dial_mode() {
			DialMode::Device => {
				let key = self
					.device
					.clone()
					.unwrap_or_else(|| Flow::Output.default_key().to_owned());
				let name = apps
					.iter()
					.find(|a| a.key == key)
					.map(|a| a.name.clone())
					.or_else(|| self.device_name.clone())
					.unwrap_or_else(|| key.clone());
				Some((key, name))
			}
			DialMode::Fixed => {
				// A disabled app: automatic, until it is allowed again.
				let key = self.app_key.clone().filter(|key| !self.is_disabled(key))?;
				let name = self.app_name.clone().unwrap_or_else(|| key.clone());
				Some((key, name))
			}
			DialMode::Focused => PLUGIN.focused_app(|key| !self.is_disabled(key)),
			DialMode::List | DialMode::DeviceList => self.list_entry(apps).map(|entry| {
				// A default device is named after the device it currently is.
				let name = apps
					.iter()
					.find(|a| a.key == entry.key)
					.map_or_else(|| entry.name.clone(), |a| a.name.clone());
				(entry.key.clone(), name)
			}),
		}
	}

	/// List modes: the entry the dial is on, else the first one playing, else the first.
	fn list_entry(&self, apps: &[AppStream]) -> Option<&ListedApp> {
		let (listed, current) = self.list()?;
		let playing = |entry: &&ListedApp| apps.iter().any(|a| a.key == entry.key);
		listed
			.iter()
			.find(|entry| current == Some(entry.key.as_str()))
			.or_else(|| listed.iter().find(playing))
			.or_else(|| listed.first())
	}

	/// The entries of a list-mode dial with several, whose icons it shows in a grid.
	pub fn grid_keys(&self) -> Option<Vec<String>> {
		let (listed, _) = self.list()?;
		(listed.len() >= 2).then(|| {
			listed
				.iter()
				.take(crate::icons::GRID_MAX)
				.map(|entry| entry.key.clone())
				.collect()
		})
	}

	/// What a click does in volume mode: a Focused dial has no other app to go to.
	fn click_action(&self) -> ClickAction {
		match self.dial_mode() {
			DialMode::Focused => ClickAction::Mute,
			_ => self.click,
		}
	}

	/// Apps a "next app" click goes through, in order.
	fn cycle<'a>(&self, apps: &'a [AppStream]) -> Vec<&'a AppStream> {
		match self.list() {
			Some((listed, _)) => listed
				.iter()
				.filter_map(|entry| apps.iter().find(|a| a.key == entry.key))
				.collect(),
			None => self.pool(apps),
		}
	}

	/// Make `app` the dial's app (or device), as a click on "next app" does.
	fn choose(&mut self, app: &AppStream) {
		match self.dial_mode() {
			DialMode::Device => {
				self.device = Some(app.key.clone()).filter(|key| key != Flow::Output.default_key());
				self.device_name = Some(app.name.clone());
			}
			DialMode::DeviceList => {
				self.device = Some(app.key.clone());
				self.device_name = Some(app.name.clone());
			}
			_ => {
				self.app_key = Some(app.key.clone());
				self.app_name = Some(app.name.clone());
			}
		}
	}

	/// The dial was turned, pressed or touched.
	fn used(&mut self, now: Instant) {
		self.last_input = now;
		if let Some(marquee) = &mut self.marquee {
			marquee.restart(now);
		}
	}

	/// When the screen drawn at `now` changes by itself: the next frame while something
	/// moves, else the start of the hold ring or of a long name's scrolling. `None`: it
	/// stays as it is.
	pub fn next_change(&self, now: Instant) -> Option<Instant> {
		if self.is_moving(now) {
			return Some(now + animation::FRAME);
		}
		let hold_ring = self
			.press
			.as_ref()
			.filter(|p| !p.rotated && !p.long_fired)
			.map(|p| p.started + HOLD_HINT);
		let name = self
			.marquee
			.as_ref()
			.map(|m| now + m.next_change(now).max(animation::FRAME));
		hold_ring.into_iter().chain(name).min()
	}

	/// A transition, a glide, an effect, the hold ring or the check animation runs: frames
	/// every [`animation::FRAME`].
	pub fn is_moving(&self, now: Instant) -> bool {
		self.effects.running(now)
			|| self.hold_progress(now).is_some()
			|| self.confirm.is_some()
			|| self.transition.as_ref().is_some_and(|t| t.running(now))
			|| self.bar.as_ref().is_some_and(|t| t.running(now))
			|| self.mute.as_ref().is_some_and(|t| t.running(now))
	}

	/// How far the dial is held towards a long press, from 0 to 1: `None` before
	/// [`HOLD_HINT`] (a click), once turned or once the long press happened.
	fn hold_progress(&self, now: Instant) -> Option<f32> {
		let press = self
			.press
			.as_ref()
			.filter(|p| !p.rotated && !p.long_fired)?;
		let held = now
			.saturating_duration_since(press.started)
			.checked_sub(HOLD_HINT)?;
		let left = config::get().long_press().saturating_sub(HOLD_HINT);
		Some((held.as_secs_f32() / left.as_secs_f32().max(0.01)).min(1.0))
	}

	/// Draw the feedback effects (see [`animation::Effects`]) and the hold ring on the
	/// screen. Its `icon` stays plain: transitions and the image in OpenDeck's window use
	/// it.
	pub fn decorate(&self, screen: &mut Screen, now: Instant) {
		let hold = self.hold_progress(now);
		let transform = self.effects.icon_transform(now);
		if (hold.is_some() || transform.is_some())
			&& let Some(item) = screen.feedback.get_mut("app_icon")
		{
			let plain = item
				.get("value")
				.and_then(Value::as_str)
				.unwrap_or(item.as_str().unwrap_or(""));
			if let Some(icon) = crate::icons::from_data_url(plain) {
				let (scale, shift) = transform.unwrap_or((1.0, 0.0));
				let decorated = crate::icons::decorated_icon(&icon, scale, shift, hold);
				match item.as_object_mut() {
					Some(object) => {
						object.insert("value".into(), Value::String(decorated));
					}
					None => *item = Value::String(decorated),
				}
			}
		}
		if let Some(opacity) = self.effects.browse_opacity(now) {
			for key in ["output_line1", "output_line2"] {
				if let Some(object) = screen.feedback.get_mut(key).and_then(Value::as_object_mut) {
					object.insert("opacity".into(), json!(opacity));
				}
			}
		}
	}

	/// Put `name` on the screen's name line: as text when it fits (as `render` built it),
	/// else as a scrolling pixmap (see [`crate::marquee`]). `previous` is what
	/// [`Dial::take_marquee`] returned: the same name goes on from where it was.
	pub fn show_name(
		&mut self,
		screen: &mut Screen,
		name: &str,
		now: Instant,
		previous: Option<Marquee>,
	) {
		self.marquee = previous
			.filter(|marquee| marquee.shows(name))
			.or_else(|| Marquee::new(name, now));
		let Some(marquee) = &self.marquee else {
			return;
		};
		let line = marquee.frame(now);
		screen
			.feedback
			.insert("app_name".into(), json!({ "value": "" }));
		screen.feedback.insert(
			"app_name_scroll".into(),
			json!({ "value": line, "enabled": true }),
		);
	}

	/// The long name on the last screen: gone unless the next screen shows it again with
	/// [`Dial::show_name`].
	pub fn take_marquee(&mut self) -> Option<Marquee> {
		self.marquee.take()
	}

	/// End the "output changed" screen once it has been shown long enough.
	pub fn expire_confirmation(&mut self) {
		if self
			.confirm
			.as_ref()
			.is_some_and(|c| c.started.elapsed() >= CONFIRM_DURATION)
		{
			self.confirm = None;
		}
	}

	/// The frame to send now for the wanted screen `target`. Starts a transition when the
	/// scene changes, from what the device shows.
	pub fn frame(&mut self, mut target: Screen, now: Instant) -> Screen {
		animation::normalize(&mut target.feedback);
		if self.scene.as_deref() != Some(target.scene.as_str()) {
			if self.scene.is_some()
				&& let Some(layout) = self.sent_layout
				&& !self.sent.is_empty()
			{
				let icons = self.icon_change(&target);
				self.transition = Some(Transition::new(layout, self.sent.clone(), icons, now));
			}
			self.scene = Some(target.scene.clone());
		}
		self.scene_icon = target.icon.clone();
		match &self.transition {
			Some(transition) if transition.running(now) => transition.frame(target, now),
			_ => {
				self.transition = None;
				target
			}
		}
	}

	/// Old and new icons when the dial switches from one app's volume to another's.
	fn icon_change(&self, target: &Screen) -> Option<IconChange> {
		let is_volume = |scene: &str| scene.starts_with(state::VOLUME_SCENE);
		if !is_volume(self.scene.as_deref()?) || !is_volume(&target.scene) {
			return None;
		}
		let old = crate::icons::from_data_url(self.scene_icon.as_deref()?)?;
		let new = crate::icons::from_data_url(target.icon.as_deref()?)?;
		Some(IconChange {
			old,
			new,
			// In a grid only the highlight moves: the other effects would move every icon.
			effect: if self.grid_keys().is_some() {
				AppSwitchEffect::Crossfade
			} else {
				self.app_switch_effect
			},
		})
	}

	pub fn forget_sent(&mut self) {
		self.sent.clear();
		self.sent_layout = None;
	}

	/// Settings changed in the property inspector.
	pub fn apply_settings(&mut self, settings: &Settings) {
		self.dial_mode = settings.mode;
		self.app_key = settings.app.clone();
		self.app_name = settings.app_name.clone();
		self.disabled = settings.disabled_apps.clone();
		self.listed = settings.apps.clone();
		self.listed_devices = settings.device_list.clone();
		self.device = settings.device.clone();
		self.device_name = settings.device_name.clone();
		self.click = settings.click;
		self.app_switch_effect = settings.app_switch_effect;
		self.auto_switch = settings.auto_switch;
	}

	fn settings(&self) -> Settings {
		Settings {
			mode: self.dial_mode,
			app: self.app_key.clone(),
			app_name: self.app_name.clone(),
			disabled_apps: self.disabled.clone(),
			apps: self.listed.clone(),
			device_list: self.listed_devices.clone(),
			device: self.device.clone(),
			device_name: self.device_name.clone(),
			click: self.click,
			app_switch_effect: self.app_switch_effect,
			auto_switch: self.auto_switch,
		}
	}
}

pub fn on_rotate(instance: &Instance, ticks: i16, pressed: bool) {
	let apps = PLUGIN.apps();
	let routes = PLUGIN.routes();
	let volume_change = {
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return;
		};
		let outputs_len = dial
			.selected_app(&apps)
			.map_or(0, |app| routes.for_key(&app.key).len());
		dial.used(Instant::now());
		dial.confirm = None;
		let held = pressed || dial.press.is_some();
		if let Some(press) = dial.press.as_mut() {
			press.rotated = true;
		}
		match dial.mode {
			Mode::Volume => {
				let change = dial.selected_app(&apps).map(|app| {
					let config = config::get();
					let step = if held {
						config.fine_step
					} else {
						config.volume_step
					} as i32;
					let current = (app.volume * 100.0).round() as i32;
					let percent = current + i32::from(ticks) * step;
					// Turning further than 0 % or the maximum: the icon shakes.
					let max = PLUGIN.max_percent() as i32;
					if (ticks < 0 && current <= 0) || (ticks > 0 && current >= max) {
						dial.effects.bump(Instant::now());
					}
					log::debug!(
						"Volume {}: {:.0}% -> {}% (step {step})",
						app.key,
						app.volume * 100.0,
						percent.max(0)
					);
					(app.key.clone(), percent.max(0) as f32 / 100.0)
				});
				if change.is_none() {
					log::debug!("Rotate ignored: no app playing for this dial");
				}
				change
			}
			Mode::Output => {
				if outputs_len > 0 {
					let cursor = dial.output_cursor as i64 + i64::from(ticks);
					dial.output_cursor = cursor.rem_euclid(outputs_len as i64) as usize;
					dial.effects.browse(Instant::now());
				}
				log::debug!("Output cursor -> {}/{outputs_len}", dial.output_cursor + 1);
				None
			}
		}
	};
	if let Some((key, volume)) = volume_change {
		PLUGIN.set_volume(&key, volume);
	}
	state::request_redraw();
}

pub fn on_down(instance: &Instance) {
	let id = PRESS_IDS.fetch_add(1, Ordering::Relaxed);
	{
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return;
		};
		dial.used(Instant::now());
		dial.confirm = None;
		dial.press = Some(Press {
			id,
			started: Instant::now(),
			rotated: false,
			long_fired: false,
		});
	}
	state::request_redraw();

	// Fire the long press while the dial is still held, so the user sees the mode change.
	let instance_id = instance.instance_id.clone();
	tokio::spawn(async move {
		tokio::time::sleep(config::get().long_press()).await;
		let fire =
			PLUGIN
				.dials
				.get_mut(&instance_id)
				.is_some_and(|mut dial| match dial.press.as_mut() {
					Some(press) if press.id == id && !press.rotated => {
						press.long_fired = true;
						true
					}
					_ => false,
				});
		if fire && let Some(instance) = openaction::get_instance(instance_id).await {
			log::debug!("Long press on {}", instance.instance_id);
			on_long_press(&instance).await;
		}
	});
}

pub async fn on_up(instance: &Instance) {
	let press = PLUGIN
		.dials
		.get_mut(&instance.instance_id)
		.and_then(|mut dial| dial.press.take());
	match press {
		Some(press) if !press.rotated && !press.long_fired => {
			log::debug!("Click on {}", instance.instance_id);
			on_click(instance).await;
		}
		Some(press) => log::debug!(
			"Release ignored (rotated: {}, long press: {})",
			press.rotated,
			press.long_fired
		),
		None => log::debug!("Release without a press"),
	}
}

/// A tap on the dial's part of the touch strip: a short tap acts as a click, a held one
/// as a long press.
pub async fn on_touch(instance: &Instance, hold: bool) {
	let cancelled_confirmation =
		PLUGIN
			.dials
			.get_mut(&instance.instance_id)
			.is_some_and(|mut dial| {
				dial.used(Instant::now());
				dial.confirm.take().is_some()
			});
	if cancelled_confirmation {
		// Like the dial: input first ends the "output changed" screen.
		state::request_redraw();
		return;
	}
	if hold {
		on_long_press(instance).await;
	} else {
		on_click(instance).await;
	}
}

async fn on_click(instance: &Instance) {
	let (mode, click) = match PLUGIN.dials.get(&instance.instance_id) {
		Some(dial) => (dial.mode, dial.click_action()),
		None => return,
	};
	match (mode, click) {
		(Mode::Volume, ClickAction::NextApp) => select_next_app(instance).await,
		(Mode::Volume, ClickAction::Mute) => toggle_mute(instance).await,
		(Mode::Output, _) => apply_output(instance).await,
	}
}

async fn toggle_mute(instance: &Instance) {
	let apps = PLUGIN.apps();
	let target = PLUGIN
		.dials
		.get_mut(&instance.instance_id)
		.and_then(|mut dial| {
			let target = dial
				.selected_app(&apps)
				.map(|a| (a.key.clone(), !a.muted))?;
			dial.effects.pulse(Instant::now());
			Some(target)
		});
	let Some((key, muted)) = target else {
		log::debug!("Mute: no app playing for this dial");
		let _ = instance.show_alert().await;
		return;
	};
	log::debug!("Mute {key}: {muted}");
	let done = PLUGIN.set_muted(&key, muted);
	state::request_redraw();
	let instance_id = instance.instance_id.clone();
	tokio::spawn(async move {
		if done.await != Ok(true) {
			alert(instance_id).await;
		}
		PLUGIN.changed.notify_one();
	});
}

/// Show the host's warning sign on a dial.
async fn alert(instance_id: InstanceId) {
	if let Some(instance) = openaction::get_instance(instance_id).await {
		let _ = instance.show_alert().await;
	}
}

async fn on_long_press(instance: &Instance) {
	let apps = PLUGIN.apps();
	let routes = PLUGIN.routes();
	let entered = {
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return;
		};
		dial.last_input = Instant::now();
		match dial.mode {
			Mode::Output => {
				log::debug!("Output mode cancelled");
				dial.mode = Mode::Volume;
				true
			}
			Mode::Volume => match dial.selected_app(&apps) {
				// A dial bound to one device has nothing to route.
				Some(app) if is_device_key(&app.key) && !is_default_device_key(&app.key) => {
					log::debug!("Output mode refused: {} is one device", app.key);
					false
				}
				Some(app) => {
					let outputs = routes.for_key(&app.key);
					let current = app.output_id.as_deref();
					dial.output_cursor = outputs
						.iter()
						.position(|o| Some(o.id.as_str()) == current)
						.unwrap_or(0);
					log::debug!(
						"Output mode for {} (current output: {current:?}, {} outputs)",
						app.key,
						outputs.len()
					);
					dial.mode = Mode::Output;
					true
				}
				None => {
					log::debug!("Output mode refused: no app playing for this dial");
					false
				}
			},
		}
	};
	if entered {
		state::request_redraw();
	} else {
		let _ = instance.show_alert().await;
	}
}

async fn select_next_app(instance: &Instance) {
	let apps = PLUGIN.apps();
	let settings = {
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return;
		};
		let cycle = dial.cycle(&apps);
		if cycle.is_empty() {
			drop(dial);
			log::debug!("Next app: nothing is playing");
			let _ = instance.show_alert().await;
			return;
		}
		let current = dial.selected_app(&apps).map(|a| a.key.clone());
		let next = match cycle.iter().position(|a| Some(&a.key) == current.as_ref()) {
			Some(i) => (i + 1) % cycle.len(),
			None => 0,
		};
		let app = cycle[next];
		log::debug!("Next app: {} ({}/{})", app.key, next + 1, cycle.len());
		dial.choose(app);
		dial.settings()
	};
	if let Err(error) = instance.set_settings(&settings).await {
		log::warn!("Could not save the selected app: {error}");
	}
	state::request_redraw();
}

async fn apply_output(instance: &Instance) {
	let apps = PLUGIN.apps();
	let routes = PLUGIN.routes();
	let target = {
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return;
		};
		dial.mode = Mode::Volume;
		let app = dial.selected_app(&apps).map(|a| a.key.clone());
		let output = app
			.as_deref()
			.and_then(|key| routes.for_key(key).get(dial.output_cursor))
			.map(|o| (o.id.clone(), o.name.clone()));
		app.zip(output)
	};

	let Some((app_key, (output_id, output_name))) = target else {
		log::debug!("Apply output: no app or no output selected");
		state::request_redraw();
		let _ = instance.show_alert().await;
		return;
	};
	log::debug!("Moving {app_key} to {output_id}");
	let instance_id = instance.instance_id.clone();
	tokio::spawn(route(instance_id, app_key, output_id, output_name));
}

/// Move the app to the output, or make the device the default one, then confirm it on the
/// dial. Runs on its own: the audio server may take its time, and the dials must not wait.
async fn route(instance_id: InstanceId, app_key: String, output_id: String, output_name: String) {
	let backend = PLUGIN.backend.clone();
	let input = Flow::of_key(&app_key) == Some(Flow::Input);
	let result = tokio::task::spawn_blocking(move || {
		crate::audio::move_to_output(&*backend, &app_key, &output_id)
	})
	.await;
	match result {
		Ok(Ok(())) => {
			if let Some(mut dial) = PLUGIN.dials.get_mut(&instance_id) {
				dial.confirm = Some(Confirmation {
					output_name,
					input,
					started: Instant::now(),
				});
			}
		}
		Ok(Err(error)) => {
			log::warn!("Could not change the output: {error}");
			alert(instance_id).await;
		}
		Err(_) => log::error!("Output change task panicked"),
	}
	state::request_redraw();
	PLUGIN.changed.notify_one();
}

/// Leave output mode on dials that have been idle for a while.
/// How long a dial's app must stay silent before [`switch_inactive_dials`] moves it on,
/// so that a pause between two songs does not.
const AUTO_SWITCH_DELAY: Duration = Duration::from_secs(3);

impl Dial {
	/// Auto-switch: the entry to move to once the dial's app has been silent (or its device
	/// unplugged) for [`AUTO_SWITCH_DELAY`]: the first of its [`Dial::cycle`] that no other
	/// dial shows (`taken`), else the first.
	fn switch_target<'a>(
		&mut self,
		apps: &'a [AppStream],
		taken: &HashSet<String>,
		now: Instant,
	) -> Option<&'a AppStream> {
		let silent = self.auto_switch
			&& self.mode == Mode::Volume
			&& self.dial_mode() != DialMode::Focused
			&& self.selected_app(apps).is_none()
			&& self.remembered_app(apps).is_some();
		if !silent {
			self.inactive_since = None;
			return None;
		}
		let since = *self.inactive_since.get_or_insert(now);
		if now.saturating_duration_since(since) < AUTO_SWITCH_DELAY {
			return None;
		}
		let cycle = self.cycle(apps);
		let target = cycle
			.iter()
			.find(|a| !taken.contains(&a.key))
			.or(cycle.first())
			.copied()?;
		self.inactive_since = None;
		Some(target)
	}
}

/// Dials with the auto-switch option whose app stopped playing move to another one that
/// plays, and save it (see [`Settings::auto_switch`]).
pub async fn switch_inactive_dials() {
	let apps = PLUGIN.apps();
	let now = Instant::now();
	// Copy the ids first: never `get_mut` while iterating `PLUGIN.dials`.
	let ids: Vec<String> = PLUGIN.dials.iter().map(|d| d.key().clone()).collect();
	let mut taken: HashSet<String> = ids
		.iter()
		.filter_map(|id| {
			PLUGIN
				.dials
				.get(id)?
				.selected_app(&apps)
				.map(|a| a.key.clone())
		})
		.collect();
	let mut switched = Vec::new();
	for id in ids {
		let Some(mut dial) = PLUGIN.dials.get_mut(&id) else {
			continue;
		};
		if let Some(app) = dial.switch_target(&apps, &taken, now) {
			log::debug!(
				"Auto-switch {id}: {} stopped, now {}",
				dial.remembered_app(&apps)
					.map(|(k, _)| k)
					.unwrap_or_default(),
				app.key
			);
			taken.insert(app.key.clone());
			dial.choose(app);
			switched.push((id.clone(), dial.settings()));
		}
	}
	for (id, settings) in switched {
		if let Some(instance) = openaction::get_instance(id).await {
			if let Err(error) = instance.set_settings(&settings).await {
				log::warn!("Could not save the new app: {error}");
			}
			state::request_redraw();
		}
	}
}

pub fn expire_output_modes() {
	let timeout = config::get().output_timeout();
	for mut dial in PLUGIN.dials.iter_mut() {
		if dial.mode == Mode::Output && dial.press.is_none() && dial.last_input.elapsed() > timeout
		{
			log::debug!("Output mode timed out");
			dial.mode = Mode::Volume;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::audio::IconHint;

	fn app(key: &str) -> AppStream {
		AppStream {
			key: key.into(),
			name: key.into(),
			icon: IconHint::default(),
			volume: 1.0,
			muted: false,
			output_id: None,
			reported: Vec::new(),
			pids: Vec::new(),
			app_id: None,
		}
	}

	fn listed(keys: &[&str]) -> Vec<ListedApp> {
		keys.iter()
			.map(|k| ListedApp {
				key: (*k).into(),
				name: (*k).into(),
			})
			.collect()
	}

	#[test]
	fn list_mode_goes_through_listed_apps_that_play() {
		let apps = [app("discord"), app("firefox"), app("spotify")];
		let mut dial = Dial::new(
			&Settings {
				mode: DialMode::List,
				apps: listed(&["vlc", "spotify", "discord"]),
				..Settings::default()
			},
			0,
			true,
		);
		// Nothing chosen yet: the first listed app that plays.
		assert_eq!(dial.selected_app(&apps).unwrap().key, "spotify");
		// A click skips apps that are not listed or not playing.
		let cycle: Vec<&str> = dial.cycle(&apps).iter().map(|a| a.key.as_str()).collect();
		assert_eq!(cycle, ["spotify", "discord"]);
		// A listed app that stopped playing stays on screen as "not playing".
		dial.app_key = Some("vlc".into());
		assert!(dial.selected_app(&apps).is_none());
		assert_eq!(dial.remembered_app(&apps).unwrap().0, "vlc");
		// An empty list controls nothing, instead of an app by position.
		dial.listed.clear();
		assert!(dial.selected_app(&apps).is_none());
	}

	#[test]
	fn disabled_apps_are_skipped() {
		let apps = [app("discord"), app("firefox"), app("spotify")];
		let settings = Settings {
			app: Some("firefox".into()),
			disabled_apps: listed(&["discord", "firefox"]),
			..Settings::default()
		};
		let dial = Dial::new(&settings, 0, true);
		// The chosen app is disabled: automatic, among the allowed apps.
		assert_eq!(dial.selected_app(&apps).unwrap().key, "spotify");
		let cycle: Vec<&str> = dial.cycle(&apps).iter().map(|a| a.key.as_str()).collect();
		assert_eq!(cycle, ["spotify"]);
		// Kept when the dial saves its settings, with the chosen app.
		assert_eq!(dial.settings().disabled_apps, settings.disabled_apps);
		assert_eq!(dial.settings().app, settings.app);
		// Every app disabled: nothing to control.
		let settings = Settings {
			disabled_apps: listed(&["discord", "firefox", "spotify"]),
			..Settings::default()
		};
		assert!(Dial::new(&settings, 0, true).selected_app(&apps).is_none());
	}

	#[test]
	fn device_list_goes_through_listed_devices() {
		let mut speakers = app("output:default");
		speakers.name = "Speakers".into();
		let entries = [
			app("firefox"),
			speakers,
			app("output:hdmi"),
			app("input:default"),
		];
		let mut dial = Dial::new(
			&Settings {
				mode: DialMode::DeviceList,
				device_list: listed(&["input:default", "output:usb", "output:default"]),
				..Settings::default()
			},
			0,
			// Allowed without a per-application mixer (macOS).
			false,
		);
		assert_eq!(dial.selected_app(&entries).unwrap().key, "input:default");
		let cycle: Vec<&str> = dial
			.cycle(&entries)
			.iter()
			.map(|a| a.key.as_str())
			.collect();
		assert_eq!(cycle, ["input:default", "output:default"]);
		dial.choose(&entries[1]);
		// The default output is named after the device it is now.
		assert_eq!(
			dial.remembered_app(&entries),
			Some(("output:default".into(), "Speakers".into()))
		);
		assert_eq!(dial.grid_keys().unwrap().len(), 3);
	}

	#[test]
	fn silent_apps_switch_after_a_delay() {
		let apps = [app("discord"), app("spotify"), app("zen")];
		let settings = Settings {
			app: Some("vlc".into()),
			auto_switch: true,
			..Settings::default()
		};
		let mut dial = Dial::new(&settings, 0, true);
		let taken: HashSet<String> = ["discord".to_owned()].into();
		let now = Instant::now();
		// VLC stopped: nothing before the delay.
		assert!(dial.switch_target(&apps, &taken, now).is_none());
		let later = now + AUTO_SWITCH_DELAY;
		// Then the first app that no other dial shows.
		assert_eq!(
			dial.switch_target(&apps, &taken, later).unwrap().key,
			"spotify"
		);
		dial.choose(&apps[1]);
		assert_eq!(dial.selected_app(&apps).unwrap().key, "spotify");
		// A playing app does not move.
		assert!(
			dial.switch_target(&apps, &taken, later + AUTO_SWITCH_DELAY)
				.is_none()
		);

		// Without the option, or in Focused mode, the dial stays.
		for settings in [
			Settings {
				app: Some("vlc".into()),
				..Settings::default()
			},
			Settings {
				mode: DialMode::Focused,
				auto_switch: true,
				..Settings::default()
			},
		] {
			let mut dial = Dial::new(&settings, 0, true);
			dial.switch_target(&apps, &taken, now);
			assert!(dial.switch_target(&apps, &taken, later).is_none());
		}
	}

	#[test]
	fn focused_dials_mute_on_click() {
		let mut dial = Dial::new(&Settings::default(), 0, true);
		assert_eq!(dial.click_action(), ClickAction::NextApp);
		dial.dial_mode = DialMode::Focused;
		assert_eq!(dial.click_action(), ClickAction::Mute);
	}
}
