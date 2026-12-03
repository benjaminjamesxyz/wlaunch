# wlaunch

[![CI](https://github.com/benjaminjamesxyz/wlaunch/actions/workflows/ci.yml/badge.svg)](https://github.com/benjaminjamesxyz/wlaunch/actions/workflows/ci.yml)

Universal Wayland app launcher. One binary, no GTK/Qt — it speaks the Wayland
protocol (wlr-layer-shell) directly. Rendering is software, into a `wl_shm`
buffer, which is the default and the fastest to cold-start. An EGL/GLES2 GPU
renderer is opt-in via `WLAUNCH_GPU=1`. Integer output scales (2x, 3x) render
at native resolution; fractional scaling is not implemented. Works on any
compositor implementing wlr-layer-shell (Hyprland, sway, wlroots-based, KWin,
Niri, ...).

<img src="docs/wlaunch.png" alt="wlaunch with the query fi typed: Firefox is selected above nine more matches" width="672">

## Install

**Arch Linux and derivatives.** Every release ships a `PKGBUILD` that builds
and installs the package:

```sh
curl -LO https://github.com/benjaminjamesxyz/wlaunch/releases/latest/download/PKGBUILD
makepkg -si
```

**Other distributions.** Take the binary from the
[latest release](https://github.com/benjaminjamesxyz/wlaunch/releases/latest)
and put it on your `PATH`:

```sh
tar xzf wlaunch-<version>-x86_64-unknown-linux-gnu.tar.gz
install -Dm755 wlaunch-<version>-x86_64-unknown-linux-gnu/wlaunch ~/.local/bin/wlaunch
```

The release binary needs glibc 2.39 or newer. Download and checksum
commands: [docs/GUIDELINES.md](docs/GUIDELINES.md#installing-from-a-release).

**From source.**

```sh
cargo build --release
install -Dm755 target/release/wlaunch ~/.local/bin/wlaunch
```

Rust 1.89+ (edition 2024). Building needs the `wayland` and `libxkbcommon`
development packages; the binary links `libwayland-client`, `libwayland-egl`
and `libxkbcommon` at run time. `libEGL.so.1` is only loaded when the GPU
renderer is enabled. Icons need an installed icon theme.

Usage details, development rules and the release process are in
[docs/GUIDELINES.md](docs/GUIDELINES.md).

## Usage

```sh
wlaunch [QUERY]    # QUERY pre-filters the list
wlaunch --power    # power menu: lock, log out, suspend, hibernate, reboot, shut down
wlaunch --version
wlaunch --help
```

| Key                            | Action                     |
|--------------------------------|----------------------------|
| type                           | filter apps                |
| `Up/Down`, mouse wheel         | move selection             |
| mouse hover                    | select                     |
| mouse click                    | launch                     |
| `Enter` (also keypad Enter)    | launch selected            |
| `BackSpace`                    | delete last character      |
| `Esc`                          | exit                       |

Key repeat follows the compositor's repeat settings. Tab and Delete are
ignored: they produce control characters, not text.

Only one launcher runs at a time: starting it again while it is open does
nothing.

Bind it in your compositor config, e.g. Hyprland:

```ini
bind = SUPER, D, exec, wlaunch
bind = SUPER, P, exec, wlaunch --power
```

## Environment

| Variable          | Effect                                                                                                                                      |
|-------------------|--------------------------------------------------------------------------------------------------------------------------------------------|
| `WLAUNCH_GPU=1`   | opt in to the GPU renderer (EGL/GLES2, loaded at runtime; any failure falls back to software automatically with one line on stderr)          |
| `WLAUNCH_BENCH=1` | print timing statistics to stderr on exit (startup, per-frame, key-to-frame latency, peak RSS)                                              |

Both switch on when the variable is set, whatever the value (`WLAUNCH_GPU=0`
still enables the GPU renderer).

## How it works

- `src/wayland.rs` — session: wlr-layer-shell overlay surface with exclusive
  keyboard focus, seat input, 8 ms animation timer, calloop event loop,
  output-scale handling, render-path selection.
- `src/instance.rs` — single-instance lock in `$XDG_RUNTIME_DIR`.
- `src/bench.rs` — `WLAUNCH_BENCH=1` timing accumulation.
- `src/draw.rs` — layout: `build_frame` turns launcher state into a paint-op
  list (`Frame`); every logical constant scales with the output scale.
- `src/canvas.rs` — CPU pixel blending into a premultiplied ARGB8888 buffer
  (rounded rects, glyphs, icons, window fade).
- `src/gpu.rs` — opt-in EGL/GLES2 renderer on the Wayland platform
  (`eglGetPlatformDisplayEXT` + `wl_egl_window`; `libEGL.so.1` is loaded at
  runtime, so EGL is not a link-time dependency). Rounded rects are
  signed-distance shapes (GPU AA), text and icons come from a packed atlas,
  each frame is one streamed quad batch + swap. GPU init and drawing are
  panic-contained and fall back automatically to the `wl_shm` software path.
- `src/apps.rs` — scans `$XDG_DATA_HOME`/`$XDG_DATA_DIRS` `applications/`
  dirs for `.desktop` files (first entry per desktop-ID wins), strips `Exec`
  field codes, dedupes, filters.
- `src/power.rs` — power menu entries: `loginctl` actions (systemd or
  elogind) plus a compositor-specific log out for Hyprland and sway.
- `src/font.rs` — finds a system font (fontconfig `fc-match`, scan fallback),
  rasterizes glyphs with fontdue, re-rasterizes when the output scale changes.
- `src/icons.rs` — resolves freedesktop icon names via `freedesktop-icons`
  in the theme configured for KDE or GTK (`Adwaita` when nothing is
  configured, `hicolor` as fallback), renders SVG icons with `resvg` and
  decodes bitmaps, to 24 logical px RGBA at the output scale.
- `src/anim.rs` — pure animation math: open fade/slide, close fade, gliding
  selection highlight.

App commands run via `sh -c`, detached. `Terminal=true` entries run inside
`$TERMINAL -e` when that variable is set. Icons are decoded lazily, only for
rows on the visible page, and cached per app.

## Not implemented (by design, for now)

Fuzzy matching, config file, daemon/IPC warm start, XDG desktop
actions, fractional scaling.

## License

GNU General Public License v2 — see [LICENSE](LICENSE).
