mod action;
mod animation;
mod audio;
mod config;
mod dial;
mod focus;
#[cfg(target_os = "linux")]
mod host;
mod i18n;
mod icons;
mod marquee;
mod names;
mod render;
mod state;
#[cfg(target_os = "linux")]
mod x11;

use std::time::{Duration, Instant};

use openaction::*;

/// Fallback refresh period, for changes the backend does not report (every backend reports
/// its own changes as they happen: PulseAudio events, Windows audio notifications, Core
/// Audio listeners).
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Resend every dial's whole screen this often, in case the host lost it without an event
/// (device reconnections and wake-ups are handled as they happen).
const FULL_REDRAW_INTERVAL: Duration = Duration::from_secs(30);
/// Wait this long after a change event so bursts of events cause one refresh.
const EVENT_DEBOUNCE: Duration = Duration::from_millis(100);

/// `appvolume --list`: print what the plugin sees, to check audio and icon access by hand.
fn print_diagnostics() {
	// Window titles and icons name apps: track the windows first, as the plugin does.
	focus::start(std::sync::Arc::new(|| {}));
	let started = Instant::now();
	while !focus::available() && started.elapsed() < Duration::from_secs(3) {
		std::thread::sleep(Duration::from_millis(50));
	}
	if focus::available() {
		// The script lists the open windows right after it starts.
		std::thread::sleep(Duration::from_millis(800));
	}
	let backend = audio::backend();
	match backend.apps() {
		Ok(apps) if apps.is_empty() => println!("No application is playing audio."),
		Ok(apps) => {
			for app in apps {
				let rendered = icons::app_icon(&app.icon) != icons::fallback_icon();
				let icon = match (icons::icon_source(&app.icon), rendered) {
					(Some(source), true) => format!("icon {source}"),
					(Some(source), false) => format!("icon {source} (unreadable)"),
					(None, true) => "icon found".to_owned(),
					(None, false) => "no icon found".to_owned(),
				};
				println!(
					"{} [{}]: {:.0}%{}, output {}, {icon} (tried {:?}), reports {:?}",
					audio::display_name(&app.key, &app.name),
					app.key,
					app.volume * 100.0,
					if app.muted { " (muted)" } else { "" },
					app.output_id.as_deref().unwrap_or("?"),
					app.icon.names,
					app.reported,
				);
			}
		}
		Err(error) => println!("Applications: {error}"),
	}
	for flow in [audio::Flow::Output, audio::Flow::Input] {
		match backend.device_levels(flow) {
			Ok(levels) => {
				for level in levels {
					println!(
						"{flow:?}: {} [{}]: {:.0}%{}, {:?}{}",
						level.name,
						level.id,
						level.volume * 100.0,
						if level.muted { " (muted)" } else { "" },
						level.kind,
						if level.is_default { ", default" } else { "" },
					);
				}
			}
			Err(error) => println!("{flow:?} devices: {error}"),
		}
	}
}

/// `appvolume --focus`: print the focused window and the app it matches, for 20 s.
fn print_focus() {
	simplelog::SimpleLogger::init(log::LevelFilter::Info, simplelog::Config::default()).ok();
	let backend = audio::backend();
	focus::start(std::sync::Arc::new(move || {
		let Some(focused) = focus::current() else {
			return;
		};
		let apps = backend.apps().unwrap_or_default();
		let app = apps.iter().find(|a| focus::matches(a, &focused));
		println!(
			"Focused: process {:?}, names {:?} -> {}",
			focused.process,
			focused.names,
			app.map_or("no app playing audio".to_owned(), |a| a.key.clone())
		);
	}));
	std::thread::sleep(Duration::from_secs(20));
	if !focus::available() {
		println!("The focused window is not tracked on this system.");
	}
}

/// Plugin-wide events: the global settings edited in the property inspector, and the
/// moments the host may have lost what the dials show.
struct GlobalHandler;

/// Send every dial's whole screen again, and re-read the mixer (in the refresh loop: host
/// events are handled one at a time and must not wait for the audio server).
fn resync() {
	state::forget_all_sent();
	state::request_redraw();
	state::PLUGIN.changed.notify_one();
}

#[async_trait]
impl global_events::GlobalEventHandler for GlobalHandler {
	async fn plugin_ready(&self) -> OpenActionResult<()> {
		get_global_settings().await
	}

	async fn did_receive_global_settings(
		&self,
		event: global_events::DidReceiveGlobalSettingsEvent,
	) -> OpenActionResult<()> {
		config::set(&event.payload.settings);
		// Language or maximum volume may have changed: send every screen again.
		state::forget_all_sent();
		state::request_redraw();
		Ok(())
	}

	async fn device_did_connect(
		&self,
		_event: global_events::DeviceDidConnectEvent,
	) -> OpenActionResult<()> {
		log::info!("Device connected: sending every screen again");
		resync();
		Ok(())
	}

	async fn system_did_wake_up(
		&self,
		_event: global_events::SystemDidWakeUpEvent,
	) -> OpenActionResult<()> {
		// The audio server may have restarted while the computer slept.
		log::info!("System woke up: sending every screen again");
		resync();
		Ok(())
	}
}

#[tokio::main]
async fn main() -> OpenActionResult<()> {
	let args: Vec<String> = std::env::args().collect();
	if args.iter().any(|a| a == "--list") {
		i18n::init(&args);
		print_diagnostics();
		return Ok(());
	}
	if args.iter().any(|a| a == "--focus") {
		i18n::init(&args);
		print_focus();
		return Ok(());
	}

	{
		use simplelog::*;
		// The logger accepts Debug; the "Debug logs" setting moves the global max level
		// (config::apply_log_level). Only this plugin and the OpenAction crate are logged:
		// dependencies are too chatty.
		let filter = ConfigBuilder::new()
			.add_filter_allow_str("appvolume")
			.add_filter_allow_str("openaction")
			.build();
		if let Err(error) = TermLogger::init(
			LevelFilter::Debug,
			filter,
			TerminalMode::Stdout,
			ColorChoice::Never,
		) {
			eprintln!("Logger initialization failed: {error}");
		}
		config::apply_log_level(config::DEBUG_DEFAULT);
		i18n::init(&args);
		log::info!("AppVolume {} started", env!("CARGO_PKG_VERSION"));
	}

	let plugin = &*state::PLUGIN;
	let changed = plugin.changed.clone();
	plugin
		.backend
		.watch(std::sync::Arc::new(move || changed.notify_one()));
	let changed = plugin.changed.clone();
	focus::start(std::sync::Arc::new(move || changed.notify_one()));

	tokio::spawn(state::render_dials());
	tokio::spawn(async {
		let mut last_full_redraw = Instant::now();
		loop {
			state::refresh().await;
			dial::expire_output_modes();
			dial::switch_inactive_dials().await;
			if last_full_redraw.elapsed() > FULL_REDRAW_INTERVAL {
				state::forget_all_sent();
				last_full_redraw = Instant::now();
			}
			state::request_redraw();
			action::update_inspectors().await;

			tokio::select! {
				_ = state::PLUGIN.changed.notified() => tokio::time::sleep(EVENT_DEBOUNCE).await,
				_ = tokio::time::sleep(REFRESH_INTERVAL) => {}
			}
		}
	});

	register_action(action::AppVolumeAction).await;
	global_events::set_global_event_handler(&GlobalHandler);

	run(args).await
}
