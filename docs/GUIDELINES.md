# wlaunch guidelines

How to use, work on and release wlaunch. The README is the short version;
this file is the reference.

## Usage

### Requirements

- Linux in a Wayland session. The compositor must implement
  `wlr-layer-shell`: Hyprland, sway and other wlroots-based compositors, KWin
  and Niri qualify. GNOME needs a layer-shell extension. X11 sessions are not
  supported.
- Runtime libraries `libwayland-client`, `libwayland-egl` and
  `libxkbcommon`. Debian/Ubuntu packages: `libwayland-client0`,
  `libwayland-egl1`, `libxkbcommon0`. Arch packages: `wayland`,
  `libxkbcommon`.
- A TTF or OTF font. `fc-match sans-serif` picks it when fontconfig is
  installed; otherwise the standard font directories are scanned.
- An icon theme. The launcher uses the one configured for KDE or GTK,
  `Adwaita` when nothing is configured, and falls back to `hicolor`. PNG and
  SVG icons both work.
- `sh`, and `$TERMINAL` for `.desktop` entries with `Terminal=true`.
- `loginctl` (systemd, or elogind on non-systemd systems) for the power menu;
  Log out additionally needs Hyprland or sway.
- `libEGL.so.1`, only when the GPU renderer is enabled with `WLAUNCH_GPU=1`.

### Running

```sh
wlaunch [QUERY]
wlaunch --power
```

`QUERY` pre-filters the list. The panel is a 640×420 logical overlay that the
compositor centers on one output, usually the one under the cursor. It takes
exclusive keyboard focus while it is open. Clicking outside does not close
it; `Esc` does. Starting it again while it is open does nothing. The key
table is in the README under *Usage*. `wlaunch --version` and `wlaunch
--help` print and exit at once, also while the launcher is open.

With `--power` the launcher lists six actions instead of apps: Lock, Log
out, Suspend, Hibernate, Reboot and Shut down. They run through `loginctl`
(systemd or elogind); Log out exits Hyprland or sway. polkit may ask for
authentication depending on the desktop. Actions run detached exactly like
apps, so there is no confirmation — the entry executes the moment `Enter`
is pressed.

Exit status is `0` after `Esc` and after launching an app. It is `1` on
error, with one `wlaunch: ...` line on stderr.

Bind it to a key. Hyprland, `~/.config/hypr/hyprland.conf`:

```ini
bind = SUPER, D, exec, wlaunch
bind = SUPER, P, exec, wlaunch --power
```

sway, `~/.config/sway/config`:

```
bindsym $mod+d exec wlaunch
```

Integer output scales (2, 3) render at native resolution. A fractional scale
is not handled: the launcher renders at the integer scale the compositor
advertises and the compositor resizes.

### Environment variables

The table is in the README under *Environment*. `WLAUNCH_BENCH=1` prints one
or more lines to stderr when the launcher exits, for example:

```
wlaunch bench: scan=2.0ms startup=49.6ms frames=27 frame[min/avg/max]=0.45/0.63/1.00ms build_share=0.14ms keys=1 key->frame[min/avg/max]=2.15/2.15/2.15ms peak_rss=19.5MiB
```

| Field | Meaning |
|---|---|
| `scan` | Reading the `.desktop` files |
| `startup` | Process start to first frame |
| `frames` | Frames drawn until exit |
| `frame` | Time per frame: layout, rasterizing, commit |
| `build_share` | The layout part of a frame |
| `keys`, `key->frame` | Keystrokes and their time to the next frame |
| `peak_rss` | Peak resident memory |

With `WLAUNCH_GPU=1` two more lines appear: `gpu_cpu` is the CPU cost of the
GL calls per frame, `init` is the EGL and shader setup time.

### Troubleshooting

| Message or symptom | Cause | Fix |
|---|---|---|
| `not in a Wayland session: WAYLAND_DISPLAY is unset` | Started from a TTY, SSH or X11 | Run it inside the Wayland session |
| `compositor lacks wlr-layer-shell` | Compositor has no layer-shell | Use a supported compositor or add the GNOME extension |
| `no .desktop applications found` | No application directories | Install apps, or check `XDG_DATA_DIRS` |
| `no usable font found` | No font installed | Install any TTF or OTF font |
| `GPU ... using software rendering` | EGL failed to initialize | Informational; the launcher still works. Check `libEGL.so.1` |
| Blurry text | Fractional output scale | Use an integer scale |
| A terminal app does not start | `$TERMINAL` unset, or it does not accept `-e` | Set `TERMINAL` to such a terminal |
| A power action does nothing | `loginctl` failed, or polkit denied it | Run `loginctl poweroff` in a terminal to see the error |
| Pressing the key again does nothing | The launcher is already open | `Esc` closes it; the second start exits at once |

## Development

### Setup

- Rust 1.89 or newer (edition 2024) with `rustfmt` and `clippy`.
- Build dependencies: the `wayland` and `libxkbcommon` development packages.
  Debian/Ubuntu: `libwayland-dev libxkbcommon-dev`. Arch: `wayland
  libxkbcommon`.
- A Wayland session to run it in.

### Commands

```sh
cargo build
cargo test --all-targets
cargo clippy --all-targets
cargo fmt --check
cargo run -- [QUERY]                   # software renderer
WLAUNCH_GPU=1 cargo run -- [QUERY]     # GPU renderer
WLAUNCH_BENCH=1 cargo run --release -- # timing report on stderr at exit
```

Lints are deny-by-default in `Cargo.toml` (rust warnings, clippy `all` and
`pedantic`), so `cargo clippy` fails on any warning. Format, clippy and tests
must pass before every commit. CI runs them, plus a release build, on every
push and pull request.

### Layout

The module map is in the README under *How it works*. One frame flows like
this:

```
apps::scan -> apps::filter -> draw::build_frame   (list of paint ops)
                                  |-- draw::render_shm -> canvas::Canvas   default
                                  `-- gpu::Gpu::draw                        WLAUNCH_GPU=1
```

`wayland.rs` owns the session and the `Launcher` state; `anim.rs` is pure
animation math with no Wayland types.

### Rules

1. Layout lives only in `draw::build_frame`. Both renderers consume the same
   `Frame`, so they cannot drift apart.
2. All CPU pixel blending lives in `canvas.rs`: premultiplied ARGB8888, byte
   order B, G, R, A, rounding `(v * a + 127) / 255`. Keep `over`
   straight-line; a loop there stopped the auto-vectorizer and doubled the
   frame time.
3. Logical versus buffer pixels: layout, animation, margins and hit-testing
   use logical px. `Launcher.width` and `Launcher.height` and every `Op`
   coordinate are buffer px; `View.scale` converts between them.
4. Everything that touches EGL or GL goes through `guarded`. A driver panic
   must fall back to software, never abort the launcher.
5. A known limit gets a `shortcut: <limit>, <when to upgrade>` comment.
6. No new `#[allow]`. The exceptions in `Cargo.toml` are the only ones.
7. Pure logic gets unit tests (`anim`, `apps`, `canvas`, `draw` layout). A
   test that needs a font returns early when `Text::load()` fails, so CI
   without fonts stays green. Session and GPU code are verified by running.
8. Commits follow Conventional Commits (`feat:`, `fix:`, `perf:`,
   `refactor:`, `docs:`, `test:`, `chore:`), one topic per commit. History
   stays linear: rebase and fast-forward, no merge commits.

### Checking a change by hand

The launcher takes the keyboard while it is open, so run it from a terminal
inside the session:

```sh
WLAUNCH_BENCH=1 cargo run --release --
```

Check `startup` and `frame[avg]` on stderr after `Esc`. On the maintainer's
machine the software path starts in about 50 ms and draws a frame in about
0.6 ms. Repeat with `WLAUNCH_GPU=1` and confirm the `GPU rendering active`
line. A `using software rendering` line means the fallback fired.

## Release

### What the workflows do

- **CI** (`.github/workflows/ci.yml`), on every push to `master`, every tag
  and every pull request: `cargo fmt --check`, `cargo clippy --all-targets`,
  `cargo test --all-targets` and `cargo build --release`.
- **Release** (`.github/workflows/release.yml`), on a `v*` tag: repeats the
  checks in release mode, builds, packages
  `wlaunch-<version>-x86_64-unknown-linux-gnu.tar.gz` (the binary, README,
  LICENSE and the docs), and attaches it to a GitHub Release with generated
  notes together with `SHA256SUMS` and the Arch `PKGBUILD` (see *Arch
  package* below). It refuses a tag whose version differs from `Cargo.toml`,
  or whose `pkgver` differs from the PKGBUILD.

Both run on `ubuntu-24.04`. The release profile in `Cargo.toml` sets `strip`,
`lto` and `codegen-units = 1`, so the published binary is about 3 MB.

### Steps

1. Bump `version` in `Cargo.toml`. Semver: patch for fixes, minor for
   features, major for breaking changes. Build once so `Cargo.lock` follows,
   and commit both.
   Bump `pkgver` in `packaging/aur/PKGBUILD` too; the Release workflow
   refuses a tag whose `pkgver` differs.
2. Wait for green CI on `master`.
3. Tag and push the tag:

   ```sh
   git tag -a v0.1.1 -m "v0.1.1"
   git push origin v0.1.1
   ```

4. Open *Actions* and watch the **Release** run.
5. Edit the release notes: add the highlights and any known issue.

A hotfix is the same steps with a patch version.

### Installing from a release

```sh
curl -LO https://github.com/benjaminjamesxyz/wlaunch/releases/download/v0.1.0/wlaunch-0.1.0-x86_64-unknown-linux-gnu.tar.gz
curl -LO https://github.com/benjaminjamesxyz/wlaunch/releases/download/v0.1.0/SHA256SUMS
sha256sum -c SHA256SUMS
tar xzf wlaunch-0.1.0-x86_64-unknown-linux-gnu.tar.gz
install -Dm755 wlaunch-0.1.0-x86_64-unknown-linux-gnu/wlaunch ~/.local/bin/wlaunch
```

### Compatibility

The release binary is built on `ubuntu-24.04` and needs glibc 2.39 or newer:
Debian 13, Ubuntu 24.04, Fedora 40, Arch and newer releases. On an older
distribution, build from source with `cargo build --release`.

Only x86_64 is published. For another architecture build from source, or add
a matrix entry to `release.yml` with the `ubuntu-24.04-arm` runner and the
`aarch64-unknown-linux-gnu` target.

### Arch package

`packaging/aur/PKGBUILD` builds the `wlaunch` package with makepkg from the
release sources. Its `sha256sums` line is a placeholder on purpose: the
checksum of a tag's source archive cannot be stored inside that same tag.
The Release workflow fills it in and attaches the finished `PKGBUILD` to
every release. Users install with:

```sh
curl -LO https://github.com/benjaminjamesxyz/wlaunch/releases/latest/download/PKGBUILD
makepkg -si
```

If the package later goes to the AUR: bump `pkgver` with the release, take
the `PKGBUILD` attached to that release, generate the metadata with
`makepkg --printsrcinfo > .SRCINFO`, and push both files to
`ssh://aur@aur.archlinux.org/wlaunch.git`.
