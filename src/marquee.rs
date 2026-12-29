//! Names too long for the LCD's name line, scrolled smoothly.
//!
//! A text item can only show whole characters, so a long name is drawn here into a pixmap
//! the size of the name line (`app_name_scroll` in `layouts/volume.json`), with the font,
//! weight and size the renderer uses for that line (Noto Sans, under the SIL Open Font
//! License, see `fonts/OFL.txt`). It can then move by fractions of a pixel: it rests at
//! its start, glides left until a second copy, following it, takes its place, and rests
//! again before the next pass.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::icons::to_data_url;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, VariableFont, point};
use image::{GrayAlphaImage, LumaA};

/// The renderer's sans-serif font.
static FONT: LazyLock<Option<FontVec>> = LazyLock::new(|| {
	let mut font = FontVec::try_from_vec(include_bytes!("../fonts/NotoSans.ttf").to_vec()).ok()?;
	font.set_variation(b"wght", WEIGHT);
	Some(font)
});

/// The name line of `layouts/volume.json`: its size, font size and weight.
pub const WIDTH: u32 = 122;
pub const HEIGHT: u32 = 22;
const FONT_SIZE: f32 = 15.0;
const WEIGHT: f32 = 600.0;
/// The renderer draws Noto 20 % larger than the layout's size.
const RENDERER_SCALE: f32 = 1.2;

/// A long name starts moving this long after it appeared or the dial was used.
const PAUSE: Duration = Duration::from_millis(2000);
/// Rest between two passes. Every frame of a pass costs OpenDeck a redraw of the dial in
/// its window, so a name must stay still most of the time.
const REST: Duration = Duration::from_millis(8000);
/// Speed of the glide, in pixels per second.
const SPEED: f32 = 40.0;
/// Space between the end of the name and its next copy, in pixels.
const GAP: f32 = 28.0;
/// Width of the fades at the edges of the line while the name moves, in pixels.
const FADE: f32 = 10.0;

/// The width of `name` on the name line, in pixels.
fn text_width(font: &FontVec, name: &str) -> f32 {
	let scaled = font.as_scaled(PxScale::from(FONT_SIZE * RENDERER_SCALE));
	let mut width = 0.0;
	let mut last = None;
	for ch in name.chars() {
		let glyph = scaled.glyph_id(ch);
		if let Some(last) = last {
			width += scaled.kern(last, glyph);
		}
		width += scaled.h_advance(glyph);
		last = Some(glyph);
	}
	width
}

/// A name too long for the name line: it scrolls soon after it appears or the dial is
/// used, then once after every [`REST`].
pub struct Marquee {
	name: String,
	width: f32,
	started: Instant,
	/// The line at rest, as a data URL: drawn once.
	rest: String,
}

/// Where a name is on its way.
#[derive(Debug, PartialEq)]
enum Position {
	/// At its start for this much longer.
	Resting(Duration),
	/// Moved left by this many pixels.
	Gliding(f32),
}

impl Marquee {
	/// `None` when `name` fits on the line.
	pub fn new(name: &str, now: Instant) -> Option<Self> {
		let font = FONT.as_ref()?;
		let width = text_width(font, name);
		(width > WIDTH as f32).then(|| Self {
			name: name.to_owned(),
			width,
			started: now,
			rest: to_data_url(&line(font, name, width, 0.0)),
		})
	}

	pub fn shows(&self, name: &str) -> bool {
		self.name == name
	}

	/// The dial was used: scroll again soon, unless the name is on its way.
	pub fn restart(&mut self, now: Instant) {
		if !matches!(self.position(now), Position::Gliding(_)) {
			self.started = now;
		}
	}

	fn position(&self, now: Instant) -> Position {
		position(self.width, now.saturating_duration_since(self.started))
	}

	/// The name line at `now`, as a data URL.
	pub fn frame(&self, now: Instant) -> String {
		match (self.position(now), FONT.as_ref()) {
			(Position::Gliding(offset), Some(font)) => {
				to_data_url(&line(font, &self.name, self.width, offset))
			}
			_ => self.rest.clone(),
		}
	}

	/// How long until the line changes.
	pub fn next_change(&self, now: Instant) -> Duration {
		match self.position(now) {
			Position::Resting(left) => left,
			Position::Gliding(_) => Duration::ZERO,
		}
	}
}

/// The position of a name `width` pixels wide, `elapsed` after it started.
fn position(width: f32, elapsed: Duration) -> Position {
	let Some(moving) = elapsed.checked_sub(PAUSE) else {
		return Position::Resting(PAUSE - elapsed);
	};
	// A pass ends when the copy has taken the name's place.
	let pass = Duration::from_secs_f32((width + GAP) / SPEED);
	let cycle = pass + REST;
	let in_cycle = Duration::from_secs_f64(moving.as_secs_f64() % cycle.as_secs_f64());
	if in_cycle < pass {
		Position::Gliding(in_cycle.as_secs_f32() * SPEED)
	} else {
		Position::Resting(cycle.saturating_sub(in_cycle))
	}
}

/// The name line with the name moved left by `offset` pixels, its copy following it.
fn line(font: &FontVec, name: &str, width: f32, offset: f32) -> GrayAlphaImage {
	let mut line = GrayAlphaImage::new(WIDTH, HEIGHT);
	draw(font, &mut line, name, -offset);
	draw(font, &mut line, name, width + GAP - offset);
	// Soft edges: the right one always (the name goes on), the left one once it moves.
	for x in 0..WIDTH {
		let column = x as f32 + 0.5;
		let right = ((WIDTH as f32 - column) / FADE).min(1.0);
		let left = if offset > 0.0 {
			(column / FADE).min(1.0)
		} else {
			1.0
		};
		let fade = right.min(left);
		if fade < 1.0 {
			for y in 0..HEIGHT {
				let pixel = line.get_pixel_mut(x, y);
				pixel[1] = (f32::from(pixel[1]) * fade).round() as u8;
			}
		}
	}
	line
}

/// Draw `name` in white with its left edge at `x`, as the renderer draws text (vertically
/// centred on its ascent and descent).
fn draw(font: &FontVec, line: &mut GrayAlphaImage, name: &str, x: f32) {
	let scaled = font.as_scaled(PxScale::from(FONT_SIZE * RENDERER_SCALE));
	let height = (scaled.ascent() - scaled.descent()).ceil();
	let baseline = (HEIGHT as f32 - height) / 2.0 + scaled.ascent();
	let mut pen = x;
	let mut last = None;
	for ch in name.chars() {
		let id = scaled.glyph_id(ch);
		if let Some(last) = last {
			pen += scaled.kern(last, id);
		}
		let glyph = id.with_scale_and_position(scaled.scale, point(pen, baseline));
		pen += scaled.h_advance(id);
		last = Some(id);
		if pen < 0.0 {
			continue;
		}
		if glyph.position.x > WIDTH as f32 {
			break;
		}
		let Some(outline) = font.outline_glyph(glyph) else {
			continue;
		};
		let bounds = outline.px_bounds();
		outline.draw(|gx, gy, coverage| {
			let (px, py) = (
				bounds.min.x as i32 + gx as i32,
				bounds.min.y as i32 + gy as i32,
			);
			if px < 0 || py < 0 || px >= WIDTH as i32 || py >= HEIGHT as i32 {
				return;
			}
			let alpha = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
			let pixel = line.get_pixel_mut(px as u32, py as u32);
			if alpha > pixel[1] {
				*pixel = LumaA([255, alpha]);
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_long_names_scroll() {
		let now = Instant::now();
		assert!(Marquee::new("Discord", now).is_none());
		assert!(Marquee::new("Minecraft* Forge 1.20.1", now).is_some());
	}

	#[test]
	fn scrolls_again_after_each_rest() {
		let now = Instant::now();
		let mut name = Marquee::new("Minecraft* Forge 1.20.1", now).unwrap();
		assert_eq!(name.next_change(now), PAUSE);
		let gliding = now + PAUSE + Duration::from_secs(1);
		assert_eq!(name.next_change(gliding), Duration::ZERO);
		assert_ne!(name.frame(gliding), name.frame(now));
		// Used while it glides: it goes on.
		name.restart(gliding);
		assert_eq!(name.next_change(gliding), Duration::ZERO);
		// At rest: nothing to draw until the next pass.
		let pass = Duration::from_secs_f32((name.width + GAP) / SPEED);
		let rested = now + PAUSE + pass + Duration::from_millis(100);
		let left = name.next_change(rested);
		assert!(left > REST - Duration::from_millis(200) && left < REST);
		assert_eq!(name.frame(rested), name.frame(now));
		let again = rested + left + Duration::from_secs(1);
		assert_eq!(name.next_change(again), Duration::ZERO);
		assert_ne!(name.frame(again), name.frame(now));
		// Used at rest: it goes sooner.
		name.restart(rested);
		assert_eq!(name.next_change(rested), PAUSE);
	}

	#[test]
	fn draws_the_whole_line() {
		let font = FONT.as_ref().unwrap();
		let image = line(font, "Minecraft* Forge 1.20.1", 170.0, 0.0);
		assert_eq!(image.dimensions(), (WIDTH, HEIGHT));
		assert!(image.pixels().any(|p| p[1] > 0));
	}
}
