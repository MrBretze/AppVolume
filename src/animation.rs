//! Transitions and gliding values on the dial LCD.
//!
//! OpenDeck has no animation support: [`crate::state`] sends one `setFeedback` per
//! [`FRAME`] while something moves. Layout items can fade (`opacity`) but not move, so the
//! app icon's motion when switching apps is drawn into the pixmap itself (see
//! [`AppSwitchEffect`]).

use crate::render::Screen;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use image::RgbaImage;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Time between two frames while something moves.
pub const FRAME: Duration = Duration::from_millis(40);
/// How the icon changes when the dial switches apps (a per-dial setting). In every case
/// the name and volume fade out and in, and the volume bar glides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppSwitchEffect {
	/// The old icon shrinks and fades, the new one grows back with a small bounce.
	#[default]
	Zoom,
	/// The old icon fades into the new one, in place.
	Crossfade,
	/// The old icon slides out to the left, the new one comes in from the right.
	SlideLeft,
	/// The old icon slides out to the top, the new one comes in from the bottom.
	SlideUp,
}

/// The icons of an app switch and how to animate them.
pub struct IconChange {
	pub old: RgbaImage,
	pub new: RgbaImage,
	pub effect: AppSwitchEffect,
}

/// Length of every transition and glide.
pub const DURATION: Duration = Duration::from_millis(200);

/// Share of `duration` elapsed since `started`, from 0 to 1.
fn progress(started: Instant, now: Instant, duration: Duration) -> f32 {
	let elapsed = now.saturating_duration_since(started).as_secs_f32();
	(elapsed / duration.as_secs_f32()).clamp(0.0, 1.0)
}

/// Fast start, soft landing: for values that follow the user's input.
fn ease_out(t: f32) -> f32 {
	1.0 - (1.0 - t).powi(3)
}

/// Soft start and landing: for fades and the icon slide.
fn ease_in_out(t: f32) -> f32 {
	if t < 0.5 {
		4.0 * t * t * t
	} else {
		1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
	}
}

/// A number gliding towards a new value (the volume bar, the mute dimming). It belongs to
/// the dial, not to an app: when the dial switches apps, the bar glides to the new app's
/// volume.
pub struct Tween {
	from: f32,
	to: f32,
	started: Instant,
}

impl Tween {
	fn value(&self, now: Instant) -> f32 {
		self.from + (self.to - self.from) * ease_out(progress(self.started, now, DURATION))
	}

	pub fn running(&self, now: Instant) -> bool {
		self.from != self.to && progress(self.started, now, DURATION) < 1.0
	}
}

/// The value to show now, gliding from what was shown towards `target`.
pub fn glide(tween: &mut Option<Tween>, target: f32, now: Instant) -> f32 {
	match tween {
		Some(current) => {
			if current.to != target {
				// Restart from where the bar is now, so fast dial turns stay smooth.
				*current = Tween {
					from: current.value(now),
					to: target,
					started: now,
				};
			}
			current.value(now)
		}
		None => {
			*tween = Some(Tween {
				from: target,
				to: target,
				started: now,
			});
			target
		}
	}
}

/// Length of the shake when the volume hits a limit.
const BUMP: Duration = Duration::from_millis(320);
/// How far the icon moves sideways in that shake, in pixels.
const BUMP_TRAVEL: f32 = 5.0;
/// Length of the icon's pulse when the app is muted or unmuted.
const PULSE: Duration = Duration::from_millis(320);
/// Smallest size of the icon in that pulse, as a share of its size.
const PULSE_MIN: f32 = 0.82;
/// Length of the fade-in of the next device's name in output mode.
const BROWSE: Duration = Duration::from_millis(160);

/// Short feedback effects on a dial's screen, besides transitions and glides: the icon
/// shakes when the volume hits a limit, pulses on mute, and the device name fades in as
/// output mode moves to the next one.
#[derive(Default)]
pub struct Effects {
	bump: Option<Instant>,
	pulse: Option<Instant>,
	browse: Option<Instant>,
}

impl Effects {
	/// The dial was turned past 0 % or the maximum.
	pub fn bump(&mut self, now: Instant) {
		self.bump = Some(now);
	}

	/// The app was muted or unmuted.
	pub fn pulse(&mut self, now: Instant) {
		self.pulse = Some(now);
	}

	/// Output mode moved to another device.
	pub fn browse(&mut self, now: Instant) {
		self.browse = Some(now);
	}

	pub fn running(&self, now: Instant) -> bool {
		[
			(self.bump, BUMP),
			(self.pulse, PULSE),
			(self.browse, BROWSE),
		]
		.iter()
		.any(|(started, length)| started.is_some_and(|s| progress(s, now, *length) < 1.0))
	}

	/// How the icon is drawn at `now`: its scale and its sideways shift in pixels. `None`:
	/// as it is.
	pub fn icon_transform(&self, now: Instant) -> Option<(f32, f32)> {
		let running = |started: Option<Instant>, length| {
			started
				.map(|s| progress(s, now, length))
				.filter(|t| *t < 1.0)
		};
		let shake = running(self.bump, BUMP).map(shake_offset);
		let scale = running(self.pulse, PULSE).map(pulse_scale);
		(shake.is_some() || scale.is_some()).then(|| (scale.unwrap_or(1.0), shake.unwrap_or(0.0)))
	}

	/// Opacity of the device name in output mode at `now`, while it fades in.
	pub fn browse_opacity(&self, now: Instant) -> Option<f32> {
		let t = progress(self.browse?, now, BROWSE);
		(t < 1.0).then(|| 0.2 + 0.8 * ease_out(t))
	}
}

/// Sideways shift of a shake at `t` (0 to 1): three swings that die out.
fn shake_offset(t: f32) -> f32 {
	BUMP_TRAVEL * (t * 3.0 * std::f32::consts::PI).sin() * (1.0 - t)
}

/// Scale of a pulse at `t` (0 to 1): the icon shrinks quickly, then springs back with a
/// small overshoot.
fn pulse_scale(t: f32) -> f32 {
	const SHRINK: f32 = 0.3;
	if t < SHRINK {
		1.0 - (1.0 - PULSE_MIN) * ease_out(t / SHRINK)
	} else {
		// Ease-out-back, as the zoom effect.
		const C1: f32 = 1.70158;
		let q = (t - SHRINK) / (1.0 - SHRINK) - 1.0;
		let back = 1.0 + (C1 + 1.0) * q * q * q + C1 * q * q;
		PULSE_MIN + (1.0 - PULSE_MIN) * back
	}
}

/// Items that stay on screen when the dial switches apps: they glide (see [`glide`])
/// instead of fading out and in.
const STEADY_ON_APP_SWITCH: &[&str] = &["volume_bar", "boost_bar"];

/// Going from one screen to another: the old one fades out, the layout switches halfway,
/// the new one fades in. Items that show the same thing on both stay put.
pub struct Transition {
	from_layout: &'static str,
	/// The old screen, as last sent.
	from: Map<String, Value>,
	started: Instant,
	/// Set when the dial switches apps: the icon is animated in its pixmap.
	icons: Option<IconChange>,
}

impl Transition {
	pub fn new(
		from_layout: &'static str,
		from: Map<String, Value>,
		icons: Option<IconChange>,
		now: Instant,
	) -> Self {
		Self {
			from_layout,
			from,
			started: now,
			icons,
		}
	}

	pub fn running(&self, now: Instant) -> bool {
		progress(self.started, now, DURATION) < 1.0
	}

	/// The frame to show at `now` on the way to `target` (normalized, see [`normalize`]).
	pub fn frame(&self, mut target: Screen, now: Instant) -> Screen {
		let t = progress(self.started, now, DURATION);
		// The animated icon keeps the dimming of the icon it shows (a muted app's icon).
		let opacity_of = |items: &Map<String, Value>| {
			items
				.get("app_icon")
				.and_then(|icon| icon.get("opacity"))
				.and_then(Value::as_f64)
				.unwrap_or(1.0)
		};
		let (old_opacity, new_opacity) = (opacity_of(&self.from), opacity_of(&target.feedback));
		// Items that show the same thing before and after do not fade.
		let unchanged: HashSet<String> = self
			.from
			.iter()
			.filter(|(key, item)| {
				target.feedback.get(*key).is_some_and(|new| {
					new.get("value") == item.get("value")
						|| (self.icons.is_some() && STEADY_ON_APP_SWITCH.contains(&key.as_str()))
				})
			})
			.map(|(key, _)| key.clone())
			.collect();
		let mut screen = if t < 0.5 {
			let alpha = 1.0 - ease_in_out(t * 2.0);
			let feedback = self
				.from
				.iter()
				.map(|(key, item)| {
					let item = match target.feedback.get(key) {
						Some(new) if unchanged.contains(key) => new.clone(),
						_ => faded(item, alpha),
					};
					(key.clone(), item)
				})
				.collect();
			Screen {
				layout: self.from_layout,
				feedback,
				scene: std::mem::take(&mut target.scene),
				icon: target.icon.take(),
			}
		} else {
			let alpha = ease_in_out(t * 2.0 - 1.0);
			for (key, item) in target.feedback.iter_mut() {
				if !unchanged.contains(key) {
					*item = faded(item, alpha);
				}
			}
			target
		};
		if let Some(IconChange { old, new, effect }) = &self.icons
			&& screen.feedback.contains_key("app_icon")
		{
			use crate::icons::{crossfade_frame, slide_frame, zoom_frame};
			let shown_opacity = if t < 0.5 { old_opacity } else { new_opacity };
			let eased = ease_in_out(t);
			let (frame, opacity) = match effect {
				AppSwitchEffect::Zoom => (zoom_frame(old, new, t), shown_opacity),
				// Both icons show at once: each keeps its own dimming, drawn into the frame.
				AppSwitchEffect::Crossfade => (
					crossfade_frame(old, new, eased, old_opacity as f32, new_opacity as f32),
					1.0,
				),
				AppSwitchEffect::SlideLeft => (slide_frame(old, new, eased, false), shown_opacity),
				AppSwitchEffect::SlideUp => (slide_frame(old, new, eased, true), shown_opacity),
			};
			screen.feedback.insert(
				"app_icon".into(),
				json!({ "value": frame, "opacity": opacity }),
			);
		}
		screen
	}
}

/// `item` with its opacity multiplied by `alpha`.
fn faded(item: &Value, alpha: f32) -> Value {
	let mut item = item.clone();
	if let Some(object) = item.as_object_mut() {
		let opacity = object.get("opacity").and_then(Value::as_f64).unwrap_or(1.0);
		object.insert("opacity".into(), json!(round(opacity * f64::from(alpha))));
	}
	item
}

fn round(value: f64) -> f64 {
	(value * 100.0).round() / 100.0
}

/// Write every item as an object with an explicit `opacity`. The renderer keeps the last
/// opacity it got, so a screen that is not fading must still say 1.
pub fn normalize(feedback: &mut Map<String, Value>) {
	for item in feedback.values_mut() {
		if !item.is_object() {
			*item = json!({ "value": item.take() });
		}
		if let Some(object) = item.as_object_mut() {
			let opacity = object.get("opacity").and_then(Value::as_f64).unwrap_or(1.0);
			object.insert("opacity".into(), json!(round(opacity)));
		}
	}
}

/// `#rrggbb` color between `from` (t = 0) and `to` (t = 1).
pub fn mix(from: &str, to: &str, t: f32) -> String {
	let parse = |color: &str| -> Option<[f32; 3]> {
		let hex = color.strip_prefix('#').filter(|h| h.len() == 6)?;
		let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok().map(f32::from);
		Some([channel(0)?, channel(2)?, channel(4)?])
	};
	let (Some(a), Some(b)) = (parse(from), parse(to)) else {
		return to.to_owned();
	};
	let t = t.clamp(0.0, 1.0);
	let c = |i: usize| (a[i] + (b[i] - a[i]) * t).round() as u8;
	format!("#{:02x}{:02x}{:02x}", c(0), c(1), c(2))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn screen(layout: &'static str, items: Value) -> Screen {
		let mut feedback = items.as_object().unwrap().clone();
		normalize(&mut feedback);
		Screen {
			layout,
			feedback,
			scene: String::new(),
			icon: None,
		}
	}

	#[test]
	fn glide_starts_still_then_glides() {
		let now = Instant::now();
		let mut tween = None;
		assert_eq!(glide(&mut tween, 0.5, now), 0.5);
		assert!(!tween.as_ref().unwrap().running(now));
		assert_eq!(glide(&mut tween, 1.0, now), 0.5);
		let halfway = glide(&mut tween, 1.0, now + DURATION / 2);
		assert!(halfway > 0.5 && halfway < 1.0);
		assert_eq!(glide(&mut tween, 1.0, now + DURATION), 1.0);
	}

	#[test]
	fn transition_fades_out_switches_layout_then_fades_in() {
		let now = Instant::now();
		let old = screen(
			"old.json",
			json!({ "app_icon": "icon", "header": { "value": "Old" } }),
		);
		let transition = Transition::new(old.layout, old.feedback, None, now);
		let target = || {
			screen(
				"new.json",
				json!({ "app_icon": "icon", "app_name": { "value": "New" } }),
			)
		};

		let start = transition.frame(target(), now);
		assert_eq!(start.layout, "old.json");
		assert_eq!(start.feedback["header"]["opacity"], json!(1.0));

		let out = transition.frame(target(), now + DURATION / 4);
		assert_eq!(out.layout, "old.json");
		let opacity = out.feedback["header"]["opacity"].as_f64().unwrap();
		assert!(opacity > 0.0 && opacity < 1.0);
		// Same icon on both screens: it does not blink.
		assert_eq!(out.feedback["app_icon"]["opacity"], json!(1.0));

		let fading_in = transition.frame(target(), now + DURATION * 3 / 4);
		assert_eq!(fading_in.layout, "new.json");
		let opacity = fading_in.feedback["app_name"]["opacity"].as_f64().unwrap();
		assert!(opacity > 0.0 && opacity < 1.0);

		let end = transition.frame(target(), now + DURATION);
		assert_eq!(end.feedback["app_name"]["opacity"], json!(1.0));
		assert!(!transition.running(now + DURATION));
	}

	#[test]
	fn normalize_wraps_scalars_and_sets_opacity() {
		let mut feedback = json!({ "a": "x", "b": { "value": 3, "opacity": 0.333 } })
			.as_object()
			.unwrap()
			.clone();
		normalize(&mut feedback);
		assert_eq!(feedback["a"], json!({ "value": "x", "opacity": 1.0 }));
		assert_eq!(feedback["b"]["opacity"], json!(0.33));
	}

	#[test]
	fn effects_start_and_settle() {
		let now = Instant::now();
		let mut effects = Effects::default();
		assert!(!effects.running(now) && effects.icon_transform(now).is_none());
		effects.bump(now);
		effects.pulse(now);
		let (scale, shift) = effects.icon_transform(now + PULSE / 4).unwrap();
		assert!(scale < 1.0 && shift != 0.0);
		// Both end where they started: full size, centred.
		assert!((pulse_scale(1.0) - 1.0).abs() < 1e-4);
		assert!(shake_offset(1.0).abs() < 1e-4);
		assert!(!effects.running(now + PULSE.max(BUMP)));
		effects.browse(now);
		assert!(effects.browse_opacity(now).unwrap() < 0.5);
		assert!(effects.browse_opacity(now + BROWSE).is_none());
	}

	#[test]
	fn mixes_colors() {
		assert_eq!(mix("#000000", "#ffffff", 0.5), "#808080");
		assert_eq!(mix("#e8eaed", "#80868b", 0.0), "#e8eaed");
		assert_eq!(mix("#e8eaed", "#80868b", 1.0), "#80868b");
	}
}
