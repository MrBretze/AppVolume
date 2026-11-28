//! Icons of Flatpak apps, read on the host when the plugin runs inside the OpenDeck Flatpak.
//!
//! Flatpak apps install their `.desktop` file and icons under
//! `/var/lib/flatpak/exports/share` and `~/.local/share/flatpak/exports/share`. The
//! OpenDeck sandbox does not see those directories, but OpenDeck may run commands on the
//! host (`flatpak-spawn --host`). The plugin uses that only to list and read these files.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// A host command that takes longer is abandoned.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Largest listing accepted from [`LIST_SCRIPT`].
const MAX_LISTING_BYTES: u64 = 16 * 1024 * 1024;
/// Where the listed files must be: the Flatpak export directories.
const EXPORTS: &str = "/flatpak/exports/share/";

/// Separates the records printed by [`LIST_SCRIPT`].
const RECORD: char = '\u{1e}';

/// Prints every Flatpak `.desktop` file (`D <path>` then its contents) and every hicolor
/// icon (`I <path>`) of the system and user installations.
const LIST_SCRIPT: &str = r#"
for d in /var/lib/flatpak/exports/share "$HOME/.local/share/flatpak/exports/share"; do
	[ -d "$d" ] || continue
	for f in "$d"/applications/*.desktop; do
		[ -f "$f" ] && { printf '\036D %s\n' "$f"; cat "$f"; }
	done
	[ -d "$d/icons/hicolor" ] && find "$d/icons/hicolor" \( -name '*.png' -o -name '*.svg' -o -name '*.svgz' \) -exec printf '\036I %s\n' {} +
done
"#;

/// What the host has, or an empty index outside the Flatpak (the directories are then
/// searched like any other).
pub struct HostFiles {
	/// `.desktop` files: path and contents.
	pub desktop_files: Vec<(PathBuf, String)>,
	/// Icon name → `(hicolor subdirectory, host path)`.
	icons: HashMap<String, Vec<(String, PathBuf)>>,
	/// Every icon path listed, the only ones [`read`] reads.
	known: HashSet<PathBuf>,
}

pub static HOST: LazyLock<HostFiles> = LazyLock::new(|| {
	if !needed() {
		return HostFiles::parse("");
	}
	let output = run(&["sh", "-c", LIST_SCRIPT], MAX_LISTING_BYTES).unwrap_or_default();
	let files = HostFiles::parse(&String::from_utf8_lossy(&output));
	log::info!(
		"Flatpak apps on the host: {} desktop files, {} icons",
		files.desktop_files.len(),
		files.known.len()
	);
	files
});

/// Inside the OpenDeck Flatpak, and the Flatpak export directories are not visible.
fn needed() -> bool {
	Path::new("/.flatpak-info").exists() && !Path::new("/var/lib/flatpak/exports/share").is_dir()
}

impl HostFiles {
	fn parse(output: &str) -> Self {
		let mut files = Self {
			desktop_files: Vec::new(),
			icons: HashMap::new(),
			known: HashSet::new(),
		};
		for record in output.split(RECORD).filter(|r| !r.is_empty()) {
			let (header, body) = record.split_once('\n').unwrap_or((record, ""));
			if let Some(path) = header.strip_prefix("D ") {
				if is_exported(path, "applications/") && path.ends_with(".desktop") {
					files
						.desktop_files
						.push((PathBuf::from(path), body.to_owned()));
				}
			} else if let Some(path) = header.strip_prefix("I ")
				&& is_exported(path, "icons/hicolor/")
				&& super::linux::is_icon_file(Path::new(path))
			{
				files.add_icon(PathBuf::from(path));
			}
		}
		files
	}

	fn add_icon(&mut self, path: PathBuf) {
		let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
			return;
		};
		// …/icons/hicolor/<size>/<context>/<name>.<ext>
		let mut parents = path.ancestors().skip(1);
		let (Some(context), Some(size)) = (parents.next(), parents.next()) else {
			return;
		};
		let dir = format!(
			"{}/{}",
			size.file_name().unwrap_or_default().to_string_lossy(),
			context.file_name().unwrap_or_default().to_string_lossy()
		);
		self.icons
			.entry(name.to_owned())
			.or_default()
			.push((dir, path.clone()));
		self.known.insert(path);
	}

	/// The host's hicolor icon `name`, in the first of `dirs` (hicolor's subdirectories,
	/// best size first) that has it.
	pub fn find(&self, name: &str, dirs: &[String]) -> Option<PathBuf> {
		let found = self.icons.get(name)?;
		dirs.iter()
			.find_map(|dir| found.iter().find(|(d, _)| d == dir))
			.or_else(|| found.first())
			.map(|(_, path)| path.clone())
	}
}

/// A plain absolute path under a Flatpak export directory's `subdir`. File names are
/// chosen by the installed apps: one with a line break could otherwise slip another path
/// into the listing.
fn is_exported(path: &str, subdir: &str) -> bool {
	path.starts_with('/')
		&& !path.chars().any(char::is_control)
		&& !path.split('/').any(|part| part == "..")
		&& path
			.find(EXPORTS)
			.is_some_and(|at| path[at + EXPORTS.len()..].starts_with(subdir))
}

/// Contents of an icon file listed by [`HOST`].
pub fn read(path: &Path) -> Option<Vec<u8>> {
	if !HOST.known.contains(path) {
		return None;
	}
	run(&["cat", "--", path.to_str()?], super::MAX_ICON_BYTES)
}

/// Run a command on the host and return its output, or `None` if it fails, hangs or
/// prints more than `max_bytes`.
fn run(args: &[&str], max_bytes: u64) -> Option<Vec<u8>> {
	let mut child = Command::new("flatpak-spawn")
		.arg("--host")
		.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.spawn()
		.map_err(|error| log::warn!("flatpak-spawn: {error}"))
		.ok()?;
	// Read on another thread so that a full pipe cannot block the timeout.
	let mut stdout = child.stdout.take()?;
	let reader = std::thread::spawn(move || {
		let mut out = Vec::new();
		// One byte more than allowed, to tell a full output from a cut one.
		(&mut stdout)
			.take(max_bytes + 1)
			.read_to_end(&mut out)
			.map(|_| out)
	});
	let started = Instant::now();
	let status = loop {
		match child.try_wait() {
			Ok(Some(status)) => break status,
			Ok(None) if started.elapsed() < TIMEOUT => {
				std::thread::sleep(Duration::from_millis(20))
			}
			_ => {
				log::warn!("flatpak-spawn {args:?} did not finish, giving up");
				let _ = child.kill();
				let _ = child.wait();
				return None;
			}
		}
	};
	let out = reader.join().ok()?.ok()?;
	if out.len() as u64 > max_bytes {
		log::warn!("flatpak-spawn {args:?}: output too large, ignored");
		return None;
	}
	status.success().then_some(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_the_host_listing() {
		let output = "\u{1e}D /var/lib/flatpak/exports/share/applications/app.zen_browser.zen.desktop\n[Desktop Entry]\nIcon=app.zen_browser.zen\n\u{1e}I /var/lib/flatpak/exports/share/icons/hicolor/64x64/apps/app.zen_browser.zen.png\n\u{1e}I /var/lib/flatpak/exports/share/icons/hicolor/scalable/apps/app.zen_browser.zen.svg\n";
		let files = HostFiles::parse(output);
		assert_eq!(files.desktop_files.len(), 1);
		assert!(
			files.desktop_files[0]
				.1
				.contains("Icon=app.zen_browser.zen")
		);
		let dirs = ["scalable/apps".to_owned(), "64x64/apps".to_owned()];
		assert_eq!(
			files.find("app.zen_browser.zen", &dirs),
			Some(PathBuf::from(
				"/var/lib/flatpak/exports/share/icons/hicolor/scalable/apps/app.zen_browser.zen.svg"
			))
		);
		assert_eq!(files.find("other", &dirs), None);
	}

	#[test]
	fn rejects_paths_outside_the_exports() {
		let output = concat!(
			"\u{1e}I /var/lib/flatpak/exports/share/icons/hicolor/48x48/apps/good.png\n",
			"\u{1e}I /var/lib/flatpak/exports/share/icons/hicolor/../../../../../../home/u/.ssh/id.png\n",
			"\u{1e}I /home/u/.ssh/id_rsa\n",
			"\u{1e}I /var/lib/flatpak/exports/share/icons/hicolor/48x48/apps/notes.txt\n",
			"\u{1e}D /etc/passwd\nroot:x:0:0\n",
		);
		let files = HostFiles::parse(output);
		assert_eq!(files.known.len(), 1);
		assert!(files.icons.contains_key("good"));
		assert!(files.desktop_files.is_empty());
	}
}
