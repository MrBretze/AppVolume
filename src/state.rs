//! Plugin-wide state: the latest mixer snapshot, icon cache, per-dial state, and the
//! code that turns them into LCD feedback.

use crate::animation;
use crate::audio::{self, AppStream, AudioBackend, AudioError, IconHint, OutputDevice, Volume};
use crate::dial::{Dial, Mode};
use crate::i18n::t;
use crate::icons;
use crate::render::{self, OutputLine, Screen, VolumeLine};

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use openaction::{Action, Instance, InstanceId};
use serde_json::{Map, Value};
use tokio::sync::Notify;

/// After a local volume change, ignore the mixer's (possibly older) value for this long,
/// so the bar does not jump back while the dial is being turned.
const PENDING_VOLUME_HOLD: Duration = Duration::from_millis(1000);

pub static PLUGIN: LazyLock<Plugin> = LazyLock::new(Plugin::new);

/// Scene prefix of an app's volume screen (see [`Screen::scene`]).
pub const VOLUME_SCENE: &str = "volume:";

pub struct Plugin {
	pub backend: Arc<dyn AudioBackend>,
	snapshot: RwLock<Snapshot>,
	pub dials: DashMap<InstanceId, Dial>,
	/// App key → icon data URL.
	icons: DashMap<String, String>,
	/// App key → hint its icon was loaded from, for icons that may change
	/// ([`IconHint::may_change`]).
	icon_hints: DashMap<String, IconHint>,
	fallback_icon: String,
	/// Frames of the "output changed" animation, rendered once.
	check_frames: Vec<String>,
	/// App key → volume sent to the mixer and when.
	pending_volumes: DashMap<String, (Volume, Instant)>,
	volume_writer: mpsc::Sender<(String, Volume)>,
	/// Signalled when the mixer reports a change.
	pub changed: Arc<Notify>,
}

#[derive(Default)]
pub struct Snapshot {
	pub apps: Vec<AppStream>,
	pub outputs: Vec<OutputDevice>,
	pub status: Status,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Status {
	#[default]
	Ok,
	/// The audio server cannot be reached (e.g. Flatpak sandbox without audio access).
	Unavailable,
	/// No per-app mixer support on this platform.
	Unsupported,
}

impl Plugin {
	fn new() -> Self {
		let backend = audio::backend();
		Self {
			volume_writer: spawn_volume_writer(backend.clone()),
			backend,
			snapshot: RwLock::default(),
			dials: DashMap::new(),
			icons: DashMap::new(),
			icon_hints: DashMap::new(),
			fallback_icon: icons::fallback_icon(),
			check_frames: icons::check_frames(),
			pending_volumes: DashMap::new(),
			changed: Arc::new(Notify::new()),
		}
	}

	/// Highest volume in percent: the user's setting, limited by what the mixer accepts.
	pub fn max_percent(&self) -> u32 {
		let backend = (self.backend.max_volume() * 100.0).round() as u32;
		crate::config::get().max_volume.min(backend)
	}

	/// Apps with locally pending volumes applied.
	pub fn apps(&self) -> Vec<AppStream> {
		let mut apps = self
			.snapshot
			.read()
			.unwrap_or_else(|e| e.into_inner())
			.apps
			.clone();
		for app in &mut apps {
			if let Some(entry) = self.pending_volumes.get(&app.key)
				&& entry.1.elapsed() < PENDING_VOLUME_HOLD
			{
				app.volume = entry.0;
			}
		}
		apps
	}

	pub fn outputs(&self) -> Vec<OutputDevice> {
		self.snapshot
			.read()
			.unwrap_or_else(|e| e.into_inner())
			.outputs
			.clone()
	}

	fn status(&self) -> Status {
		self.snapshot
			.read()
			.unwrap_or_else(|e| e.into_inner())
			.status
	}

	/// Queue a volume change; the latest value per app wins if several are queued.
	pub fn set_volume(&self, app_key: &str, volume: Volume) {
		let volume = volume.clamp(0.0, self.max_percent() as f32 / 100.0);
		self.pending_volumes
			.insert(app_key.to_owned(), (volume, Instant::now()));
		if self
			.volume_writer
			.send((app_key.to_owned(), volume))
			.is_err()
		{
			log::error!("Volume writer thread is gone");
		}
	}

	fn icon(&self, app_key: &str) -> String {
		self.icons
			.get(app_key)
			.map(|i| i.clone())
			.unwrap_or_else(|| self.fallback_icon.clone())
	}
}

/// Apply volume changes in order on one thread, coalescing bursts from fast dial turns.
fn spawn_volume_writer(backend: Arc<dyn AudioBackend>) -> mpsc::Sender<(String, Volume)> {
	let (tx, rx) = mpsc::channel::<(String, Volume)>();
	let spawned = std::thread::Builder::new()
		.name("volume-writer".into())
		.spawn(move || {
			while let Ok(first) = rx.recv() {
				let mut latest: Vec<(String, Volume)> = vec![first];
				while let Ok((key, volume)) = rx.try_recv() {
					match latest.iter_mut().find(|(k, _)| *k == key) {
						Some(entry) => entry.1 = volume,
						None => latest.push((key, volume)),
					}
				}
				for (key, volume) in latest {
					match backend.set_volume(&key, volume) {
						Ok(()) => log::debug!("Mixer: {key} set to {:.0}%", volume * 100.0),
						Err(error) => log::warn!("Could not set the volume of {key}: {error}"),
					}
				}
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the volume writer thread: {error}");
	}
	tx
}

/// Re-read the mixer and load icons of newly seen apps (and of apps whose changing icon
/// changed).
pub async fn refresh() {
	let backend = PLUGIN.backend.clone();
	let known_icons: HashSet<String> = PLUGIN.icons.iter().map(|e| e.key().clone()).collect();
	let known_hints: HashMap<String, IconHint> = PLUGIN
		.icon_hints
		.iter()
		.map(|e| (e.key().clone(), e.value().clone()))
		.collect();
	let result = tokio::task::spawn_blocking(move || {
		crate::names::reload_if_changed();
		let apps = backend.apps();
		let outputs = backend.outputs();
		let new_icons: HashMap<String, (IconHint, String)> = match &apps {
			Ok(apps) => apps
				.iter()
				.filter(|a| {
					!known_icons.contains(&a.key)
						|| (a.icon.may_change && known_hints.get(&a.key) != Some(&a.icon))
				})
				.map(|a| (a.key.clone(), (a.icon.clone(), icons::app_icon(&a.icon))))
				.collect(),
			Err(_) => HashMap::new(),
		};
		(apps, outputs, new_icons)
	})
	.await;

	let Ok((apps, outputs, new_icons)) = result else {
		log::error!("Mixer refresh task panicked");
		return;
	};
	let mut replaced = false;
	for (key, (hint, icon)) in new_icons {
		if hint.may_change {
			PLUGIN.icon_hints.insert(key.clone(), hint);
		}
		replaced |= PLUGIN
			.icons
			.insert(key, icon.clone())
			.is_some_and(|old| old != icon);
	}
	if replaced {
		// The LCD compares item values and picks the new icon up by itself; the image in
		// OpenDeck's window is only compared by app and volume.
		for mut dial in PLUGIN.dials.iter_mut() {
			dial.sent_image = None;
		}
	}

	let mut snapshot = PLUGIN.snapshot.write().unwrap_or_else(|e| e.into_inner());
	match (apps, outputs) {
		(Ok(apps), Ok(outputs)) => {
			if snapshot.status != Status::Ok {
				log::info!("Connected to the mixer");
			}
			// Log the app list only when it changes: the refresh runs every 2 s.
			let keys = |apps: &[AppStream]| apps.iter().map(|a| a.key.clone()).collect::<Vec<_>>();
			if keys(&snapshot.apps) != keys(&apps) || snapshot.outputs.len() != outputs.len() {
				log::debug!(
					"Mixer: apps {:?}, {} outputs",
					apps.iter()
						.map(|a| format!("{} {:.0}%", a.key, a.volume * 100.0))
						.collect::<Vec<_>>(),
					outputs.len()
				);
			}
			*snapshot = Snapshot {
				apps,
				outputs,
				status: Status::Ok,
			};
		}
		(Err(error), _) | (_, Err(error)) => {
			let status = match error {
				AudioError::Unsupported => Status::Unsupported,
				_ => Status::Unavailable,
			};
			if snapshot.status != status {
				log::warn!("Mixer unavailable: {error}");
			}
			*snapshot = Snapshot {
				status,
				..Snapshot::default()
			};
		}
	}
	drop(snapshot);
	PLUGIN
		.pending_volumes
		.retain(|_, (_, at)| at.elapsed() < PENDING_VOLUME_HOLD);
}

/// Bring a dial's LCD up to date, sending only what changed since last time. Starts a
/// task that sends the next frames while something moves (see [`crate::animation`]).
pub async fn redraw(instance: &Instance) {
	if send_frame(instance, false).await {
		tokio::spawn(animate(instance.instance_id.clone()));
	}
}

/// Send the next frames of a dial until nothing moves any more.
async fn animate(instance_id: InstanceId) {
	loop {
		tokio::time::sleep(animation::FRAME).await;
		let moving = match openaction::get_instance(instance_id.clone()).await {
			Some(instance) => send_frame(&instance, true).await,
			None => false,
		};
		if !moving {
			if let Some(mut dial) = PLUGIN.dials.get_mut(&instance_id) {
				dial.animating = false;
			}
			return;
		}
	}
}

/// Send the current frame. From [`redraw`], returns whether to start [`animate`]; from
/// [`animate`] (`from_animation`), whether it should go on.
async fn send_frame(instance: &Instance, from_animation: bool) -> bool {
	let apps = PLUGIN.apps();
	let outputs = PLUGIN.outputs();
	let status = PLUGIN.status();
	let now = Instant::now();

	let (new_layout, diff, new_image, result) = {
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return false;
		};
		dial.expire_confirmation();
		let target = screen_for(&mut dial, &apps, &outputs, status, now);
		let new_image =
			action_image(&target, &apps).filter(|image| dial.sent_image.as_ref() != Some(image));
		if let Some(image) = &new_image {
			dial.sent_image = Some(image.clone());
		}
		let screen = dial.frame(target, now);
		let new_layout = (dial.sent_layout != Some(screen.layout)).then_some(screen.layout);
		if new_layout.is_some() {
			// Switching layouts resets every item, so everything must be sent again.
			dial.sent.clear();
			dial.sent_layout = Some(screen.layout);
		}
		let diff: Map<String, Value> = screen
			.feedback
			.into_iter()
			.filter(|(k, v)| dial.sent.get(k) != Some(v))
			.collect();
		for (k, v) in &diff {
			dial.sent.insert(k.clone(), v.clone());
		}
		// Decided under the same lock as the frame, so no frame is left out.
		let moving = dial.is_animating(now);
		let result = if from_animation {
			moving
		} else {
			let start = moving && !dial.animating;
			dial.animating |= start;
			start
		};
		(new_layout, diff, new_image, result)
	};

	// Frames of an animation are not logged: there are 25 per second.
	if !from_animation && (new_layout.is_some() || !diff.is_empty()) {
		// Values are left out: the icon is a long data URL.
		log::debug!(
			"Redraw {}: layout {:?}, keys {:?}",
			instance.instance_id,
			new_layout,
			diff.keys().collect::<Vec<_>>()
		);
	}
	let mut sent = Ok(());
	if let Some(layout) = new_layout {
		sent = instance.set_feedback_layout(layout.to_owned()).await;
	}
	if sent.is_ok() && !diff.is_empty() {
		sent = instance.set_feedback(&Value::Object(diff)).await;
	}
	if let Err(error) = sent {
		log::warn!("Could not update dial {}: {error}", instance.instance_id);
		forget_sent(&instance.instance_id);
	}
	if let Some(image) = new_image {
		log::debug!("Action image of {}: {image:?}", instance.instance_id);
		let image = image.map(|image| image.render());
		if let Err(error) = instance.set_image(image, None).await {
			log::warn!(
				"Could not set the image of {}: {error}",
				instance.instance_id
			);
		}
	}
	result
}

/// What the image OpenDeck shows for a dial in its window is made of (see
/// [`icons::action_image`]). Compared to decide when to send a new one.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionImage {
	app_key: String,
	/// Volume in percent, rounded to 2 % (a finer change would not show), and muted.
	/// `None` while the app is not playing.
	level: Option<(u32, bool)>,
}

impl ActionImage {
	fn render(&self) -> String {
		let icon = icons::from_data_url(&PLUGIN.icon(&self.app_key)).unwrap_or_default();
		let level = self.level.map(|(percent, muted)| icons::RingLevel {
			volume: percent as f32 / 100.0,
			muted,
		});
		icons::action_image(&icon, level.as_ref())
	}
}

/// The image OpenDeck should show for the dial: the app the screen is about, or the
/// plugin's default image (`Some(None)`) when there is none. `None`: keep the current one
/// (the "output changed" screen).
fn action_image(screen: &Screen, apps: &[AppStream]) -> Option<Option<ActionImage>> {
	let (kind, app_key) = screen.scene.split_once(':').unwrap_or((&screen.scene, ""));
	match kind {
		"confirm" => None,
		"volume" | "output" if !app_key.is_empty() => {
			let level = apps.iter().find(|a| a.key == app_key).map(|app| {
				let percent = (app.volume * 50.0).round() as u32 * 2;
				(percent, app.muted)
			});
			Some(Some(ActionImage {
				app_key: app_key.to_owned(),
				level,
			}))
		}
		_ => Some(None),
	}
}

/// Make the next [`redraw`] send the whole screen again.
pub fn forget_sent(instance_id: &str) {
	if let Some(mut dial) = PLUGIN.dials.get_mut(instance_id) {
		dial.forget_sent();
	}
}

/// [`forget_sent`] for every dial.
///
/// Never call `PLUGIN.dials.get_mut` while iterating `PLUGIN.dials`: DashMap would
/// deadlock on the shard lock the iterator holds.
pub fn forget_all_sent() {
	for mut dial in PLUGIN.dials.iter_mut() {
		dial.forget_sent();
	}
}

fn screen_for(
	dial: &mut Dial,
	apps: &[AppStream],
	outputs: &[OutputDevice],
	status: Status,
	now: Instant,
) -> Screen {
	let max_percent = PLUGIN.max_percent();
	let fallback = &PLUGIN.fallback_icon;
	match status {
		Status::Unavailable => {
			return render::volume_screen(
				fallback,
				t("no_audio_access"),
				VolumeLine::Message(t("see_readme")),
				max_percent,
			)
			.with_scene("status:unavailable".into());
		}
		Status::Unsupported => {
			return render::volume_screen(
				fallback,
				t("not_supported"),
				VolumeLine::Message(t("on_this_os")),
				max_percent,
			)
			.with_scene("status:unsupported".into());
		}
		Status::Ok => {}
	}

	if let Some(confirm) = &dial.confirm {
		let frame = PLUGIN
			.check_frames
			.get(confirm.frame())
			.map(String::as_str)
			.unwrap_or("");
		return render::confirm_screen(frame, &confirm.output_name).with_scene("confirm".into());
	}

	let selected = dial.selected_app(apps);
	match (dial.mode, selected) {
		(Mode::Output, Some(app)) => {
			let line = outputs.get(dial.output_cursor).map(|o| OutputLine {
				name: &o.name,
				index: dial.output_cursor,
				count: outputs.len(),
				is_current: app.output_id.as_deref() == Some(o.id.as_str()),
			});
			render::output_screen(&PLUGIN.icon(&app.key), line)
				.with_scene(format!("output:{}", app.key))
		}
		(_, Some(app)) => {
			let bar = animation::glide(&mut dial.bar, app.volume, now);
			let mute = animation::glide(&mut dial.mute, if app.muted { 1.0 } else { 0.0 }, now);
			render::volume_screen(
				&PLUGIN.icon(&app.key),
				audio::display_name(&app.key, &app.name),
				VolumeLine::Level {
					volume: app.volume,
					bar,
					mute,
				},
				max_percent,
			)
			.with_scene(format!("{VOLUME_SCENE}{}", app.key))
		}
		(_, None) => match dial.remembered_app() {
			Some((key, name)) => render::volume_screen(
				&PLUGIN.icon(key),
				audio::display_name(key, name),
				VolumeLine::Message(t("not_playing")),
				max_percent,
			)
			.with_scene(format!("{VOLUME_SCENE}{key}")),
			None => render::volume_screen(
				fallback,
				t("no_audio"),
				VolumeLine::Message(t("nothing_playing")),
				max_percent,
			)
			.with_scene(VOLUME_SCENE.into()),
		},
	}
}

/// Redraw every visible dial.
pub async fn redraw_all() {
	for instance in openaction::visible_instances(crate::action::AppVolumeAction::UUID).await {
		redraw(&instance).await;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn action_image_follows_the_app() {
		let screen = |scene: &str| Screen {
			layout: render::LAYOUT_VOLUME,
			feedback: Map::new(),
			scene: scene.to_owned(),
			icon: None,
		};
		let image = |key: &str| {
			Some(Some(ActionImage {
				app_key: key.to_owned(),
				level: None,
			}))
		};
		// Apps that are not playing: no level, so no mixer access is needed.
		assert_eq!(action_image(&screen("volume:zen"), &[]), image("zen"));
		assert_eq!(action_image(&screen("output:zen"), &[]), image("zen"));
		assert_eq!(action_image(&screen("volume:"), &[]), Some(None));
		assert_eq!(action_image(&screen("status:unavailable"), &[]), Some(None));
		assert_eq!(action_image(&screen("confirm"), &[]), None);
	}
}
