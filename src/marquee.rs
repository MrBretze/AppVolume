//! Names too long for the LCD's name line, scrolled smoothly.
//!
//! A text item can only show whole characters, so a long name is drawn here into a pixmap
//! the size of the name line (`app_name_scroll` in `layouts/volume.json`), with the font,
//! weight and size the renderer uses for that line (Noto Sans, under the SIL Open Font
//! License, see `fonts/OFL.txt`). It can then move by fractions of a pixel: it rests at
//! its start, glides left until a second copy, following it, takes its place, and rests
//! again.

use std::sync::LazyLock;
use std::time::Duration;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, VariableFont, point};
use image::{Rgba, RgbaImage};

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

/// A long name rests this long at its start.
const PAUSE: Duration = Duration::from_millis(2000);
/// Speed of the glide, in pixels per second.
const SPEED: f32 = 32.0;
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

/// The name does not fit on the line: it scrolls.
pub fn scrolls(name: &str) -> bool {
	FONT.as_ref()
		.is_some_and(|font| text_width(font, name) > WIDTH as f32)
}

/// How far the name has moved `elapsed` after it appeared, and how long it stays still
/// from there (zero while it glides).
fn position(width: f32, elapsed: Duration) -> (f32, Duration) {
	let travel = width + GAP;
	let glide = Duration::from_secs_f32(travel / SPEED);
	let cycle = PAUSE + glide;
	let at = Duration::from_secs_f64(elapsed.as_secs_f64() % cycle.as_secs_f64());
	if at < PAUSE {
		(0.0, PAUSE - at)
	} else {
		((at - PAUSE).as_secs_f32() * SPEED, Duration::ZERO)
	}
}

/// How long the name stays still `elapsed` after it appeared (zero while it glides).
pub fn still(name: &str, elapsed: Duration) -> Duration {
	FONT.as_ref().map_or(Duration::ZERO, |font| {
		position(text_width(font, name), elapsed).1
	})
}

/// The name line `elapsed` after the name appeared, as a pixmap, and how long the next
/// frame may wait (until the pause ends, else none).
pub fn frame(name: &str, elapsed: Duration) -> Option<(RgbaImage, Duration)> {
	let font = FONT.as_ref()?;
	let width = text_width(font, name);
	let (offset, still) = position(width, elapsed);
	let mut line = RgbaImage::new(WIDTH, HEIGHT);
	// The name, and the copy that follows it in.
	draw(font, &mut line, name, -offset);
	draw(font, &mut line, name, width + GAP - offset);
	// Soft edges: the right one always (the name goes on), the left one once it moves.
	for (x, column) in (0..WIDTH).map(|x| (x, x as f32 + 0.5)) {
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
				pixel[3] = (f32::from(pixel[3]) * fade).round() as u8;
			}
		}
	}
	Some((line, still))
}

/// Draw `name` in white with its left edge at `x`, as the renderer draws text (vertically
/// centred on its ascent and descent).
fn draw(font: &FontVec, line: &mut RgbaImage, name: &str, x: f32) {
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
			if alpha > pixel[3] {
				*pixel = Rgba([255, 255, 255, alpha]);
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_long_names_scroll() {
		assert!(!scrolls("Discord"));
		assert!(scrolls("Minecraft* Forge 1.20.1"));
	}

	#[test]
	fn rests_then_glides_back_to_its_start() {
		let width = 150.0;
		assert_eq!(position(width, Duration::ZERO), (0.0, PAUSE));
		let (offset, still) = position(width, PAUSE + Duration::from_secs(1));
		assert!((offset - SPEED).abs() < 0.01 && still.is_zero());
		// One whole cycle later, at rest at the start again.
		let cycle = PAUSE + Duration::from_secs_f32((width + GAP) / SPEED);
		let (offset, still) = position(width, cycle + Duration::from_millis(10));
		assert!(offset == 0.0 && !still.is_zero());
		let (line, _) = frame("Minecraft* Forge 1.20.1", Duration::ZERO).unwrap();
		assert_eq!(line.dimensions(), (WIDTH, HEIGHT));
		assert!(line.pixels().any(|p| p[3] > 0));
	}
}
