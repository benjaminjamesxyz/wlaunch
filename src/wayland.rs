//! Direct Wayland session: wlr-layer-shell surface, seat input, shm rendering.

use std::collections::HashMap;
use std::env;
use std::time::{Duration, Instant};

use calloop::{
    EventLoop, LoopSignal,
    timer::{TimeoutAction, Timer},
};
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};

use crate::{anim, apps, draw, font, gpu, icons};

enum Outcome {
    Cancel,
    Launch(usize),
}

/// Env-gated (`WLAUNCH_BENCH=1`) timing accumulation; inert otherwise.
#[derive(Default)]
struct Bench {
    t0: Option<Instant>,
    scan_us: u64,
    first_frame: Option<u64>,
    frames: u32,
    frame_min_us: u64,
    frame_max_us: u64,
    frame_total_us: u64,
    build_total_us: u64,
    key_ts: Option<Instant>,
    key_min_us: u64,
    key_max_us: u64,
    key_total_us: u64,
    keys: u32,
    /// GPU-only: CPU-side GL cost per frame, excluding swap wait.
    gpu_cpu_total_us: u64,
    gpu_cpu_max_us: u64,
    egl_init_us: u64,
    renderer_init_us: u64,
}

impl Bench {
    fn active() -> bool {
        env::var_os("WLAUNCH_BENCH").is_some()
    }

    fn frame(&mut self, build_us: u64, total_us: u64) {
        self.frames += 1;
        if self.first_frame.is_none() {
            self.first_frame = self.t0.map(|t| t.elapsed().as_micros() as u64);
        }
        self.frame_min_us = if self.frames == 1 {
            total_us
        } else {
            self.frame_min_us.min(total_us)
        };
        self.frame_max_us = self.frame_max_us.max(total_us);
        self.frame_total_us += total_us;
        self.build_total_us += build_us;
    }

    fn key(&mut self) {
        self.key_ts = Some(Instant::now());
    }

    /// Fold the pending keystroke→frame latency into the next render.
    fn fold_key(&mut self) {
        if let Some(t) = self.key_ts.take() {
            let us = t.elapsed().as_micros() as u64;
            self.keys += 1;
            self.key_min_us = if self.keys == 1 {
                us
            } else {
                self.key_min_us.min(us)
            };
            self.key_max_us = self.key_max_us.max(us);
            self.key_total_us += us;
        }
    }

    fn gpu_cpu(&mut self, us: u64) {
        self.gpu_cpu_total_us += us;
        self.gpu_cpu_max_us = self.gpu_cpu_max_us.max(us);
    }

    fn report(&self) {
        let avg = if self.frames > 0 {
            self.frame_total_us / u64::from(self.frames)
        } else {
            0
        };
        let kavg = if self.keys > 0 {
            self.key_total_us / u64::from(self.keys)
        } else {
            0
        };
        let peak_kb = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| {
                    l.split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse::<u64>().ok())
                })
            })
            .unwrap_or(0);
        eprintln!(
            "wlaunch bench: scan={:.2}ms startup={:.2}ms frames={} frame[min/avg/max]={:.2}/{:.2}/{:.2}ms build_share={:.2}ms keys={} key->frame[min/avg/max]={:.2}/{:.2}/{:.2}ms peak_rss={:.1}MiB",
            self.scan_us as f64 / 1000.0,
            self.first_frame.unwrap_or(0) as f64 / 1000.0,
            self.frames,
            self.frame_min_us as f64 / 1000.0,
            avg as f64 / 1000.0,
            self.frame_max_us as f64 / 1000.0,
            self.build_total_us as f64 / 1000.0,
            self.keys,
            self.key_min_us as f64 / 1000.0,
            kavg as f64 / 1000.0,
            self.key_max_us as f64 / 1000.0,
            peak_kb as f64 / 1024.0,
        );
        if self.gpu_cpu_total_us > 0 {
            eprintln!(
                "wlaunch bench: gpu_cpu[avg/max]={:.2}/{:.2}ms (swap_wait≈frame_total−gpu_cpu)",
                self.gpu_cpu_total_us as f64 / u64::from(self.frames).max(1) as f64 / 1000.0,
                self.gpu_cpu_max_us as f64 / 1000.0,
            );
        }
        if self.egl_init_us > 0 || self.renderer_init_us > 0 {
            eprintln!(
                "wlaunch bench: init[egl display/context={:.2}ms renderer/shaders={:.2}ms]",
                self.egl_init_us as f64 / 1000.0,
                self.renderer_init_us as f64 / 1000.0,
            );
        }
    }
}

/// Active rasterization path; GPU by default, software as fallback.
enum Render {
    Shm,
    Gpu(Box<gpu::Gpu>),
}

struct Launcher {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    pool: SlotPool,
    icon_cache: HashMap<usize, Option<crate::icons::Icon>>,
    render: Render,
    anim: anim::Animation,
    layer: Option<LayerSurface>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    apps: Vec<apps::App>,
    filtered: Vec<usize>,
    query: String,
    selected: usize,
    modifiers: Modifiers,
    configured: bool,
    text: font::Text,
    width: u32,
    height: u32,
    exit: Option<LoopSignal>,
    outcome: Outcome,
    bench: Bench,
}

/// Try to acquire the EGL display. Any failure or panic means software.
fn acquire_gpu_display(conn: &wayland_client::Connection) -> Option<gpu::GpuDisplay> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        gpu::GpuDisplay::new(conn.backend().display_ptr().cast())
    })) {
        Ok(Ok(display)) => Some(display),
        Ok(Err(e)) => {
            eprintln!("wlaunch: GPU unavailable ({e}); using software rendering");
            None
        }
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&'static str>().map(|s| (*s).to_owned()))
                .unwrap_or_else(|| "unknown panic".into());
            eprintln!("wlaunch: GPU init panicked ({msg}); using software rendering");
            None
        }
    }
}

/// Create the GPU renderer on a `wl_surface`. Any failure or panic means
/// software.
fn create_render(
    gpu_display: gpu::GpuDisplay,
    surface_id: wayland_client::backend::ObjectId,
    width: i32,
    height: i32,
) -> Render {
    let make = move || {
        gpu_display
            .create_renderer(surface_id, width, height)
            .map(Box::new)
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)) {
        Ok(Ok(gpu)) => {
            eprintln!("wlaunch: GPU rendering active ({})", gpu.renderer_name());
            Render::Gpu(gpu)
        }
        Ok(Err(e)) => {
            eprintln!("wlaunch: GPU unavailable ({e}); using software rendering");
            Render::Shm
        }
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&'static str>().map(|s| (*s).to_owned()))
                .unwrap_or_else(|| "unknown panic".into());
            eprintln!("wlaunch: GPU renderer panicked ({msg}); using software rendering");
            Render::Shm
        }
    }
}

/// EGL/GLES2 is opt-in via `WLAUNCH_GPU=1`; software is the default path:
/// fastest cold start (~50 ms vs ~120–160 ms) and a fraction of the RSS.
fn acquire_display_benched(conn: &Connection, bench: &mut Bench) -> Option<gpu::GpuDisplay> {
    env::var_os("WLAUNCH_GPU")?;
    let t = Bench::active().then(Instant::now);
    let display = acquire_gpu_display(conn);
    bench.egl_init_us = t.map_or(0, |t| t.elapsed().as_micros() as u64);
    display
}

pub fn run(initial_query: &str) -> Result<(), String> {
    let mut bench = Bench::default();
    if Bench::active() {
        bench.t0 = Some(Instant::now());
    }
    if env::var_os("WAYLAND_DISPLAY").is_none() && env::var_os("WAYLAND_SOCKET").is_none() {
        return Err("not in a Wayland session: WAYLAND_DISPLAY is unset".into());
    }
    let conn =
        Connection::connect_to_env().map_err(|e| format!("connecting to the compositor: {e}"))?;
    let (globals, queue) = registry_queue_init(&conn).map_err(|e| format!("registry init: {e}"))?;
    let qh = queue.handle();

    let compositor_state =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|_| "compositor lacks wlr-layer-shell — is this a Wayland session?")?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let pool = SlotPool::new((draw::WIDTH * draw::HEIGHT * 4) as usize, &shm)
        .map_err(|e| format!("shm pool: {e}"))?;

    let t_scan = Bench::active().then(Instant::now);
    let app_list = apps::scan();
    bench.scan_us = t_scan.map_or(0, |t| t.elapsed().as_micros() as u64);
    if app_list.is_empty() {
        return Err("no .desktop applications found".into());
    }
    let text = font::Text::load()?;
    let filtered = apps::filter(&app_list, initial_query);

    // NVIDIA's EGL needs the registry/compositor bound and dispatched before
    // the platform display is created, or it exposes zero configs. The EGL
    // display and renderer are also brought up before any layer-shell object
    // exists on the connection, for the same reason.
    conn.roundtrip().map_err(|e| format!("roundtrip: {e}"))?;
    conn.roundtrip().map_err(|e| format!("roundtrip: {e}"))?;
    let gpu_display = acquire_display_benched(&conn, &mut bench);

    let surface = compositor_state.create_surface(&qh);
    let surface_id = surface.id();

    let t_render = Bench::active().then(Instant::now);
    let render = match gpu_display {
        Some(display) => create_render(display, surface_id, draw::WIDTH, draw::HEIGHT),
        None => Render::Shm,
    };
    bench.renderer_init_us = t_render.map_or(0, |t| t.elapsed().as_micros() as u64);

    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("wlaunch"),
        None, // compositor picks the output; cursor's monitor is its usual choice
    );
    layer.set_size(draw::WIDTH as u32, draw::HEIGHT as u32);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.set_margin(-anim::SLIDE as i32, 0, 0, 0);
    layer.commit();

    let mut event_loop: EventLoop<Launcher> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    event_loop
        .handle()
        .insert_source(Timer::immediate(), Launcher::on_timer_event)
        .map_err(|e| format!("timer source: {e}"))?;

    let mut launcher = Launcher {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        pool,
        icon_cache: HashMap::new(),
        render,
        anim: anim::Animation::new(Instant::now(), (draw::PROMPT_H + draw::PAD) as f32),
        layer: Some(layer),
        keyboard: None,
        pointer: None,
        apps: app_list,
        filtered,
        query: initial_query.to_owned(),
        selected: 0,
        modifiers: Modifiers::default(),
        configured: false,
        text,
        width: draw::WIDTH as u32,
        height: draw::HEIGHT as u32,
        exit: None,
        outcome: Outcome::Cancel,
        bench,
    };

    launcher.exit = Some(event_loop.get_signal());
    WaylandSource::new(conn, queue)
        .insert(event_loop.handle())
        .map_err(|e| format!("wayland source: {e}"))?;
    event_loop
        .run(None::<Duration>, &mut launcher, |_| {})
        .map_err(|e| format!("event loop run: {e}"))?;

    match launcher.outcome {
        Outcome::Launch(i) => {
            launcher.bench.report();
            let app = &launcher.apps[i];
            apps::launch(app).map_err(|e| format!("launching {}: {e}", app.name))
        }
        Outcome::Cancel => {
            launcher.bench.report();
            Ok(())
        }
    }
}

impl Launcher {
    /// Begin the close fade; the loop stops when the fade completes.
    fn finish(&mut self, outcome: Outcome) {
        if self.anim.is_closing() {
            return;
        }
        self.outcome = outcome;
        self.anim.start_close(Instant::now());
    }

    fn page(&self) -> usize {
        self.selected / draw::VISIBLE_ROWS * draw::VISIBLE_ROWS
    }

    fn selected_row_y(&self) -> f32 {
        (draw::PROMPT_H + draw::PAD + (self.selected - self.page()) as i32 * draw::ROW_H) as f32
    }

    /// One animation tick. The timer reschedules itself for the launcher's
    /// whole (short) lifetime; idle ticks are a no-op without a redraw.
    fn on_timer_event(
        _deadline: Instant,
        _metadata: &mut (),
        launcher: &mut Launcher,
    ) -> TimeoutAction {
        launcher.tick()
    }

    fn tick(&mut self) -> TimeoutAction {
        if !self.configured {
            // Never attach a buffer before the initial layer-shell configure.
            return TimeoutAction::ToDuration(Duration::from_millis(8));
        }
        let step = self.anim.advance(Instant::now());
        if step == anim::Step::Done {
            if let Some(exit) = &self.exit {
                exit.stop();
            }
            return TimeoutAction::Drop;
        }
        let moved = self
            .anim
            .settle_highlight(self.selected_row_y(), self.page());
        if matches!(step, anim::Step::Fading) || moved {
            self.redraw();
        }
        TimeoutAction::ToDuration(Duration::from_millis(8))
    }

    fn refilter(&mut self) {
        self.filtered = apps::filter(&self.apps, &self.query);
        self.selected = 0;
    }

    fn redraw(&mut self) {
        let Some(layer) = self.layer.as_ref() else {
            return;
        };
        let (w, h) = (self.width as i32, self.height as i32);
        let page = self.selected / draw::VISIBLE_ROWS * draw::VISIBLE_ROWS;
        let visible: Vec<usize> = self
            .filtered
            .iter()
            .skip(page)
            .take(draw::VISIBLE_ROWS)
            .copied()
            .collect();
        for &i in &visible {
            self.icon_cache
                .entry(i)
                .or_insert_with(|| icons::load(self.apps[i].icon_name.as_deref().unwrap_or("")));
        }
        let names: Vec<&str> = self
            .filtered
            .iter()
            .map(|&i| self.apps[i].name.as_str())
            .collect();
        let row_icons: Vec<Option<&crate::icons::Icon>> = visible
            .iter()
            .map(|&i| self.icon_cache.get(&i).and_then(|s| s.as_ref()))
            .collect();
        let highlight_y = self.anim.highlight_y.round() as i32;
        let window_alpha = (self.anim.alpha * 255.0).round() as u8;
        self.bench.fold_key();
        let t_build = Bench::active().then(Instant::now);
        let frame = {
            let Self { text, query, .. } = self;
            draw::build_frame(
                text,
                query,
                &names,
                &row_icons,
                self.selected,
                highlight_y,
                w,
                h,
            )
        };
        let build_us = t_build.map_or(0, |t| t.elapsed().as_micros() as u64);
        let t_draw = Bench::active().then(Instant::now);
        let layer = layer.clone();

        let margin = -self.anim.offset.round() as i32;
        let paint_shm = |pool: &mut SlotPool,
                         layer: &LayerSurface,
                         text: &mut font::Text,
                         frame: &draw::Frame<'_>| {
            let Ok((buffer, canvas)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)
            else {
                return;
            };
            draw::render_shm(canvas, text, frame);
            draw::apply_window_alpha(canvas, window_alpha);
            layer.set_margin(margin, 0, 0, 0);
            layer.wl_surface().damage_buffer(0, 0, w, h);
            if buffer.attach_to(layer.wl_surface()).is_ok() {
                layer.commit();
            }
        };

        // The GPU path is panic-contained: NVIDIA's EGL can return NULL
        // displays without an error, which makes khronos-egl panic.
        let gpu = std::mem::replace(&mut self.render, Render::Shm);
        let mut gpu = match gpu {
            Render::Gpu(gpu) => gpu,
            Render::Shm => {
                paint_shm(&mut self.pool, &layer, &mut self.text, &frame);
                if Bench::active() {
                    let total = t_draw.map_or(0, |t| t.elapsed().as_micros() as u64);
                    self.bench.frame(build_us, total);
                }
                return;
            }
        };
        let text = &mut self.text;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            gpu.draw(text, &frame, window_alpha)
        }));
        if Bench::active() {
            let total = t_draw.map_or(0, |t| t.elapsed().as_micros() as u64);
            self.bench.frame(build_us, total);
            self.bench.gpu_cpu(gpu.cpu_us);
        }
        match outcome {
            Ok(Ok(())) => self.render = Render::Gpu(gpu),
            Ok(Err(e)) => {
                eprintln!("wlaunch: GPU rendering failed ({e}); using software");
                paint_shm(&mut self.pool, &layer, text, &frame);
            }
            Err(p) => {
                let msg = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&'static str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "unknown panic".into());
                eprintln!("wlaunch: GPU rendering panicked ({msg}); using software");
                paint_shm(&mut self.pool, &layer, text, &frame);
            }
        }
    }

    fn row_at(&self, y: f64) -> Option<usize> {
        let y = y as i32 - (draw::PROMPT_H + draw::PAD);
        if y < 0 {
            return None;
        }
        let row = (y / draw::ROW_H) as usize;
        if row >= draw::VISIBLE_ROWS {
            return None;
        }
        let abs = self.selected / draw::VISIBLE_ROWS * draw::VISIBLE_ROWS + row;
        (abs < self.filtered.len()).then_some(abs)
    }

    fn on_key(&mut self, event: KeyEvent) {
        if self.anim.is_closing() {
            return;
        }
        if Bench::active() {
            self.bench.key();
        }
        match event.keysym {
            Keysym::Escape => self.finish(Outcome::Cancel),
            Keysym::Return => {
                if let Some(&i) = self.filtered.get(self.selected) {
                    self.finish(Outcome::Launch(i));
                }
            }
            Keysym::Down => {
                if self.selected + 1 < self.filtered.len() {
                    self.selected += 1;
                    self.redraw();
                }
            }
            Keysym::Up => {
                self.selected = self.selected.saturating_sub(1);
                self.redraw();
            }
            Keysym::BackSpace => {
                if self.query.pop().is_some() {
                    self.refilter();
                    self.redraw();
                }
            }
            _ => {
                if self.modifiers.ctrl || self.modifiers.alt || self.modifiers.logo {
                    return;
                }
                if let Some(s) = event.utf8 {
                    self.query.push_str(&s);
                    self.refilter();
                    self.redraw();
                }
            }
        }
    }
}

impl CompositorHandler for Launcher {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        // No animation: frames are drawn on input and configure only.
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for Launcher {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Launcher {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.layer.as_ref() == Some(layer) {
            self.finish(Outcome::Cancel);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if self.layer.as_ref() != Some(layer) {
            return;
        }
        self.configured = true;
        let w = configure.new_size.0.max(draw::WIDTH as u32);
        let h = configure.new_size.1.max(draw::HEIGHT as u32);
        if (w, h) != (self.width, self.height) {
            self.width = w;
            self.height = h;
            let _ = self.pool.resize((w * h * 4) as usize);
            if let Render::Gpu(gpu) = &mut self.render {
                gpu.resize(w as i32, h as i32);
                gpu.invalidate_caches();
            }
        }
        self.redraw();
    }
}

impl SeatHandler for Launcher {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            self.keyboard.take();
        }
        if capability == Capability::Pointer {
            self.pointer.take();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Launcher {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        // Compositor-provided repeat info drives this; same handling as press.
        self.on_key(event);
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.on_key(event);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: smithay_client_toolkit::seat::keyboard::RawModifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for Launcher {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let Some(layer) = self.layer.as_ref() else {
            return;
        };
        let surface = layer.wl_surface().clone();
        for event in events {
            if event.surface != surface || self.anim.is_closing() {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if let Some(row) = self.row_at(event.position.1)
                        && self.selected != row
                    {
                        self.selected = row;
                        self.redraw();
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.filtered.is_empty() || self.anim.is_closing() {
                        continue;
                    }
                    let steps = if vertical.discrete != 0 {
                        vertical.discrete
                    } else if vertical.absolute.abs() > 5.0 {
                        vertical.absolute.signum() as i32
                    } else {
                        0
                    };
                    if steps != 0 {
                        let target = (self.selected as i32 + steps)
                            .clamp(0, self.filtered.len() as i32 - 1)
                            as usize;
                        if target != self.selected {
                            self.selected = target;
                            self.redraw();
                        }
                    }
                }
                PointerEventKind::Press { button: 0x110, .. } => {
                    if let Some(row) = self.row_at(event.position.1) {
                        self.finish(Outcome::Launch(row));
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for Launcher {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(Launcher);

impl ProvidesRegistryState for Launcher {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_dispatch2!(Launcher);
