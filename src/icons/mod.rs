//! Application icons, turned into PNG data URLs that the LCD layout can display.

use crate::audio::IconHint;

use base64::Engine;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageBuffer, PixelWithColorType, Rgba, RgbaImage, imageops};
use resvg::{tiny_skia, usvg};

#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// Size of the `app_icon` pixmap in `assets/layouts/*.json`.
pub const ICON_SIZE: u32 = 56;

/// Icon files are read only up to this size: they come from other apps' files.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const MAX_ICON_BYTES: u64 = 4 * 1024 * 1024;

/// Shown when the app's icon cannot be found.
const FALLBACK_SVG: &[u8] = include_bytes!("../../assets/icons/app-fallback.svg");

/// Icons of output devices (Device mode), by [`IconHint`] name (see
/// [`crate::audio::DeviceKind::icon_name`]).
pub const DEVICE_ICONS: &[(&str, &[u8])] = &[
	(
		"device-speakers",
		include_bytes!("../../assets/icons/devices/speakers.svg"),
	),
	(
		"device-headphones",
		include_bytes!("../../assets/icons/devices/headphones.svg"),
	),
	(
		"device-display",
		include_bytes!("../../assets/icons/devices/display.svg"),
	),
	(
		"device-airplay",
		include_bytes!("../../assets/icons/devices/airplay.svg"),
	),
	(
		"device-virtual",
		include_bytes!("../../assets/icons/devices/virtual.svg"),
	),
	(
		"device-microphone",
		include_bytes!("../../assets/icons/devices/microphone.svg"),
	),
];

/// Find and render the icon of an app. Blocking (file system access).
pub fn app_icon(hint: &IconHint) -> String {
	device_icon(hint)
		.or_else(|| find_icon(hint))
		.unwrap_or_else(fallback_icon)
}

/// The embedded icon of an output device.
fn device_icon(hint: &IconHint) -> Option<String> {
	let svg = hint.names.iter().find_map(|name| {
		DEVICE_ICONS
			.iter()
			.find(|(icon, _)| icon == name)
			.map(|(_, svg)| *svg)
	})?;
	rasterize_svg(svg, ICON_SIZE).map(|img| to_data_url(&img))
}

/// Frames of the "output changed" animation: a green disc grows, then a check mark is drawn.
pub const CHECK_FRAME_COUNT: usize = 10;

pub fn check_frames() -> Vec<String> {
	(1..=CHECK_FRAME_COUNT)
		.map(|i| {
			let t = i as f32 / CHECK_FRAME_COUNT as f32;
			let svg = check_frame_svg(t);
			rasterize_svg(svg.as_bytes(), ICON_SIZE)
				.map(|img| to_data_url(&img))
				.unwrap_or_default()
		})
		.collect()
}

/// `t` from 0 to 1. The disc fills the first 40 %, the check mark the rest.
fn check_frame_svg(t: f32) -> String {
	// Ease-out so the disc pops in, then settles.
	let grow = 1.0 - (1.0 - (t / 0.4).min(1.0)).powi(3);
	let radius = 26.0 * grow;
	let draw = ((t - 0.4) / 0.6).clamp(0.0, 1.0);
	// Length of the check path below (≈ 12.7 + 26.9).
	const CHECK_LENGTH: f32 = 40.0;
	let offset = CHECK_LENGTH * (1.0 - draw);
	format!(
		r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
	<circle cx="32" cy="32" r="{radius:.2}" fill="#2e7d32"/>
	<path d="M19 33 l9 9 l19 -19" fill="none" stroke="#ffffff" stroke-width="6" stroke-linecap="round" stroke-linejoin="round" stroke-dasharray="{CHECK_LENGTH}" stroke-dashoffset="{offset:.2}" opacity="{opacity}"/>
</svg>"##,
		opacity = if draw > 0.0 { 1 } else { 0 },
	)
}

pub fn fallback_icon() -> String {
	rasterize_svg(FALLBACK_SVG, ICON_SIZE)
		.map(|img| to_data_url(&img))
		.unwrap_or_default()
}

/// The name an app's desktop file gives it (Linux; see `linux::desktop_name`).
#[cfg(target_os = "linux")]
pub fn desktop_name(id: &str) -> Option<String> {
	linux::desktop_name(id)
}

/// Where an app's icon comes from, for diagnostics (`--list`): a file, or the X11 window.
#[cfg(target_os = "linux")]
pub fn icon_source(hint: &IconHint) -> Option<String> {
	if let Some(window) = &hint.window {
		if let Some(path) = (!window.desktop.is_empty())
			.then(|| linux::find_icon_file(std::slice::from_ref(&window.desktop)))
			.flatten()
		{
			return Some(path.display().to_string());
		}
		if linux::x11_window_icon(window.pid, &window.class).is_some() {
			return Some(format!("X11 icon of the window {:?}", window.class));
		}
	}
	linux::find_icon_file(&hint.names).map(|path| path.display().to_string())
}

#[cfg(not(target_os = "linux"))]
pub fn icon_source(_hint: &IconHint) -> Option<String> {
	None
}

/// The app's window icon first (its desktop file, else the icon an X11 window draws), then
/// the names the app reports.
#[cfg(target_os = "linux")]
fn find_icon(hint: &IconHint) -> Option<String> {
	if let Some(window) = &hint.window {
		let desktop = (!window.desktop.is_empty())
			.then(|| icon_from_names(std::slice::from_ref(&window.desktop)))
			.flatten();
		if let Some(icon) = desktop {
			return Some(icon);
		}
		if let Some(img) = linux::x11_window_icon(window.pid, &window.class) {
			log::debug!("Icon for {:?}: X11 window icon", window.class);
			return Some(to_data_url(&fit(img, ICON_SIZE)));
		}
	}
	icon_from_names(&hint.names)
}

#[cfg(target_os = "linux")]
fn icon_from_names(names: &[String]) -> Option<String> {
	let path = linux::find_icon_file(names)?;
	log::debug!("Icon for {names:?}: {}", path.display());
	let bytes = linux::read_icon_file(&path)?;
	let is_svg = path
		.extension()
		.is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
	let img = if is_svg {
		rasterize_svg(&bytes, ICON_SIZE)
	} else {
		rasterize_bitmap(&bytes, ICON_SIZE)
	};
	if img.is_none() {
		log::debug!("Could not decode icon {}", path.display());
	}
	img.map(|img| to_data_url(&img))
}

/// The app's window icon first, then the icon of its executable.
#[cfg(target_os = "windows")]
fn find_icon(hint: &IconHint) -> Option<String> {
	let img = hint
		.window
		.as_ref()
		.and_then(|w| w.pid)
		.and_then(windows::window_icon)
		.or_else(|| windows::extract_exe_icon(hint.exe_path.as_ref()?))?;
	Some(to_data_url(&fit(img, ICON_SIZE)))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn find_icon(_hint: &IconHint) -> Option<String> {
	None
}

fn rasterize_svg(data: &[u8], size: u32) -> Option<RgbaImage> {
	// .svgz (used by some icon themes): usvg is built without its own gzip support.
	let unzipped;
	let data = if data.starts_with(&[0x1f, 0x8b]) {
		let mut out = Vec::new();
		std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(data), &mut out).ok()?;
		unzipped = out;
		&unzipped[..]
	} else {
		data
	};
	let tree = usvg::Tree::from_data(data, &usvg::Options::default()).ok()?;
	let svg_size = tree.size();
	let scale = (size as f32 / svg_size.width()).min(size as f32 / svg_size.height());
	let dx = (size as f32 - svg_size.width() * scale) / 2.0;
	let dy = (size as f32 - svg_size.height() * scale) / 2.0;
	let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
	resvg::render(
		&tree,
		tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy),
		&mut pixmap.as_mut(),
	);
	let pixels: Vec<u8> = pixmap
		.pixels()
		.iter()
		.flat_map(|p| {
			let c = p.demultiply();
			[c.red(), c.green(), c.blue(), c.alpha()]
		})
		.collect();
	RgbaImage::from_raw(size, size, pixels)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn rasterize_bitmap(data: &[u8], size: u32) -> Option<RgbaImage> {
	// A small file can still claim huge dimensions: refuse them before decoding.
	let mut limits = image::Limits::default();
	limits.max_image_width = Some(4096);
	limits.max_image_height = Some(4096);
	limits.max_alloc = Some(64 * 1024 * 1024);
	let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
		.with_guessed_format()
		.ok()?;
	reader.limits(limits);
	Some(fit(reader.decode().ok()?.to_rgba8(), size))
}

/// Scale `img` to fit a `size`×`size` square, centered on a transparent background.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn fit(img: RgbaImage, size: u32) -> RgbaImage {
	let (w, h) = img.dimensions();
	if w == size && h == size {
		return img;
	}
	let scale = (size as f32 / w as f32).min(size as f32 / h as f32);
	let (nw, nh) = (
		((w as f32 * scale).round() as u32).max(1),
		((h as f32 * scale).round() as u32).max(1),
	);
	let resized = imageops::resize(&img, nw, nh, imageops::FilterType::Lanczos3);
	let mut canvas = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
	imageops::overlay(
		&mut canvas,
		&resized,
		((size - nw) / 2) as i64,
		((size - nh) / 2) as i64,
	);
	canvas
}

/// The image of a data URL made by [`to_data_url`].
pub fn from_data_url(url: &str) -> Option<RgbaImage> {
	let encoded = url.strip_prefix("data:image/png;base64,")?;
	let png = base64::engine::general_purpose::STANDARD
		.decode(encoded)
		.ok()?;
	let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
		.ok()?
		.to_rgba8();
	Some(fit(img, ICON_SIZE))
}

/// Gap between the two icons while they slide.
const SLIDE_GAP: u32 = 8;

/// Side of the image OpenDeck shows for a dial in its window (twice the 72 px slot, for
/// sharp HiDPI screens).
const ACTION_IMAGE_SIZE: u32 = 144;
/// Side of the app icon inside it: the size icons are rendered at, so it stays sharp.
const ACTION_ICON_SIZE: u32 = ICON_SIZE;

/// Volume shown by the ring of [`action_image`].
pub struct RingLevel {
	/// `1.0` = 100 %.
	pub volume: f32,
	pub muted: bool,
}

/// A ring segment from `start` to `end` (shares of the whole ring, clockwise from the top),
/// as an SVG element.
struct Ring {
	center: f32,
	radius: f32,
	width: f32,
}

impl Ring {
	fn arc(&self, start: f32, end: f32, color: &str) -> String {
		let Ring {
			center,
			radius,
			width,
		} = *self;
		if end - start <= 0.0 {
			return String::new();
		}
		if end - start >= 0.999 {
			return format!(
				r#"<circle cx="{center}" cy="{center}" r="{radius}" fill="none" stroke="{color}" stroke-width="{width}"/>"#
			);
		}
		let point = |share: f32| {
			let angle = share * std::f32::consts::TAU;
			(center + radius * angle.sin(), center - radius * angle.cos())
		};
		let ((x1, y1), (x2, y2)) = (point(start), point(end));
		let large = u8::from(end - start > 0.5);
		format!(
			r#"<path d="M{x1:.2} {y1:.2}A{radius} {radius} 0 {large} 1 {x2:.2} {y2:.2}" fill="none" stroke="{color}" stroke-width="{width}" stroke-linecap="round"/>"#
		)
	}
}

/// The plugin's logo with the app inside: the ring shows the volume, one full turn for
/// 100 %; above that, the extra goes round again in red. The app icon takes the place of
/// the speaker. Without a level, the ring is empty.
pub fn action_image(icon: &RgbaImage, level: Option<&RingLevel>) -> String {
	const CENTER: f32 = 36.0;
	const RADIUS: f32 = 26.0;
	let ring = Ring {
		center: CENTER,
		radius: RADIUS,
		width: 6.0,
	};
	let segment = |start, end, color| ring.arc(start, end, color);
	let mut arcs = String::new();
	if let Some(level) = level {
		// The mixer goes up to 150 %: the red turn never closes.
		let volume = level.volume.clamp(0.0, 2.0);
		let (white, red) = if level.muted {
			("#9aa0a6", "#5f6368")
		} else {
			("#e8eaed", "#e53935")
		};
		arcs += &segment(0.0, volume.min(1.0), white);
		arcs += &segment(0.0, volume - 1.0, red);
	}
	let svg = format!(
		r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 72 72" width="72" height="72">
	<circle cx="{CENTER}" cy="{CENTER}" r="{RADIUS}" fill="none" stroke="#5f6368" stroke-width="6"/>
	{arcs}
</svg>"##
	);
	let Some(mut canvas) = rasterize_svg(svg.as_bytes(), ACTION_IMAGE_SIZE) else {
		return String::new();
	};
	let mut icon = fit(icon.clone(), ACTION_ICON_SIZE);
	if level.is_some_and(|l| l.muted) {
		for pixel in icon.pixels_mut() {
			pixel[3] = (f32::from(pixel[3]) * 0.4).round() as u8;
		}
	}
	let offset = i64::from((ACTION_IMAGE_SIZE - ACTION_ICON_SIZE) / 2);
	imageops::overlay(&mut canvas, &icon, offset, offset);
	// Sent rarely, but OpenDeck copies it to its window with every message about the dial.
	encode(&canvas, CompressionType::Best)
}

/// Size the icon shrinks to while the dial is held, to make room for the hold ring.
const HOLD_ICON_SCALE: f32 = 0.78;

/// The icon pixmap with the dial's feedback effects: scaled by `scale` and shifted
/// sideways by `shift` pixels (see [`crate::animation::Effects`]), and while the dial is
/// held, smaller inside a ring that fills up to the long press (`hold`, 0 to 1).
pub fn decorated_icon(icon: &RgbaImage, scale: f32, shift: f32, hold: Option<f32>) -> String {
	// The icon makes room for the ring in the first quarter of the hold.
	let hold_scale = hold.map_or(1.0, |p| 1.0 - (1.0 - HOLD_ICON_SCALE) * (p * 4.0).min(1.0));
	let size = ((ICON_SIZE as f32 * scale * hold_scale).round() as u32).clamp(1, ICON_SIZE * 2);
	let scaled = imageops::resize(icon, size, size, imageops::FilterType::Triangle);
	let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
	let offset = (i64::from(ICON_SIZE) - i64::from(size)) / 2;
	imageops::overlay(&mut canvas, &scaled, offset + shift.round() as i64, offset);
	if let Some(progress) = hold {
		let half = ICON_SIZE as f32 / 2.0;
		let ring = Ring {
			center: half,
			radius: half - 2.0,
			width: 3.0,
		};
		let svg = format!(
			r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {ICON_SIZE} {ICON_SIZE}" width="{ICON_SIZE}" height="{ICON_SIZE}">{}{}</svg>"##,
			ring.arc(0.0, 1.0, "#3c4043"),
			ring.arc(0.0, progress.clamp(0.0, 1.0), "#e8eaed"),
		);
		if let Some(ring) = rasterize_svg(svg.as_bytes(), ICON_SIZE) {
			imageops::overlay(&mut canvas, &ring, 0, 0);
		}
	}
	to_data_url(&canvas)
}

/// The icon pixmap while switching apps: `old` leaves to the left (or the top, when
/// `vertical`) as `new` comes in from the other side. `t` goes from 0 (only `old`) to 1
/// (only `new`).
pub fn slide_frame(old: &RgbaImage, new: &RgbaImage, t: f32, vertical: bool) -> String {
	let travel = (ICON_SIZE + SLIDE_GAP) as f32;
	let shift = (travel * t.clamp(0.0, 1.0)).round() as i64;
	let at = |offset: i64| if vertical { (0, offset) } else { (offset, 0) };
	let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
	let (x, y) = at(-shift);
	imageops::overlay(&mut canvas, old, x, y);
	let (x, y) = at(travel as i64 - shift);
	imageops::overlay(&mut canvas, new, x, y);
	to_data_url(&canvas)
}

/// The icon pixmap while switching apps: `old` fades into `new` in place. `t` goes from
/// 0 to 1; `old_opacity` and `new_opacity` are each icon's own opacity (a muted app's
/// icon is dimmed).
pub fn crossfade_frame(
	old: &RgbaImage,
	new: &RgbaImage,
	t: f32,
	old_opacity: f32,
	new_opacity: f32,
) -> String {
	let t = t.clamp(0.0, 1.0);
	let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
	for (icon, alpha) in [(old, (1.0 - t) * old_opacity), (new, t * new_opacity)] {
		let mut layer = icon.clone();
		for pixel in layer.pixels_mut() {
			pixel[3] = (f32::from(pixel[3]) * alpha).round() as u8;
		}
		imageops::overlay(&mut canvas, &layer, 0, 0);
	}
	to_data_url(&canvas)
}

/// Most icons a grid shows (4 × 4).
pub const GRID_MAX: usize = 16;
/// Space between the icons of a grid, in pixels.
const GRID_GAP: u32 = 2;

/// Several icons in one: side by side for two, then in a grid of ever smaller squares
/// (2 × 2 up to 4, 3 × 3 up to 9, 4 × 4 up to [`GRID_MAX`]). A shorter last row is
/// centred. `cells`: each icon and its opacity.
pub fn grid(cells: &[(RgbaImage, f32)]) -> RgbaImage {
	let cells = &cells[..cells.len().min(GRID_MAX)];
	let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
	if cells.is_empty() {
		return canvas;
	}
	let count = cells.len() as u32;
	let columns = (1..).find(|c| c * c >= count).unwrap_or(1);
	let rows = count.div_ceil(columns);
	let cell = (ICON_SIZE - GRID_GAP * (columns - 1)) / columns;
	let span = |n: u32| n * cell + n.saturating_sub(1) * GRID_GAP;
	let top = (ICON_SIZE - span(rows)) / 2;
	for (row, chunk) in cells.chunks(columns as usize).enumerate() {
		let left = (ICON_SIZE - span(chunk.len() as u32)) / 2;
		for (column, (icon, opacity)) in chunk.iter().enumerate() {
			let mut small = imageops::resize(icon, cell, cell, imageops::FilterType::Triangle);
			for pixel in small.pixels_mut() {
				pixel[3] = (f32::from(pixel[3]) * opacity.clamp(0.0, 1.0)).round() as u8;
			}
			let x = left + column as u32 * (cell + GRID_GAP);
			let y = top + row as u32 * (cell + GRID_GAP);
			imageops::overlay(&mut canvas, &small, i64::from(x), i64::from(y));
		}
	}
	canvas
}

/// Smallest size of an icon while it zooms, as a share of [`ICON_SIZE`].
const ZOOM_MIN: f32 = 0.6;

/// The icon pixmap while switching apps: `old` shrinks and fades out during the first
/// half, then `new` grows back in with a small overshoot. `t` goes from 0 to 1, linearly.
pub fn zoom_frame(old: &RgbaImage, new: &RgbaImage, t: f32) -> String {
	let t = t.clamp(0.0, 1.0);
	let (icon, scale, alpha) = if t < 0.5 {
		let p = t * 2.0;
		// Ease-in: the old icon leaves quickly once it starts moving.
		let eased = p * p;
		(old, 1.0 - (1.0 - ZOOM_MIN) * eased, 1.0 - eased)
	} else {
		let p = t * 2.0 - 1.0;
		// Ease-out-back: overshoots by a few percent, then settles at full size.
		const C1: f32 = 1.70158;
		let q = p - 1.0;
		let back = 1.0 + (C1 + 1.0) * q * q * q + C1 * q * q;
		(new, ZOOM_MIN + (1.0 - ZOOM_MIN) * back, p.min(1.0))
	};
	let size = ((ICON_SIZE as f32 * scale).round() as u32).max(1);
	let mut scaled = imageops::resize(icon, size, size, imageops::FilterType::Triangle);
	for pixel in scaled.pixels_mut() {
		pixel[3] = (f32::from(pixel[3]) * alpha).round() as u8;
	}
	let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
	let offset = (i64::from(ICON_SIZE) - i64::from(size)) / 2;
	imageops::overlay(&mut canvas, &scaled, offset, offset);
	to_data_url(&canvas)
}

/// `img` as a PNG data URL, encoded fast: animations send 25 a second.
pub fn to_data_url<P>(img: &ImageBuffer<P, Vec<u8>>) -> String
where
	P: PixelWithColorType<Subpixel = u8>,
{
	encode(img, CompressionType::Fast)
}

fn encode<P>(img: &ImageBuffer<P, Vec<u8>>, compression: CompressionType) -> String
where
	P: PixelWithColorType<Subpixel = u8>,
{
	let mut png = Vec::new();
	let encoder = PngEncoder::new_with_quality(&mut png, compression, FilterType::Adaptive);
	if let Err(error) = img.write_with_encoder(encoder) {
		log::warn!("Could not encode icon: {error}");
		return String::new();
	}
	format!(
		"data:image/png;base64,{}",
		base64::engine::general_purpose::STANDARD.encode(png)
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn grid_layouts() {
		let red = (
			RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([255, 0, 0, 255])),
			1.0,
		);
		let alpha_at = |img: &RgbaImage, x, y| img.get_pixel(x, y)[3];
		// One icon fills the square.
		let one = grid(std::slice::from_ref(&red));
		assert_eq!(alpha_at(&one, 0, 0), 255);
		// Two side by side, centred vertically: empty above and below.
		let two = grid(&[red.clone(), red.clone()]);
		assert_eq!(alpha_at(&two, 10, 2), 0);
		assert_eq!(alpha_at(&two, 10, ICON_SIZE / 2), 255);
		assert_eq!(
			alpha_at(&two, ICON_SIZE / 2, ICON_SIZE / 2),
			0,
			"gap between them"
		);
		// Three: a 2 × 2 grid with the last one centred on its row.
		let three = grid(&[red.clone(), red.clone(), red.clone()]);
		assert_eq!(alpha_at(&three, 2, ICON_SIZE - 3), 0);
		assert_eq!(alpha_at(&three, ICON_SIZE / 2, ICON_SIZE - 3), 255);
		// Dimmed icons keep their place.
		let dim = grid(&[red.clone(), (red.0.clone(), 0.4)]);
		assert!(alpha_at(&dim, ICON_SIZE - 5, ICON_SIZE / 2) < 120);
	}

	#[test]
	fn device_icons_render() {
		for (name, svg) in DEVICE_ICONS {
			let icon = rasterize_svg(svg, ICON_SIZE).unwrap_or_else(|| panic!("{name}"));
			// Not blank: the glyph is drawn over the background.
			let center = icon.get_pixel(ICON_SIZE / 2, ICON_SIZE / 2);
			assert!(icon.pixels().any(|p| p != center), "{name}");
		}
	}

	#[test]
	fn crossfade_goes_from_old_to_new_icon() {
		let old = RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([255, 0, 0, 255]));
		let new = RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([0, 0, 255, 255]));
		let frame = |t| from_data_url(&crossfade_frame(&old, &new, t, 1.0, 1.0)).unwrap();
		assert_eq!(frame(0.0), old);
		assert_eq!(frame(1.0), new);
		let middle = *frame(0.5).get_pixel(0, 0);
		assert!(middle[0] > 0 && middle[2] > 0);
	}

	#[test]
	fn zoom_goes_from_old_to_new_icon() {
		let old = RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([255, 0, 0, 255]));
		let new = RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([0, 0, 255, 255]));
		let frame = |t| from_data_url(&zoom_frame(&old, &new, t)).unwrap();
		assert_eq!(frame(0.0), old);
		assert_eq!(frame(1.0), new);
		// Halfway, both are gone: the corner is empty.
		assert_eq!(frame(0.5).get_pixel(0, 0)[3], 0);
	}

	#[test]
	fn slide_goes_from_old_to_new_icon() {
		let old = RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([255, 0, 0, 255]));
		let new = RgbaImage::from_pixel(ICON_SIZE, ICON_SIZE, Rgba([0, 0, 255, 255]));
		for vertical in [false, true] {
			let frame = |t| from_data_url(&slide_frame(&old, &new, t, vertical)).unwrap();
			assert_eq!(frame(0.0), old);
			assert_eq!(frame(1.0), new);
			let middle = frame(0.5);
			let last = ICON_SIZE - 1;
			let (start, end) = if vertical {
				((0, 0), (0, last))
			} else {
				((0, 0), (last, 0))
			};
			assert_eq!(middle.get_pixel(start.0, start.1), &Rgba([255, 0, 0, 255]));
			assert_eq!(middle.get_pixel(end.0, end.1), &Rgba([0, 0, 255, 255]));
		}
	}

	#[test]
	fn gzipped_svg_is_rendered() {
		use std::io::Write;
		let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
		encoder.write_all(FALLBACK_SVG).unwrap();
		let svgz = encoder.finish().unwrap();
		let plain = rasterize_svg(FALLBACK_SVG, ICON_SIZE).unwrap();
		assert_eq!(rasterize_svg(&svgz, ICON_SIZE).unwrap(), plain);
	}

	#[test]
	fn check_frames_render() {
		let frames = check_frames();
		assert_eq!(frames.len(), CHECK_FRAME_COUNT);
		assert!(
			frames
				.iter()
				.all(|f| f.starts_with("data:image/png;base64,"))
		);
	}

	#[test]
	fn fallback_icon_renders() {
		assert!(fallback_icon().starts_with("data:image/png;base64,"));
	}

	#[test]
	fn fit_keeps_aspect_ratio() {
		let img = fit(RgbaImage::from_pixel(100, 50, Rgba([255, 0, 0, 255])), 56);
		assert_eq!(img.dimensions(), (56, 56));
		assert_eq!(img.get_pixel(28, 28)[0], 255);
		assert_eq!(img.get_pixel(28, 2)[3], 0);
	}
}
