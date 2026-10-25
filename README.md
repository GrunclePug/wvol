# wvol

A volume slider that drops down where you click, for Wayland bars.

## Overview

wvol shows a small vertical volume slider under the pointer, meant to be started by clicking a bar's volume module. It sets the default output's volume through WirePlumber, snaps to 100% on the way past, and closes on a click outside or a second click on the bar. It ships as a single static binary with no GTK or other toolkit.

## Features

* **Opens where you click**: the slider drops down from the pointer, or opens above it when the bar is at the bottom, on any output.
* **Snaps to 100%**: dragging or scrolling near 100% lands on it, and a mark on the track shows where it is.
* **Boost above 100%**: up to 150% by default, shown in a second accent colour.
* **Mouse and keyboard**: drag the knob, scroll anywhere on it, click the label to mute, or use the arrow keys.
* **Themed**: takes its colours from a GTK-style `colors.css`, the file a waybar stylesheet imports.
* **Toggles**: running it again while it's open closes it.
* **Pure Go**: a static binary built on the Wayland wire protocol directly, with no cgo, GTK or font libraries.

## Installation

### Requirements

* Go 1.27.3 or newer and Make, to build.
* A Wayland compositor with wlr-layer-shell, such as river, sway or Hyprland.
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
| | `-max` | `150` | Highest volume in percent, from 100 to 300. |
| | `-step` | `5` | Percent a scroll notch or key press changes the volume by. |
| `XDG_CONFIG_HOME` | `-colors` | `$XDG_CONFIG_HOME/theme/colors.css` | Colours file. A missing default file means the built-in colours. |
| | `-version` | | Print the version and exit. |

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

* `make run`: open the slider in the current Wayland session, as version `dev`.
* `make test`: run the tests.
* `make lint`: `go vet` and staticcheck.
* `make build`: build `bin/wvol`.
* `make clean`: remove `bin/` and the generated protocol code.

## Contributing

Fork the repository and open a pull request.

## License

MIT. See [LICENSE](LICENSE).

## Author

Chad Humphries | [Website](https://grunclepug.com/) | [GitHub](https://github.com/GrunclePug) | [More projects](https://github.com/GrunclePug?tab=repositories)
