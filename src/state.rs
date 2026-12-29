//! Plugin-wide state: the latest mixer snapshot, icon cache, per-dial state, and the
//! code that turns them into LCD feedback.

use crate::animation;
use crate::audio::{
	self, AppStream, AudioBackend, AudioError, AudioResult, Flow, IconHint, OutputDevice, Volume,
};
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
use tokio::sync::{Notify, oneshot};

/// After a local volume change, ignore the mixer's (possibly older) value for this long,
/// so the bar does not jump back while the dial is being turned.
const PENDING_HOLD: Duration = Duration::from_millis(1000);

pub static PLUGIN: LazyLock<Plugin> = LazyLock::new(Plugin::new);

/// Most icon grids kept (see [`Plugin::grid_icon`]).
const GRID_CACHE_MAX: usize = 64;

/// Least time between two frames sent to the host, on average over a round of
/// [`render_dials`]: at most 40 a second for all dials together.
const FRAME_COST: Duration = Duration::from_millis(25);

/// Most focused apps remembered (see [`Plugin::focused_app`]).
const FOCUSED_APPS_MAX: usize = 32;

/// Opacity of the apps a list-mode dial is not on, in its icon grid.
const GRID_DIMMED: f32 = 0.45;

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
	/// Icon grids of list-mode dials (see [`Plugin::grid_icon`]), by apps and current app.
	grids: DashMap<String, String>,
	fallback_icon: String,
	/// Frames of the "output changed" animation, rendered once.
	check_frames: Vec<String>,
	/// Keys and names of the focused apps that play audio, last one first (Focused mode).
	focused_apps: RwLock<Vec<(String, String)>>,
	/// App key → volume sent to the mixer and when.
	pending_volumes: DashMap<String, (Volume, Instant)>,
	/// App key → mute state sent to the mixer and when.
	pending_mutes: DashMap<String, (bool, Instant)>,
	mixer_writer: mpsc::Sender<MixerChange>,
	/// Signalled when the mixer reports a change.
	pub changed: Arc<Notify>,
	/// Signalled when the dials must be drawn again (see [`request_redraw`]).
	redraw: Notify,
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
			mixer_writer: spawn_mixer_writer(backend.clone()),
			backend,
			snapshot: RwLock::default(),
			dials: DashMap::new(),
			icons: DashMap::new(),
			icon_hints: DashMap::new(),
			grids: DashMap::new(),
			fallback_icon: icons::fallback_icon(),
			check_frames: icons::check_frames(),
			focused_apps: RwLock::new(Vec::new()),
			pending_volumes: DashMap::new(),
			pending_mutes: DashMap::new(),
			changed: Arc::new(Notify::new()),
			redraw: Notify::new(),
		}
	}

	/// Highest volume in percent: the user's setting, limited by what the mixer accepts.
	pub fn max_percent(&self) -> u32 {
		let backend = (self.backend.max_volume() * 100.0).round() as u32;
		crate::config::get().max_volume.min(backend)
	}

	/// Apps with locally pending volumes and mutes applied.
	pub fn apps(&self) -> Vec<AppStream> {
		let mut apps = self
			.snapshot
			.read()
			.unwrap_or_else(|e| e.into_inner())
			.apps
			.clone();
		for app in &mut apps {
			if let Some(entry) = self.pending_volumes.get(&app.key)
				&& entry.1.elapsed() < PENDING_HOLD
			{
				app.volume = entry.0;
			}
			if let Some(entry) = self.pending_mutes.get(&app.key)
				&& entry.1.elapsed() < PENDING_HOLD
			{
				app.muted = entry.0;
			}
		}
		apps
	}

	/// The devices output mode lists: outputs, or microphones for a microphone entry.
	pub fn routes(&self) -> Routes {
		let snapshot = self.snapshot.read().unwrap_or_else(|e| e.into_inner());
		Routes {
			outputs: snapshot.outputs.clone(),
			inputs: snapshot
				.apps
				.iter()
				.filter(|a| {
					Flow::of_key(&a.key) == Some(Flow::Input) && a.key != Flow::Input.default_key()
				})
				.filter_map(|a| {
					Some(OutputDevice {
						id: a.output_id.clone()?,
						name: a.name.clone(),
					})
				})
				.collect(),
		}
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
		self.write(MixerChange::Volume(app_key.to_owned(), volume));
	}

	/// Mute or unmute an app without waiting for the mixer. The receiver tells whether it
	/// did; if not, the dials show the mixer's state again.
	pub fn set_muted(&self, app_key: &str, muted: bool) -> oneshot::Receiver<bool> {
		self.pending_mutes
			.insert(app_key.to_owned(), (muted, Instant::now()));
		let (done, receiver) = oneshot::channel();
		self.write(MixerChange::Muted(app_key.to_owned(), muted, done));
		receiver
	}

	fn write(&self, change: MixerChange) {
		if self.mixer_writer.send(change).is_err() {
			log::error!("Mixer writer thread is gone");
		}
	}

	/// Key and name of the last focused app that plays audio (see [`crate::focus`]), among
	/// those a dial allows.
	pub fn focused_app(&self, allowed: impl Fn(&str) -> bool) -> Option<(String, String)> {
		self.focused_apps
			.read()
			.unwrap_or_else(|e| e.into_inner())
			.iter()
			.find(|(key, _)| allowed(key))
			.cloned()
	}

	/// The icons of `keys` in a grid (see [`icons::grid`]): `current` fully drawn, the others
	/// dimmed. Cached until an icon changes.
	fn grid_icon(&self, keys: &[String], current: &str) -> String {
		let cache_key = format!("{current}\u{1f}{}", keys.join("\u{1f}"));
		if let Some(icon) = self.grids.get(&cache_key) {
			return icon.clone();
		}
		let cells: Vec<_> = keys
			.iter()
			.map(|key| {
				let icon = icons::from_data_url(&self.icon(key)).unwrap_or_default();
				let opacity = if key == current { 1.0 } else { GRID_DIMMED };
				(icon, opacity)
			})
			.collect();
		let icon = icons::to_data_url(&icons::grid(&cells));
		// One entry per list and current app: a handful in practice.
		if self.grids.len() >= GRID_CACHE_MAX {
			self.grids.clear();
		}
		self.grids.insert(cache_key, icon.clone());
		icon
	}

	fn icon(&self, app_key: &str) -> String {
		self.icons
			.get(app_key)
			.map(|i| i.clone())
			.unwrap_or_else(|| self.fallback_icon.clone())
	}
}

/// A change to write to the mixer.
enum MixerChange {
	Volume(String, Volume),
	/// Answered with whether the mixer accepted it.
	Muted(String, bool, oneshot::Sender<bool>),
}

/// Write changes to the mixer in order on one thread, so that no dial event waits for the
/// audio server. Only the last volume of a burst of fast dial turns is written.
fn spawn_mixer_writer(backend: Arc<dyn AudioBackend>) -> mpsc::Sender<MixerChange> {
	let (tx, rx) = mpsc::channel::<MixerChange>();
	let spawned = std::thread::Builder::new()
		.name("mixer-writer".into())
		.spawn(move || {
			while let Ok(first) = rx.recv() {
				let mut volumes: Vec<(String, Volume)> = Vec::new();
				for change in std::iter::once(first).chain(rx.try_iter()) {
					match change {
						MixerChange::Volume(key, volume) => {
							match volumes.iter_mut().find(|(k, _)| *k == key) {
								Some(entry) => entry.1 = volume,
								None => volumes.push((key, volume)),
							}
						}
						MixerChange::Muted(key, muted, done) => {
							let result = audio::set_muted(&*backend, &key, muted);
							if let Err(error) = &result {
								log::warn!("Could not change the mute of {key}: {error}");
								PLUGIN.pending_mutes.remove(&key);
							}
							let _ = done.send(result.is_ok());
						}
					}
				}
				for (key, volume) in volumes {
					match audio::set_volume(&*backend, &key, volume) {
						Ok(()) => log::debug!("Mixer: {key} set to {:.0}%", volume * 100.0),
						Err(error) => log::warn!("Could not set the volume of {key}: {error}"),
					}
				}
			}
		});
	if let Err(error) = spawned {
		log::error!("Could not start the mixer writer thread: {error}");
	}
	tx
}

/// What output mode lists, by the flow of the dial's entry (see [`Plugin::routes`]).
pub struct Routes {
	outputs: Vec<OutputDevice>,
	inputs: Vec<OutputDevice>,
}

impl Routes {
	pub fn for_key(&self, key: &str) -> &[OutputDevice] {
		if Flow::of_key(key) == Some(Flow::Input) {
			&self.inputs
		} else {
			&self.outputs
		}
	}
}

/// Re-read the mixer and load icons of newly seen apps (and of apps whose changing icon
/// changed).
pub async fn refresh() {
	let backend = PLUGIN.backend.clone();
	let loaded = LoadedIcons::current();
	let result = tokio::task::spawn_blocking(move || {
		crate::names::reload_if_changed();
		let mixer = backend.mixer();
		let new_icons = match &mixer {
			Ok(mixer) => loaded.load_missing(&mixer.apps),
			Err(_) => HashMap::new(),
		};
		(mixer, new_icons)
	})
	.await;
	let Ok((mixer, new_icons)) = result else {
		log::error!("Mixer refresh task panicked");
		return;
	};
	store_icons(new_icons);
	update_snapshot(mixer);
	PLUGIN
		.pending_volumes
		.retain(|_, (_, at)| at.elapsed() < PENDING_HOLD);
	PLUGIN
		.pending_mutes
		.retain(|_, (_, at)| at.elapsed() < PENDING_HOLD);
}

/// The icons already in the cache, to load only new ones (blocking work).
struct LoadedIcons {
	keys: HashSet<String>,
	/// Hints of the icons that may change (see [`IconHint::may_change`]).
	hints: HashMap<String, IconHint>,
}

impl LoadedIcons {
	fn current() -> Self {
		Self {
			keys: PLUGIN.icons.iter().map(|e| e.key().clone()).collect(),
			hints: PLUGIN
				.icon_hints
				.iter()
				.map(|e| (e.key().clone(), e.value().clone()))
				.collect(),
		}
	}

	/// Load the icons of new apps, and of apps whose changing icon changed.
	fn load_missing(&self, apps: &[AppStream]) -> HashMap<String, (IconHint, String)> {
		apps.iter()
			.filter(|a| {
				!self.keys.contains(&a.key)
					|| (a.icon.may_change && self.hints.get(&a.key) != Some(&a.icon))
			})
			.map(|a| (a.key.clone(), (a.icon.clone(), icons::app_icon(&a.icon))))
			.collect()
	}
}

/// Put newly loaded icons in the cache.
fn store_icons(new_icons: HashMap<String, (IconHint, String)>) {
	if new_icons.is_empty() {
		return;
	}
	PLUGIN.grids.clear();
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
		// The LCD compares item values and picks the new icon up by itself; resend the
		// image in OpenDeck's window too.
		for mut dial in PLUGIN.dials.iter_mut() {
			dial.sent_image = None;
		}
	}
}

/// Keep the mixer's state, or why it cannot be read.
fn update_snapshot(mixer: AudioResult<audio::Mixer>) {
	let mut snapshot = PLUGIN.snapshot.write().unwrap_or_else(|e| e.into_inner());
	match mixer {
		Ok(audio::Mixer { apps, outputs }) => {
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
			follow_focus(&apps);
			*snapshot = Snapshot {
				apps,
				outputs,
				status: Status::Ok,
			};
		}
		Err(error) => {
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
}

/// Remember the focused app if it plays audio; it is kept while the focus is on an app
/// that plays nothing (Focused mode).
fn follow_focus(apps: &[AppStream]) {
	let Some(focused) = crate::focus::current() else {
		return;
	};
	let Some(app) = apps.iter().find(|a| crate::focus::matches(a, &focused)) else {
		return;
	};
	let mut recent = PLUGIN
		.focused_apps
		.write()
		.unwrap_or_else(|e| e.into_inner());
	if recent.first().map(|(key, _)| key) != Some(&app.key) {
		log::debug!("Focused app: {}", app.key);
		recent.retain(|(key, _)| *key != app.key);
		recent.insert(0, (app.key.clone(), app.name.clone()));
		recent.truncate(FOCUSED_APPS_MAX);
	}
}

/// Ask for the visible dials to be drawn again. Returns at once: dial events must not wait
/// for the host, which handles one event of the plugin at a time.
pub fn request_redraw() {
	PLUGIN.redraw.notify_one();
}

/// Draw the dials, for the life of the plugin: all of them when asked to
/// ([`request_redraw`]), and each one whose screen moves by itself when its next frame is
/// due (`Dial::next_frame`).
///
/// Everything is sent from here, one round at a time, so frames stay in order, a burst of
/// dial turns makes one round, and a slow host gets fewer frames instead of a queue of old
/// ones. Every frame makes OpenDeck redraw the dial in its window before the device gets
/// it: rounds are spaced by [`FRAME_COST`] per frame sent, which keeps several moving dials
/// from saturating it.
pub async fn render_dials() {
	let mut asked = true;
	loop {
		let started = Instant::now();
		let mut frames = 0;
		let mut next: Option<Instant> = None;
		for instance in openaction::visible_instances(crate::action::AppVolumeAction::UUID).await {
			let due = |now: Instant| {
				let dial = PLUGIN.dials.get(&instance.instance_id)?;
				dial.next_frame.filter(|at| *at <= now)
			};
			if (asked || due(started).is_some()) && send_frame(&instance, asked).await {
				frames += 1;
			}
			let dial_next = PLUGIN
				.dials
				.get(&instance.instance_id)
				.and_then(|dial| dial.next_frame);
			next = next.into_iter().chain(dial_next).min();
		}
		let pause = animation::FRAME.max(FRAME_COST * frames);
		tokio::time::sleep_until((started + pause).into()).await;
		let request = PLUGIN.redraw.notified();
		asked = match next {
			Some(next) => tokio::time::timeout_at(next.into(), request).await.is_ok(),
			None => {
				request.await;
				true
			}
		};
	}
}

/// Draw a dial as it is now and send what changed. `asked`: not a frame of an animation.
/// Returns whether anything was sent.
async fn send_frame(instance: &Instance, asked: bool) -> bool {
	let apps = PLUGIN.apps();
	let routes = PLUGIN.routes();
	let status = PLUGIN.status();
	let now = Instant::now();

	let (new_layout, diff, new_image) = {
		let Some(mut dial) = PLUGIN.dials.get_mut(&instance.instance_id) else {
			return false;
		};
		dial.expire_confirmation();
		let mut target = screen_for(&mut dial, &apps, &routes, status, now);
		dial.decorate(&mut target, now);
		let image = action_image(&target, &apps);
		let screen = dial.frame(target, now);
		// OpenDeck redraws the dial for a new image as for any message, and saves it in the
		// profile: once the screen has settled, not at every step of the dial.
		let new_image =
			image.filter(|image| !dial.is_moving(now) && dial.sent_image.as_ref() != Some(image));
		if let Some(image) = &new_image {
			dial.sent_image = Some(image.clone());
		}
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
		dial.next_frame = dial.next_change(now);
		(new_layout, diff, new_image)
	};

	let changed = new_layout.is_some() || !diff.is_empty() || new_image.is_some();
	// Frames of an animation are not logged: there are 25 per second.
	if asked && (new_layout.is_some() || !diff.is_empty()) {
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
	changed
}

/// What the image OpenDeck shows for a dial in its window is made of (see
/// [`icons::action_image`]). Compared to decide when to send a new one.
#[derive(Clone, PartialEq)]
pub struct ActionImage {
	app_key: String,
	/// The icon the screen shows (an app's, or a list-mode dial's grid).
	icon: String,
	/// Volume in percent, rounded to 2 % (a finer change would not show), and muted.
	/// `None` while the app is not playing.
	level: Option<(u32, bool)>,
}

/// Without the icon, a long data URL, to keep the debug log readable.
impl std::fmt::Debug for ActionImage {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{} {:?}", self.app_key, self.level)
	}
}

impl ActionImage {
	fn render(&self) -> String {
		let icon = icons::from_data_url(&self.icon).unwrap_or_default();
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
				icon: screen.icon.clone().unwrap_or_default(),
				level,
			}))
		}
		_ => Some(None),
	}
}

/// Make the next [`send_frame`] send the whole screen again.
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
	routes: &Routes,
	status: Status,
	now: Instant,
) -> Screen {
	let max_percent = PLUGIN.max_percent();
	let fallback = &PLUGIN.fallback_icon;
	// A long name keeps scrolling from where it was only if this screen shows it again.
	let scroll = dial.take_marquee();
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
		return render::confirm_screen(frame, &confirm.output_name, confirm.input)
			.with_scene("confirm".into());
	}

	// A list-mode dial shows the icons of all its apps.
	let grid = dial.grid_keys();
	let icon_of = |key: &str| match &grid {
		Some(keys) => PLUGIN.grid_icon(keys, key),
		None => PLUGIN.icon(key),
	};
	let selected = dial.selected_app(apps);
	match (dial.mode, selected) {
		(Mode::Output, Some(app)) => {
			let outputs = routes.for_key(&app.key);
			let line = outputs.get(dial.output_cursor).map(|o| OutputLine {
				name: &o.name,
				index: dial.output_cursor,
				count: outputs.len(),
				is_current: app.output_id.as_deref() == Some(o.id.as_str()),
			});
			let input = Flow::of_key(&app.key) == Some(Flow::Input);
			let device = audio::is_default_device_key(&app.key);
			render::output_screen(&icon_of(&app.key), line, input, device)
				.with_scene(format!("output:{}", app.key))
		}
		(_, Some(app)) => {
			let bar = animation::glide(&mut dial.bar, app.volume, now);
			let mute = animation::glide(&mut dial.mute, if app.muted { 1.0 } else { 0.0 }, now);
			let name = audio::display_name(&app.key, &app.name);
			let mut screen = render::volume_screen(
				&icon_of(&app.key),
				name,
				VolumeLine::Level {
					volume: app.volume,
					bar,
					mute,
				},
				max_percent,
			);
			dial.show_name(&mut screen, name, now, scroll);
			screen.with_scene(format!("{VOLUME_SCENE}{}", app.key))
		}
		(_, None) => match dial.remembered_app(apps) {
			Some((key, name)) => {
				let name = audio::display_name(&key, &name);
				let mut screen = render::volume_screen(
					&icon_of(&key),
					name,
					VolumeLine::Message(t(if audio::is_device_key(&key) {
						"unplugged"
					} else {
						"not_playing"
					})),
					max_percent,
				);
				dial.show_name(&mut screen, name, now, scroll);
				screen.with_scene(format!("{VOLUME_SCENE}{key}"))
			}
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
				icon: String::new(),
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
