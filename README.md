# App Volume

An [OpenDeck](https://github.com/nekename/OpenDeck) plugin that turns each Stream Deck+ dial
into a volume mixer: for one application, the application in the foreground, a list of
applications, or an audio device (speakers, headphones, microphones). Built on the
[OpenAction API](https://openaction.amankhanna.me/) with the
[`openaction`](https://crates.io/crates/openaction) crate.

![Demo on a Stream Deck+: a dial following the focused app, an application list, the default output switched to headphones, and the microphone muted](docs/demo.gif)

> **Alpha.** Tested on Linux (OpenDeck Flatpak, PipeWire, KDE Plasma) with a Stream Deck+.
> Expect rough edges.

## Installation

Download `AppVolume-<version>.zip` from the
[releases](https://github.com/MrBretze/AppVolume/releases), then in OpenDeck use Plugins →
"Install from file", and restart OpenDeck. On Linux with the OpenDeck Flatpak, also grant
audio access (see [below](#linux-opendeck-flatpak-permissions)).

The zip contains executables for Linux x86_64, Linux ARM64, Windows x86_64 and macOS (one
universal executable). OpenDeck picks the right one.

| Platform | Status |
| --- | --- |
| Linux x86_64 | Tested with OpenDeck (Flatpak) on KDE Plasma, PipeWire |
| Linux ARM64 | Built and unit-tested automatically, not tried on a real machine |
| Windows 10 / 11 | Built and unit-tested automatically, not tried yet |
| macOS | Audio devices only, outputs and microphones (see below). Built and unit-tested automatically, not tried yet |

## Usage

Drag the **App volume** action onto a dial. Each dial controls one application, or one
output device or microphone (on macOS, always a device: see [Platform support](#platform-support)).

**Volume mode** (default)

| Input | Effect |
| --- | --- |
| Turn | Volume ±5 % (±1 % while the dial is held down) |
| Click | Next application that is playing audio, or next device (or mute / unmute, see [Settings](#settings)) |
| Hold (0.5 s) | Enter output mode |

Tapping the dial's part of the touch screen works like a click, and holding it like a long
press.

The LCD shows the app icon, its name, the volume and a bar. On Linux the volume goes up to
150 %; the part above 100 % is drawn in red. A muted app's icon and bar are dimmed. A dial
keeps its app across restarts: if the app is not playing, the dial shows "Not playing" until
it plays again ("Unplugged" for a device).

Changes are animated: the bar glides to the new volume, screens fade into each other, and
switching apps plays the dial's effect (zoom, crossfade, slide left or slide up). A name
longer than the screen (16 characters) scrolls: it rests 2 s, moves one character every
250 ms to its end, rests, and starts over.

**Which app a dial controls** (the dial's *Controls* setting)

- **One application** (default): the app chosen in the settings, or the next one playing at
  each click. With no app chosen, dials pick different apps by position.
- **Focused application**: the app in the foreground. While the foreground app plays no
  sound (a file manager, OpenDeck itself…), the dial keeps the last one that did. A click
  mutes it. Windows, and Linux with KDE Plasma (see [Focused application on
  Linux](#focused-application-on-linux)).
- **Application list**: tick several apps; a click goes to the next ticked app that is
  playing. The icon shows every ticked app, side by side for two, then in a grid of ever
  smaller squares (up to 4 × 4); the app the dial is on is bright, the others dimmed.
- **Audio device**: an output device or a **microphone** itself, like the system volume.
  Either the **default output** or **default microphone** (whichever device it is; holding
  the dial changes the system default) or one chosen device. Set the click to mute / unmute
  to mute the microphone during a call. A "next application" click goes to the next device.
  The icon shows the kind of device: speakers, headphones, display (HDMI, DisplayPort),
  AirPlay, virtual or microphone.
- **Device list**: tick several devices (outputs, microphones, default ones included); a
  click goes to the next ticked device that is connected, and the icon shows them all in a
  grid like the application list. Holding the dial on a default device changes it.

In OpenDeck's window, each dial shows the plugin's ring around the icon of its app; the ring
fills with the app's volume (one turn is 100 %, the extra goes round again in red).

**Output mode**

| Input | Effect |
| --- | --- |
| Turn | Browse output devices, or microphones for a microphone dial (nothing changes yet) |
| Click | Move the app to the shown output, or make the shown device the system default; back to volume mode |
| Hold (0.5 s) | Cancel, back to volume mode |

Output mode closes by itself after 30 s without input (each dial turn restarts the countdown).
After a change, a green check confirms it. A dial bound to one chosen device has no output
mode.

## Settings

Click a dial in OpenDeck to open its settings.

- **This dial**: what it controls (one application, or automatic by position; the
  focused application; a list of applications; an audio device; a list of devices), what a
  click does (next application or device, or mute / unmute), the effect when it changes
  application (zoom, crossfade, slide left or slide up), and **Switch when silent**: when its
  app stops playing (or its device is unplugged) for 3 s, the dial goes to another one that
  plays, preferably one no other dial shows, and keeps it. A list dial stays within its
  list; a Focused dial already keeps the last app that played. The list of apps and devices updates
  while the settings are open.
- **All dials**: volume step, fine step (dial held down), maximum volume (Linux, up to
  150 %), long-press duration, output-mode timeout, screen language (automatic, English,
  French) and debug logs.

## Application names

An app with a window is shown with the **window's title and icon** ("Minecraft* Forge
1.20.1" with the modpack's icon), on Windows and on Linux with KDE Plasma. A title longer
than 32 characters (twice what the screen shows, such as a web page in a browser) gives way
to the app's own name; the window's icon stays. The plugin ties the audio to the window by process, even across Flatpak
sandboxes (Minecraft started from the Prism Launcher Flatpak), else by app (Flatpak app id,
executable). A name set in `app-names.json` still wins.

Without a window, some apps report the name of the engine they play through rather than
their own: Musify says "mpv" (libmpv), Minecraft says "Java". On Linux the plugin then shows
the name the app's desktop file gives it, as the taskbar does ("Musify", "Prism Launcher"),
else its executable.

Other apps report an unclear name (Discord: "WEBRTC VoiceEngine", KDE: "plasmashell").
`app-names.json` in the plugin folder maps them to the name to show:

```json
"names": {
	"WEBRTC VoiceEngine": "Discord",
	"plasmashell": "@system",
	"gsd-*": "@system"
}
```

- The left side is compared, ignoring case, with the Flatpak app id, then the executable,
  then the stream's application name. A trailing `*` matches a prefix.
- `@system` groups the app with the desktop's own sounds under **System**.
- The file is reloaded a few seconds after it is saved. Run the binary with `--list` to see
  the names each app reports (`reports [...]`).
- `scripts/install.sh` replaces the installed copy: make lasting changes in
  `assets/app-names.json`.

## Languages

The LCD follows OpenDeck's language (English or French), falling back to `LANG`.
Translations are in `assets/lang/<language>.json` (Stream Deck SDK format: manifest strings
plus a `Localization` section for the LCD). Keep LCD strings short: the volume line fits
about 11 characters.

## Platform support

| Platform | Volume | Output routing | Notes |
| --- | --- | --- | --- |
| Linux | ✅ | ✅ | PipeWire (via `pipewire-pulse`) or PulseAudio. Up to 150 %. |
| Windows 10/11 | ✅ | ✅ | WASAPI sessions. Output routing uses the same undocumented API as Windows' *App volume and device preferences* page. Max 100 %. |
| macOS | Devices only | Default output | Core Audio. macOS has no public API for another app's volume, so dials are in *Audio device* or *Device list* mode (see below). Max 100 %. |

The **Audio device** mode works on every platform, for outputs and microphones: Linux sinks
and sources (up to 150 %), Windows endpoints (the default device is set with
`IPolicyConfig`, the undocumented interface EarTrumpet and SoundSwitch use) and Core Audio
devices on macOS. On macOS the device modes are the only ones, since per-application volume
would need Core Audio process taps (macOS 14.2+) or a virtual audio driver. A device without a volume control (HDMI, AirPlay…) can still be made
the default output.

App icons come from the desktop's icon theme on Linux and from each executable on Windows.
Devices show their kind: from the port type, bus and name on Linux, the form factor on
Windows, and the transport type (and headphones plugged into the built-in output) on
macOS. The default output shows the icon of the device it currently is.

## Linux: OpenDeck Flatpak permissions

The OpenDeck Flatpak has no access to the audio server by default, so the dial shows
**"No audio access"**. Grant it once, then restart OpenDeck:

```sh
flatpak override --user --socket=pulseaudio me.amankhanna.opendeck
```

Icons follow the desktop's icon theme (KDE's, or the GTK `gtk-icon-theme-name` setting),
then the themes it inherits from, then hicolor, as the taskbar does. The theme is read when
the plugin starts: restart OpenDeck after changing it.

The icons of apps installed with Flatpak (Discord, Spotify from Flathub…) are outside the
OpenDeck sandbox. The plugin reads them on the host with `flatpak-spawn --host`, which the
OpenDeck Flatpak allows, so no extra permission is needed (see [Privacy and
security](#privacy-and-security)).

## Focused application on Linux

Wayland gives no application the window in the foreground, so the Focused mode works on
**KDE Plasma** only (5 or 6, Wayland or X11). The plugin loads a small KWin script,
`kwin-focus.js` (written next to the plugin binary), which sends the active window's
process id, window class and desktop file name over the session D-Bus at each window
change, and the open windows with their title (for app names and icons, see [Application
names](#application-names)); the plugin reads those messages with `busctl monitor`. Inside the OpenDeck
Flatpak, `busctl` runs on the host through `flatpak-spawn --host`, which the OpenDeck
Flatpak allows: no extra permission is needed. On other desktops the setting says that
the focused application cannot be detected.

The window is matched to the app playing audio by process id or by name (Flatpak app id,
window class, executable). To see what the plugin sees, run the binary with `--focus`: for
20 s it prints each focused window and the app it matches.

## Building

Requires a stable Rust toolchain.

```sh
cargo build                 # debug build
cargo test                  # unit tests
scripts/install.sh          # release build, installed into OpenDeck's plugin folder
```

`scripts/install.sh` builds a static musl binary on Linux (the Flatpak runtime may have an
older glibc than the host) and copies `assets/` plus the binary to
`~/.var/app/me.amankhanna.opendeck/config/opendeck/plugins/com.mrbretzel.appvolume.sdPlugin`
(or `~/.config/opendeck/plugins/…` for a native OpenDeck). Restart OpenDeck afterwards.

The plugin is a single Rust binary using the [`openaction`](https://crates.io/crates/openaction)
crate for the [OpenAction API](https://openaction.amankhanna.me/): dial and touch events,
per-dial and global settings, the property inspector (it is sent the app and device list
while it is open), LCD feedback with custom layouts (`assets/layouts/`), the action image,
and the device connection and wake-up events (the screens are sent again at once).

`.github/workflows/release.yml` tests and builds every platform when a `v*` tag is pushed,
or when started by hand (Actions → Build → Run workflow); pushes to `main` do not run it. A
`v*` tag that matches `Version` in `assets/manifest.json` gets `AppVolume-<version>.zip`
attached to its GitHub release.

## Troubleshooting

Run the plugin binary with `--list` to print the applications, devices (with their volume
and kind), and icon lookups it sees, or with `--focus` to watch the focused window. To check
from inside the OpenDeck sandbox:

```sh
flatpak run --command=$HOME/.var/app/me.amankhanna.opendeck/config/opendeck/plugins/com.mrbretzel.appvolume.sdPlugin/appvolume-x86_64-unknown-linux-gnu me.amankhanna.opendeck --list
```

OpenDeck writes the plugin's log to
`~/.var/app/me.amankhanna.opendeck/data/opendeck/logs/plugins/com.mrbretzel.appvolume.sdPlugin.log`
(Flatpak) or `~/.local/share/opendeck/logs/plugins/…` (native). Turn on **Debug logs** in the
settings to log every dial event; they include application names, so share them with care.

## Privacy and security

- The plugin talks only to OpenDeck (local WebSocket), to the audio server and, for Focused
  mode on KDE Plasma, to KWin. It makes no network request.
- It reads the desktop's icon theme, `.desktop` files and icon files to show app icons.
  Icon files larger than 4 MiB or images larger than 4096 px are ignored.
- Inside the OpenDeck Flatpak, it runs two kinds of commands on the host with
  `flatpak-spawn --host`: one fixed script that lists the `.desktop` files and hicolor icons
  of Flatpak apps (`/var/lib/flatpak/exports` and `~/.local/share/flatpak/exports`), and
  `cat` on icon files from that list only.
- On macOS it only uses Core Audio: it reads no file and runs no command.
- It writes one file, `kwin-focus.js` next to its binary (Linux, KDE Plasma only).
- Focused mode on KDE Plasma: it loads the KWin script `appvolume-focus` (see [Focused
  application on Linux](#focused-application-on-linux)) and runs `busctl` on the host, to
  call KWin's scripting interface and watch for the script's messages. Only messages sent
  by KWin are used. Another program of the same user could see those messages (which
  window is active, window titles), as it could ask KWin itself. To tie a window to its
  app's audio it reads `/proc/<pid>/status` and `/proc/<pid>/cgroup` of the window's process
  (on the host through `flatpak-spawn --host cat` inside the Flatpak), and for an X11 window
  without a desktop file it reads the window's icon with `xprop` (a fixed script, the window
  class and process id passed as arguments).
- On Windows, it reads which window is in the foreground, the titles of the apps' windows
  and their icons.
- On Windows, output routing and setting the default device call undocumented Windows APIs
  (see [Platform support](#platform-support)).

## License

[CeCILL 2.1](LICENSE).
