# wvol

A volume slider that drops down where you click, for Wayland bars.

## Overview

wvol shows a small vertical volume slider under the pointer, meant to be started by clicking a bar's volume module. It sets the default output's volume through WirePlumber, snaps to 100% on the way past, and closes on a click outside or a second click on the bar. It ships as a single native binary with an embedded font and no GTK or other GUI toolkit.

## Features

* **Opens where you click**: the slider drops down from the pointer, or opens above it when the bar is at the bottom, on any output.
* **Snaps to 100%**: dragging or scrolling near 100% lands on it, and a mark on the track shows where it is.
* **Boost above 100%**: up to 150% by default, shown in a second accent colour.
* **Mouse and keyboard**: drag the knob, scroll anywhere on it with smooth fractional touchpad accumulation, click the label to mute, or use keyboard controls respecting your compositor's XKB layout.
* **Themed**: takes its colours from a GTK-style `colors.css`, the file a waybar stylesheet imports.
* **Toggles**: running it again while it's open closes it.
* **Pure Rust**: built on `wayland-client` and `smithay-client-toolkit` with `unsafe_code = "forbid"`, crisp HiDPI anti-aliased rendering, and no GUI framework.

## Installation

### Requirements

* Rust 1.100 or newer, Make, `pkg-config`, and `libxkbcommon`, to build.
* `libxkbcommon` at runtime (standard on Wayland desktops).
* A Wayland compositor with `wlr-layer-shell`, such as river, sway or Hyprland.
* WirePlumber's `wpctl`.

### Build

```sh
git clone https://github.com/grunclepug/wvol.git
cd wvol
make build
sudo make install
```

## Usage

Start wvol from a bar's volume module. For waybar:

```json
"wireplumber": {
  "format": "vol {volume}%",
  "on-click": "wvol"
}
```

Click the volume and the slider opens under the pointer. Click anywhere else, or the volume again, to close it.

| Key | Action |
|-----|--------|
| Up / k | Volume up a step |
| Down / j | Volume down a step |
| m | Mute or unmute |
| Esc / q / Enter / Space | Close |

With the mouse, drag the knob or click the track to set the volume, scroll to step it, and click the number to mute. Changing the volume while muted unmutes.

### Configuration

| Variable | Flag | Default | Description |
|----------|------|---------|-------------|
| | `--max` | `150` | Highest volume in percent, from 100 to 300. |
| | `--step` | `5` | Percent a scroll notch or key press changes the volume by (1 to 50). |
| `XDG_CONFIG_HOME` | `--colors` | `$XDG_CONFIG_HOME/theme/colors.css` | Colours file. A missing default file means the built-in colours. |
| | `-V`, `--version` | | Print the version and exit. |

## Colours

wvol reads `@define-color` lines from its colours file, the same lines a GTK or waybar stylesheet uses:

```css
@define-color base    #0b1826;
@define-color accent  #3fa9f5;
```

| Colour | Used for |
|--------|----------|
| `base` | The card |
| `shade` | The empty part of the track |
| `line` | The track's edge |
| `dim` | The track's fill while muted |
| `text` | The knob and the 100% mark |
| `accent` | The border, which never changes, and the label, fill and knob's edge |
| `accent2` | The label, fill and knob's edge above 100% |
| `urgent` | The label and knob's edge while muted |

Colours the file leaves out keep their defaults.

## Development

* `make run`: open the slider in the current Wayland session (`ARGS="--max 150"` to pass flags).
* `make test`: run unit tests and headless Wayland integration checks with the locked dependencies.
* `make fmt-check`: check formatting.
* `make lint`: run clippy with `-D warnings`.
* `make ci`: run the format check, lint, and tests.
* `make build`: build the stripped release binary at `target/release/wvol`.
* `make clean`: remove Cargo build output.

The headless checks require `river`, `swm`, `grim`, and `cage` on `PATH`. Set `WVOL_ALLOW_SKIP_HEADLESS=1` to skip only the checks whose tools are missing.

## Contributing

Fork the repository and open a pull request.

## License

MIT. See [LICENSE](LICENSE). The embedded Fira Sans font is licensed under the SIL Open Font License 1.1; see [assets/FiraSans-LICENSE](assets/FiraSans-LICENSE).

## Author

Chad Humphries | [Website](https://grunclepug.com/) | [GitHub](https://github.com/GrunclePug) | [More projects](https://github.com/GrunclePug?tab=repositories)
