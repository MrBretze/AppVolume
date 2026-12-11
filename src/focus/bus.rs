//! The session D-Bus, through command-line tools on the host (inside the OpenDeck Flatpak
//! the plugin may only talk to a few bus names itself). `busctl` (systemd) when there is
//! one, else `dbus-send` and `dbus-monitor`, which come with D-Bus on every distribution.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Stdio};

use serde_json::Value;

/// Longest output line read: a message is a few hundred bytes.
const MAX_LINE: u64 = 64 * 1024;
/// Longest string argument kept.
const MAX_STRING: usize = 1024;

#[derive(Clone, Copy, Debug)]
pub enum Bus {
	Busctl,
	DbusTools,
}

/// A message seen by [`Monitor`].
#[derive(Debug, Default, PartialEq)]
pub struct Message {
	/// Unique name of the sender (`:1.20`), or `org.freedesktop.DBus` for the bus itself,
	/// which no client can impersonate.
	pub sender: String,
	pub interface: String,
	pub member: String,
	/// Arguments: strings and numbers.
	pub args: Vec<Value>,
}

impl Bus {
	/// The tools the host has: a `busctl` that reaches the session bus and prints JSON
	/// (systemd 240 or later), else `dbus-send` and `dbus-monitor`.
	pub fn find() -> Option<Self> {
		let works = |script: &str| crate::host::output(&["sh", "-c", script], 1 << 20).is_some();
		if works("busctl --user --json=short list >/dev/null 2>&1") {
			Some(Bus::Busctl)
		} else if works("command -v dbus-send && command -v dbus-monitor") {
			Some(Bus::DbusTools)
		} else {
			None
		}
	}

	/// Call a method with string arguments and return the reply's arguments.
	pub fn call(
		self,
		destination: &str,
		path: &str,
		interface: &str,
		method: &str,
		args: &[&str],
	) -> Result<Vec<Value>, String> {
		let output = match self {
			Bus::Busctl => {
				let signature = "s".repeat(args.len());
				let mut command = vec![
					"busctl",
					"--user",
					"--json=short",
					"call",
					destination,
					path,
					interface,
					method,
				];
				if !args.is_empty() {
					command.push(&signature);
					command.extend(args);
				}
				let out = crate::host::output(&command, MAX_LINE).ok_or("busctl call failed")?;
				let reply: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
				return Ok(reply["data"].as_array().cloned().unwrap_or_default());
			}
			Bus::DbusTools => {
				let dest = format!("--dest={destination}");
				let member = format!("{interface}.{method}");
				let strings: Vec<String> = args.iter().map(|a| format!("string:{a}")).collect();
				let mut command = vec![
					"dbus-send",
					"--session",
					"--print-reply=literal",
					&dest,
					path,
					&member,
				];
				command.extend(strings.iter().map(String::as_str));
				crate::host::output(&command, MAX_LINE).ok_or("dbus-send failed")?
			}
		};
		// `--print-reply=literal`: one value per line, numbers after their type.
		Ok(String::from_utf8_lossy(&output)
			.split_whitespace()
			.filter(|word| !matches!(*word, "int32" | "uint32" | "boolean"))
			.map(|word| Value::String(word.to_owned()))
			.collect())
	}

	/// Watch the bus for messages matching `rules` (D-Bus match rules).
	pub fn monitor(self, rules: &[&str]) -> Result<Monitor, String> {
		let mut command = match self {
			Bus::Busctl => {
				let mut args = vec!["busctl", "--user", "--json=short", "monitor"];
				let rules: Vec<String> = rules.iter().map(|r| format!("--match={r}")).collect();
				args.extend(rules.iter().map(String::as_str));
				crate::host::command(&args)
			}
			Bus::DbusTools => {
				let mut args = vec!["dbus-monitor", "--session"];
				args.extend(rules);
				crate::host::command(&args)
			}
		};
		let mut child = command
			.stdout(Stdio::piped())
			.spawn()
			.map_err(|e| format!("bus monitor: {e}"))?;
		let stdout = child.stdout.take().ok_or("no monitor output")?;
		Ok(Monitor {
			bus: self,
			child,
			reader: BufReader::new(stdout),
			dbus_monitor: DbusMonitorParser::default(),
		})
	}
}

/// A running `busctl monitor` or `dbus-monitor`; killed when dropped.
pub struct Monitor {
	bus: Bus,
	child: Child,
	reader: BufReader<ChildStdout>,
	dbus_monitor: DbusMonitorParser,
}

impl Drop for Monitor {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
	}
}

impl Monitor {
	/// The next message, blocking. `arity` tells how many arguments a member has, so that
	/// a `dbus-monitor` message is complete without waiting for the next one. `None`: the
	/// monitor ended.
	pub fn next(&mut self, arity: impl Fn(&str) -> usize) -> Option<Message> {
		let mut line = String::new();
		loop {
			line.clear();
			let read = (&mut self.reader)
				.take(MAX_LINE)
				.read_line(&mut line)
				.ok()?;
			if read == 0 {
				return self.dbus_monitor.pending.take();
			}
			let message = match self.bus {
				Bus::Busctl => parse_busctl(&line),
				Bus::DbusTools => self.dbus_monitor.feed(&line, &arity),
			};
			if message.is_some() {
				return message;
			}
		}
	}
}

/// `dbus-monitor` prints a message over several lines: a header, then one indented line
/// per argument.
#[derive(Default)]
struct DbusMonitorParser {
	/// The message being read.
	pending: Option<Message>,
}

impl DbusMonitorParser {
	/// Read one line; returns a message once it is complete: when it has as many
	/// arguments as `arity` says its member has, or when the next one starts.
	fn feed(&mut self, line: &str, arity: &impl Fn(&str) -> usize) -> Option<Message> {
		if let Some(header) = parse_dbus_monitor_header(line) {
			return self.pending.replace(header);
		}
		let message = self.pending.as_mut()?;
		let value = line.trim();
		if let Some(text) = value.strip_prefix("string \"") {
			let text = text.strip_suffix('"').unwrap_or(text);
			message
				.args
				.push(Value::String(text.chars().take(MAX_STRING).collect()));
		} else if let Some((kind, number)) = value.split_once(' ')
			&& matches!(kind, "int32" | "uint32" | "int64" | "uint64")
			&& let Ok(number) = number.parse::<i64>()
		{
			message.args.push(Value::from(number));
		}
		let done = message.args.len() >= arity(&message.member);
		if done { self.pending.take() } else { None }
	}
}

/// A `busctl --json=short monitor` line.
fn parse_busctl(line: &str) -> Option<Message> {
	let message: Value = serde_json::from_str(line).ok()?;
	let text = |key: &str| message[key].as_str().unwrap_or_default().to_owned();
	Some(Message {
		sender: text("sender"),
		interface: text("interface"),
		member: text("member"),
		args: message["payload"]["data"]
			.as_array()
			.cloned()
			.unwrap_or_default()
			.into_iter()
			.map(|v| match v {
				Value::String(s) => Value::String(s.chars().take(MAX_STRING).collect()),
				other => other,
			})
			.collect(),
	})
}

/// A `dbus-monitor` header line: `method call time=… sender=:1.19 -> destination=…
/// serial=… path=/focus; interface=…; member=window`.
fn parse_dbus_monitor_header(line: &str) -> Option<Message> {
	let line = line.trim_end();
	if !(line.starts_with("method call ") || line.starts_with("signal ")) {
		return None;
	}
	let field = |name: &str| {
		line.split([' ', ';'])
			.find_map(|word| word.strip_prefix(name))
			.unwrap_or_default()
			.to_owned()
	};
	Some(Message {
		sender: field("sender="),
		interface: field("interface="),
		member: field("member="),
		args: Vec::new(),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_both_monitors() {
		let json = r#"{"type":"method_call","sender":":1.19","interface":"com.mrbretzel.appvolume.Focus","member":"closed","payload":{"type":"s","data":["{abc}"]}}"#;
		let message = parse_busctl(json).unwrap();
		assert_eq!(
			(message.sender.as_str(), message.member.as_str()),
			(":1.19", "closed")
		);
		assert_eq!(message.args, [Value::from("{abc}")]);

		let header = "method call time=1797014042.300263 sender=:1.19 -> destination=com.mrbretzel.appvolume.focus serial=170062 path=/focus; interface=com.mrbretzel.appvolume.Focus; member=window\n";
		let message = parse_dbus_monitor_header(header).unwrap();
		assert_eq!(message.sender, ":1.19");
		assert_eq!(message.interface, "com.mrbretzel.appvolume.Focus");
		assert_eq!(message.member, "window");
		let signal = "signal time=1 sender=org.freedesktop.DBus -> destination=(null destination) serial=4 path=/org/freedesktop/DBus; interface=org.freedesktop.DBus; member=NameOwnerChanged";
		assert_eq!(
			parse_dbus_monitor_header(signal).unwrap().sender,
			"org.freedesktop.DBus"
		);
		assert!(parse_dbus_monitor_header("   string \"x\"").is_none());
	}

	#[test]
	fn reads_dbus_monitor_messages() {
		let arity = |member: &str| if member == "window" { 3 } else { 1 };
		let mut parser = DbusMonitorParser::default();
		let lines = [
			"signal time=1 sender=org.freedesktop.DBus -> destination=:1.5 serial=1 path=/org/freedesktop/DBus; interface=org.freedesktop.DBus; member=NameAcquired\n",
			"   string \":1.5\"\n",
			"method call time=2 sender=:1.19 -> destination=x serial=2 path=/focus; interface=com.mrbretzel.appvolume.Focus; member=window\n",
			"   int32 20926\n",
			"   string \"{87789c25}\"\n",
			"   string \"Minecraft* Forge 1.20.1\"\n",
		];
		let messages: Vec<Message> = lines
			.iter()
			.filter_map(|line| parser.feed(line, &arity))
			.collect();
		assert_eq!(messages.len(), 2);
		assert_eq!(messages[0].member, "NameAcquired");
		// Complete as soon as its last argument is read.
		assert_eq!(messages[1].member, "window");
		assert_eq!(
			messages[1].args,
			[
				Value::from(20926),
				Value::from("{87789c25}"),
				Value::from("Minecraft* Forge 1.20.1")
			]
		);
	}
}
