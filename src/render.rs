//! What each dial's LCD segment shows, as `setFeedback` payloads for the layouts in
//! `assets/layouts/`. Key names here must match the `key` fields of those files.

use crate::animation::mix;
use crate::i18n::t;

use serde_json::{Map, Value, json};

pub const LAYOUT_VOLUME: &str = "layouts/volume.json";
pub const LAYOUT_VOLUME_CAPPED: &str = "layouts/volume-capped.json";
pub const LAYOUT_OUTPUT: &str = "layouts/output.json";
pub const LAYOUT_CONFIRM: &str = "layouts/confirm.json";

const WHITE: &str = "#e8eaed";
const GREY: &str = "#9aa0a6";
const DIM: &str = "#80868b";
const GREEN: &str = "#81c995";
const RED: &str = "#ff6659";
const BOOST_FILL: &str = "#e53935";
/// Icon opacity of a muted app.
const MUTED_ICON_OPACITY: f32 = 0.4;

/// Rough number of characters that fit on one 122 px wide line at 15 px.
const LINE_CHARS: usize = 16;

pub struct Screen {
	pub layout: &'static str,
	pub feedback: Map<String, Value>,
	/// What the screen is about ("volume:<app>", "output:<app>"…): when it changes, the
	/// dial plays a transition (see [`crate::animation`]).
	pub scene: String,
	/// The app icon shown, before any effect.
	pub icon: Option<String>,
}

impl Screen {
	pub fn with_scene(mut self, scene: String) -> Self {
		self.scene = scene;
		self
	}
}

/// What the volume layout shows about the selected app.
pub enum VolumeLine<'a> {
	Level {
		/// Volume written as text, `1.0` = 100 %.
		volume: f32,
		/// Volume the bar shows, gliding towards `volume`.
		bar: f32,
		/// 0 = playing, 1 = muted; in between while the mute effect plays.
		mute: f32,
	},
	/// Free text instead of a level ("Not playing", an error…).
	Message(&'a str),
}

/// `max_percent`: highest volume the dial allows; above 100 the red boost bar is shown.
pub fn volume_screen(icon: &str, name: &str, line: VolumeLine<'_>, max_percent: u32) -> Screen {
	let boost = max_percent > 100;
	let (text, text_color, bar, fill, boost_fill, icon_opacity) = match line {
		VolumeLine::Level { volume, bar, mute } => {
			let percent = (volume * 100.0).round().max(0.0);
			// The 22 px line only fits ~11 characters: when muted, the grey bar shows the level.
			let text = if mute >= 0.5 {
				t("muted").to_owned()
			} else {
				format!("{percent:.0}%")
			};
			let color = if percent > 100.0 { RED } else { WHITE };
			(
				text,
				mix(color, DIM, mute),
				(bar * 100.0).max(0.0),
				mix(WHITE, DIM, mute),
				mix(BOOST_FILL, DIM, mute),
				1.0 - (1.0 - MUTED_ICON_OPACITY) * mute,
			)
		}
		VolumeLine::Message(message) => (
			message.to_owned(),
			GREY.to_owned(),
			0.0,
			DIM.to_owned(),
			BOOST_FILL.to_owned(),
			1.0,
		),
	};
	// Rounded so that a gliding bar sends one value per visible step.
	let bar = (bar * 10.0).round() / 10.0;

	let mut feedback = Map::new();
	feedback.insert(
		"app_icon".into(),
		json!({ "value": icon, "opacity": icon_opacity }),
	);
	feedback.insert("app_name".into(), json!({ "value": name }));
	// A long name scrolls in this pixmap instead (see `Dial::show_name`).
	feedback.insert("app_name_scroll".into(), json!({ "enabled": false }));
	feedback.insert(
		"volume_text".into(),
		json!({ "value": text, "color": text_color }),
	);
	feedback.insert(
		"volume_bar".into(),
		json!({ "value": bar.min(100.0), "bar_fill_c": fill }),
	);
	if boost {
		feedback.insert(
			"boost_bar".into(),
			json!({
				"value": bar.clamp(100.0, max_percent as f32),
				"range": { "min": 100, "max": max_percent },
				"bar_fill_c": boost_fill,
			}),
		);
	}
	Screen {
		layout: if boost {
			LAYOUT_VOLUME
		} else {
			LAYOUT_VOLUME_CAPPED
		},
		feedback,
		scene: String::new(),
		icon: Some(icon.to_owned()),
	}
}

pub struct OutputLine<'a> {
	pub name: &'a str,
	/// 0-based position in the output list.
	pub index: usize,
	pub count: usize,
	/// The app already plays to this output.
	pub is_current: bool,
}

/// `input`: the dial is on a microphone, so the list holds input devices. `device`: the
/// dial is on a default device, so a click changes the system's default device rather than
/// moving an app.
pub fn output_screen(
	icon: &str,
	output: Option<OutputLine<'_>>,
	input: bool,
	device: bool,
) -> Screen {
	let (title, current, none) = if input {
		("input", "current_input", "no_input")
	} else {
		("output", "current_output", "no_output")
	};
	let (header, line1, line2, status, status_color) = match output {
		Some(o) => {
			let (line1, line2) = wrap_two_lines(o.name, LINE_CHARS);
			let (status, color) = if o.is_current {
				(t(current), GREEN)
			} else {
				(
					t(if device {
						"press_to_switch"
					} else {
						"press_to_apply"
					}),
					GREY,
				)
			};
			(
				format!("{} {}/{}", t(title), o.index + 1, o.count),
				line1,
				line2,
				status,
				color,
			)
		}
		None => (
			t(title).to_owned(),
			t(none).to_owned(),
			String::new(),
			t("hold_to_go_back"),
			GREY,
		),
	};

	let mut feedback = Map::new();
	feedback.insert("app_icon".into(), json!(icon));
	feedback.insert("header".into(), json!({ "value": header }));
	feedback.insert("output_line1".into(), json!({ "value": line1 }));
	feedback.insert("output_line2".into(), json!({ "value": line2 }));
	feedback.insert(
		"status".into(),
		json!({ "value": status, "color": status_color }),
	);
	Screen {
		layout: LAYOUT_OUTPUT,
		feedback,
		scene: String::new(),
		icon: Some(icon.to_owned()),
	}
}

/// "Output changed" confirmation: one frame of the check animation and the new output.
/// `input`: a new default microphone.
pub fn confirm_screen(frame: &str, output_name: &str, input: bool) -> Screen {
	let (line1, line2) = wrap_two_lines(output_name, LINE_CHARS);
	let mut feedback = Map::new();
	feedback.insert("check".into(), json!(frame));
	feedback.insert(
		"header".into(),
		json!({ "value": t(if input { "input_changed" } else { "output_changed" }) }),
	);
	feedback.insert("output_line1".into(), json!({ "value": line1 }));
	feedback.insert("output_line2".into(), json!({ "value": line2 }));
	Screen {
		layout: LAYOUT_CONFIRM,
		feedback,
		scene: String::new(),
		icon: None,
	}
}

/// Split `text` into two lines at word boundaries; the renderer ellipsizes what still overflows.
fn wrap_two_lines(text: &str, max_chars: usize) -> (String, String) {
	let mut first = String::new();
	let mut words = text.split_whitespace().peekable();
	while let Some(word) = words.peek() {
		let needed = if first.is_empty() {
			word.chars().count()
		} else {
			first.chars().count() + 1 + word.chars().count()
		};
		if needed > max_chars && !first.is_empty() {
			break;
		}
		if !first.is_empty() {
			first.push(' ');
		}
		first.push_str(word);
		words.next();
	}
	let rest = words.collect::<Vec<_>>().join(" ");
	(first, rest)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wraps_long_device_names() {
		let (a, b) = wrap_two_lines("Navi 21/23 HDMI/DP Audio Controller", 15);
		assert_eq!(a, "Navi 21/23");
		assert_eq!(b, "HDMI/DP Audio Controller");
		assert_eq!(
			wrap_two_lines("GoXLR Chat", 15),
			("GoXLR Chat".into(), String::new())
		);
		// A single word longer than a line stays on the first line.
		assert_eq!(
			wrap_two_lines("Supercalifragilistic x", 5).0,
			"Supercalifragilistic"
		);
	}

	#[test]
	fn boost_bar_only_fills_above_100() {
		let screen = volume_screen(
			"",
			"App",
			VolumeLine::Level {
				volume: 1.25,
				bar: 1.25,
				mute: 0.0,
			},
			150,
		);
		assert_eq!(screen.feedback["volume_bar"]["value"], json!(100.0));
		assert_eq!(screen.feedback["boost_bar"]["value"], json!(125.0));
		assert_eq!(screen.feedback["boost_bar"]["range"]["max"], json!(150));
		let screen = volume_screen(
			"",
			"App",
			VolumeLine::Level {
				volume: 0.4,
				bar: 0.4,
				mute: 0.0,
			},
			100,
		);
		assert_eq!(screen.layout, LAYOUT_VOLUME_CAPPED);
		assert!(!screen.feedback.contains_key("boost_bar"));
	}
}
