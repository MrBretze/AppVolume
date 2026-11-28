# App Volume

An [OpenDeck](https://github.com/nekename/OpenDeck) plugin that turns each Stream Deck+ dial
into a per-application volume mixer. Built on the [OpenAction API](https://openaction.amankhanna.me/)
with the [`openaction`](https://crates.io/crates/openaction) crate.

![Demo: volume, app switch effects, mute and output change on a Stream Deck+](docs/demo.gif)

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
| macOS | Output devices only (see below). Built and unit-tested automatically, not tried yet |

## Usage

Drag the **App volume** action onto a dial. Each dial controls one application (on macOS,
one output device: see [Platform support](#platform-support)).

**Volume mode** (default)

| Input | Effect |
| --- | --- |
| Turn | Volume ±5 % (±1 % while the dial is held down) |
| Click | Next application that is playing audio (or mute / unmute, see [Settings](#settings)) |
| Hold (0.5 s) | Enter output mode |

Tapping the dial's part of the touch screen works like a click, and holding it like a long
press.

The LCD shows the app icon, its name, the volume and a bar. On Linux the volume goes up to
150 %; the part above 100 % is drawn in red. A muted app's icon and bar are dimmed. A dial
keeps its app across restarts: if the app is not playing, the dial shows "Not playing" until
it plays again.

Changes are animated: the bar glides to the new volume, screens fade into each other, and
switching apps plays the dial's effect (zoom, crossfade, slide left or slide up).

In OpenDeck's window, each dial shows the plugin's ring around the icon of its app; the ring
fills with the app's volume (one turn is 100 %, the extra goes round again in red).

**Output mode**

| Input | Effect |
| --- | --- |
| Turn | Browse output devices (nothing changes yet) |
| Click | Move the app to the shown output, back to volume mode |
| Hold (0.5 s) | Cancel, back to volume mode |

Output mode closes by itself after 30 s without input (each dial turn restarts the countdown).
After a move, a green check confirms it.

## Settings

Click a dial in OpenDeck to open its settings.

- **This dial**: the application it controls (or automatic, by position), what a click
  does (next application, or mute / unmute), and the effect when it changes application:
  zoom, crossfade, slide left or slide up.
- **All dials**: volume step, fine step (dial held down), maximum volume (Linux, up to
  150 %), long-press duration, output-mode timeout, screen language (automatic, English,
  French) and debug logs.

## Application names

Some apps report an unclear name to the audio server (Discord: "WEBRTC VoiceEngine", KDE:
"plasmashell"). `app-names.json` in the plugin folder maps them to the name to show:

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
| macOS | Devices only | Default output | Core Audio. macOS has no public API for another app's volume, so a dial controls an output device instead (see below). Max 100 %. |

On macOS the dial's list holds **System**, which follows the default output device (its
output mode changes the default output), then each output device that has a volume
control, for a dial that always controls the same device. Devices without a volume control
(HDMI, AirPlay…) can still be chosen as the default output. Per-application volume would
need Core Audio process taps (macOS 14.2+) or a virtual audio driver.

App icons come from the desktop's icon theme on Linux and from each executable on Windows.
On macOS each entry shows the kind of device: speakers, headphones (Bluetooth, or the
built-in output when headphones are plugged in), display (HDMI, DisplayPort), AirPlay or
virtual. System shows the icon of the current default output.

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
settings, the property inspector, LCD feedback with custom layouts (`assets/layouts/`) and
the action image.

`.github/workflows/release.yml` tests and builds every platform on each push. Pushing a
`v*` tag that matches `Version` in `assets/manifest.json` attaches `AppVolume-<version>.zip`
to the GitHub release of that tag.

## Troubleshooting

Run the plugin binary with `--list` to print the applications, volumes, outputs and icon
lookups it sees. To check from inside the OpenDeck sandbox:

```sh
flatpak run --command=$HOME/.var/app/me.amankhanna.opendeck/config/opendeck/plugins/com.mrbretzel.appvolume.sdPlugin/appvolume-x86_64-unknown-linux-gnu me.amankhanna.opendeck --list
```

OpenDeck writes the plugin's log to
`~/.var/app/me.amankhanna.opendeck/data/opendeck/logs/plugins/com.mrbretzel.appvolume.sdPlugin.log`
(Flatpak) or `~/.local/share/opendeck/logs/plugins/…` (native). Turn on **Debug logs** in the
settings to log every dial event; they include application names, so share them with care.

## Privacy and security

- The plugin talks only to OpenDeck (local WebSocket) and to the audio server. It makes no
  network request.
- It reads the desktop's icon theme, `.desktop` files and icon files to show app icons.
  Icon files larger than 4 MiB or images larger than 4096 px are ignored.
- Inside the OpenDeck Flatpak, it runs two kinds of commands on the host with
  `flatpak-spawn --host`: one fixed script that lists the `.desktop` files and hicolor icons
  of Flatpak apps (`/var/lib/flatpak/exports` and `~/.local/share/flatpak/exports`), and
  `cat` on icon files from that list only.
- On macOS it only uses Core Audio: it reads no file and runs no command.
- On Windows, output routing calls an undocumented Windows API (see [Platform
  support](#platform-support)).

## License

[CeCILL 2.1](LICENSE).
