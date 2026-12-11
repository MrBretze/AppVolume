//! Commands run on the host (Linux). Inside the OpenDeck Flatpak they go through
//! `flatpak-spawn --host`, which the OpenDeck Flatpak allows; outside it they run directly.
//! Arguments are passed one by one, never through a shell line built from data.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A host command that takes longer is abandoned.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The plugin runs inside a Flatpak sandbox.
pub fn sandboxed() -> bool {
	Path::new("/.flatpak-info").exists()
}

/// A command for the host: `args[0]` is the program.
pub fn command(args: &[&str]) -> Command {
	let mut command = if sandboxed() {
		let mut command = Command::new("flatpak-spawn");
		// --watch-bus: the host process ends with flatpak-spawn.
		command.args(["--host", "--watch-bus"]).args(args);
		command
	} else {
		let mut command = Command::new(args[0]);
		command.args(&args[1..]);
		command
	};
	command.stdin(Stdio::null()).stderr(Stdio::null());
	// SAFETY: prctl is async-signal-safe. The child is killed when the thread that started
	// it ends, so that a long-running command (`busctl monitor`) cannot outlive the plugin.
	unsafe {
		command.pre_exec(|| {
			if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == 0 {
				Ok(())
			} else {
				Err(std::io::Error::last_os_error())
			}
		});
	}
	command
}

/// Run a host command and return its output if it succeeds within [`TIMEOUT`] and prints
/// at most `max_bytes`.
pub fn output(args: &[&str], max_bytes: u64) -> Option<Vec<u8>> {
	let mut child = command(args)
		.stdout(Stdio::piped())
		.spawn()
		.map_err(|error| log::warn!("{}: {error}", args[0]))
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
				log::warn!("{} did not finish, giving up", args[0]);
				let _ = child.kill();
				let _ = child.wait();
				return None;
			}
		}
	};
	let out = reader.join().ok()?.ok()?;
	if out.len() as u64 > max_bytes {
		log::warn!("{}: output too large, ignored", args[0]);
		return None;
	}
	status.success().then_some(out)
}
