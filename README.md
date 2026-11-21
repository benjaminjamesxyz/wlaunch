# wlaunch

Universal Wayland app launcher. One binary, no GTK/Qt — it speaks the Wayland
protocol (wlr-layer-shell) directly and renders into a shared-memory buffer
with the CPU. Works on any compositor implementing wlr-layer-shell
(Hyprland, sway, wlroots-based, KWin, Niri, ...).

```
 ┌────────────────────────────────────────┐
 │ fir▍                                   │
 ├────────────────────────────────────────┤
 │ Firefox                                │
 │ ...                                    │
 └────────────────────────────────────────┘
```

## Build

```sh
cargo build --release
install -Dm755 target/release/wlaunch ~/.local/bin/wlaunch
```

Rust 1.88+ (edition 2024). No system dependencies beyond a Wayland compositor
and at least one TTF/OTF font in the standard font directories.

## Usage

```sh
wlaunch [QUERY]    # QUERY pre-filters the list
```

| Key        | Action                          |
|------------|---------------------------------|
| type       | filter apps                     |
| `Up/Down`  | move selection (mouse hover works too) |
| `Enter`    | launch selected                 |
| `Esc`      | exit                            |

Bind it in your compositor config, e.g. Hyprland:

```ini
bind = SUPER, D, exec, wlaunch
```

## How it works

- `src/wayland.rs` — SCT-based session: wlr-layer-shell overlay surface with
  exclusive keyboard focus, calloop event loop, and render-strategy
  selection.
- `src/gpu.rs` — default renderer: EGL/GLES2 on the Wayland platform
  (`eglGetPlatformDisplayEXT` + `wl_egl_window`, loaded at runtime so
  `libEGL.so.1`/`libwayland-egl` are not link-time dependencies). Rounded
  rects are signed-distance shapes (GPU AA), text/icons come from a packed
  atlas, and each frame is one streamed quad batch + swap.
  GPU init is panic-contained: any failure (including driver bugs) falls
  back automatically to the `wl_shm` software path — zero visual
  difference, just a one-line notice on stderr.
- `src/draw.rs` — frame layout shared by both renderers: the launcher state
  becomes a paint-op list (`build_frame`), interpreted either by
  `render_shm` (CPU blitters) or `gpu.rs`.
- `src/apps.rs` — scans `$XDG_DATA_HOME`/`$XDG_DATA_DIRS` `applications/`
  dirs for `.desktop` files (first entry per desktop-ID wins), strips `Exec`
  field codes, dedupes, filters.
- `src/font.rs` — finds a system font (fontconfig `fc-match`, scan
  fallback) and rasterizes glyphs with fontdue.
- `src/icons.rs` — resolves freedesktop icon names via `freedesktop-icons`
  and decodes/downscales to 24 px RGBA (PNG-backed themes; SVG skipped).
- `src/draw.rs` — composes frames into premultiplied ARGB8888 pixels.

App commands run via `sh -c`, detached. `Terminal=true` entries run inside
`$TERMINAL -e` when that variable is set. Icons are decoded lazily, only for
rows on the visible page, and cached per app.

## Not implemented (by design, for now)

SVG icons, fuzzy matching, config file, daemon/IPC warm start, keyboard
repeat, XDG desktop actions.
