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
longer than the screen scrolls smoothly, soon after it appears or you use the dial, then
again after each 8 s rest (moving screens cost OpenDeck CPU). The icon also answers the
dial:

- holding the dial fills a ring around the icon until output mode opens;
- turning past 0 % or the maximum shakes it;
- muting or unmuting makes it pulse;
- in output mode, each device's name fades in as the dial turns.

**Which app a dial controls** (the dial's *Controls* setting)

- **One application** (default): the app chosen in the settings, or the next one playing at
  each click. With no app chosen, dials pick different apps by position.
- **Focused application**: the app in the foreground. While the foreground app plays no
  sound (a file manager, OpenDeck itself…), the dial keeps the last one that did. A click
  mutes it. Windows, and Linux on most desktops (see [Linux desktops](#linux-desktops)).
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

For one application and the focused one, the **Allowed applications** drop-down of each dial lists the apps
with a checkbox: untick one and this dial never goes to it, whether by position, click, focus
or *Switch when silent*. Every app is ticked at first, new ones included.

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
1.20.1" with the modpack's icon), on Windows and on the Linux desktops where windows are
tracked (see [Linux desktops](#linux-desktops)). A title longer than 32 characters (twice
what the screen shows, such as a web page in a browser) gives way to the app's own name;
the window's icon stays. The plugin ties the audio to the window by process, even across
Flatpak sandboxes (Minecraft started from the Prism Launcher Flatpak), else by app
(Flatpak app id, executable). A name set in `app-names.json` still wins.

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
would need Core Audio process taps (macOS 14.2+) or a virtual audio driver. A device
without a volume control (HDMI, AirPlay…) can still be made the default output.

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

Icons follow the desktop's icon theme, then the themes it inherits from, then hicolor, as
the taskbar does. The theme is the desktop's own setting (KDE, Cinnamon, MATE, XFCE, LXQt,
COSMIC), else GNOME's, else GTK's `gtk-icon-theme-name`; it is read on the host, so also
from inside the Flatpak, when the plugin starts: restart OpenDeck after changing it.

The icons of apps installed with Flatpak (Discord, Spotify from Flathub…) are outside the
OpenDeck sandbox. The plugin reads them on the host with `flatpak-spawn --host`, which the
OpenDeck Flatpak allows, so no extra permission is needed (see [Privacy and
security](#privacy-and-security)).

## Linux desktops

Volume, devices and every mode but Focused work on any Linux distribution with PipeWire or
PulseAudio, whatever the desktop: the plugin is a static binary and needs no library. Which
window is in the foreground, and which window an app's audio comes from (for Focused mode
and for [window titles and icons](#application-names)), depends on the desktop:

| Desktop | Windows tracked | How |
| --- | --- | --- |
| KDE Plasma 5 and 6 (Wayland, X11) | ✅ | A small KWin script reports the windows over D-Bus |
| Sway, Hyprland | ✅ | `swaymsg` / `hyprctl`, read every second |
| X11 sessions: XFCE, MATE, Cinnamon, LXQt, Budgie, i3… | ✅ | The window manager's hints, straight from the X server |
| GNOME and other Wayland desktops | ❌ | Wayland gives no app the other apps' windows; the Focused setting says it is unavailable |

On KDE the plugin loads `kwin-focus.js` (written next to its binary) into KWin; it sends
each window's process id, title, class and desktop file over the session D-Bus, and the
plugin reads those messages with `busctl` (systemd) or, without systemd, `dbus-send` and
`dbus-monitor`, which come with D-Bus. Inside the OpenDeck Flatpak these tools run on the
host through `flatpak-spawn --host`, which the OpenDeck Flatpak allows: no extra permission
is needed. A window's Flatpak app is read from its process (`/proc`), with or without
systemd.

To see what the plugin sees, run the binary with `--focus`: for 20 s it prints each focused
window and the app it matches.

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

- The plugin talks only to OpenDeck (local WebSocket), to the audio server and, to track
  windows (see [Linux desktops](#linux-desktops)), to KWin, the X server, Sway or Hyprland.
  It makes no network request.
- It reads the desktop's icon theme, `.desktop` files and icon files to show app icons.
  Icon files larger than 4 MiB or images larger than 4096 px are ignored.
- Inside the OpenDeck Flatpak, the commands below run on the host with `flatpak-spawn
  --host`. For icons: one fixed script that lists the `.desktop` files and hicolor icons of
  Flatpak apps (`/var/lib/flatpak/exports` and `~/.local/share/flatpak/exports`), and `cat`
  on icon files from that list only.
- On macOS it only uses Core Audio: it reads no file and runs no command.
- It writes one file, `kwin-focus.js` next to its binary (Linux, KDE Plasma only).
- To track windows on Linux: on KDE it loads the KWin script `appvolume-focus` and runs
  `busctl` (or `dbus-send` and `dbus-monitor`) on the host to load it and watch for its
  messages; only messages sent by KWin are used. Another program of the same user could see
  those messages (which window is active, window titles), as it could ask KWin itself. On
  Sway and Hyprland it runs `swaymsg -t get_tree` / `hyprctl -j clients`. In an X11 session
  it reads the window manager's hints from the X server. To tie a window to its app's audio
  it reads `/proc/<pid>/status`, `/proc/<pid>/cgroup` and `/proc/<pid>/root/.flatpak-info`
  of the window's process. For an XWayland window without a desktop file, inside the
  Flatpak, it reads the window's icon with `xprop` on the host when there is one.
- It reads the icon theme setting on the host with a fixed script (`kdeglobals`,
  `gsettings`, `xfconf-query`, LXQt's and COSMIC's settings, GTK's `settings.ini`).
- Every host command is a fixed program or script; window classes, process ids and the
  desktop name are passed to scripts as arguments, never as part of them.
- On Windows, it reads which window is in the foreground, the titles of the apps' windows
  and their icons.
- On Windows, output routing and setting the default device call undocumented Windows APIs
  (see [Platform support](#platform-support)).

## License

[CeCILL 2.1](LICENSE). The plugin embeds the Noto Sans font (`fonts/NotoSans.ttf`, the one
OpenDeck draws text with), under the [SIL Open Font License 1.1](fonts/OFL.txt).
