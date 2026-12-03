//! Direct Wayland session: wlr-layer-shell surface, seat input. Software `wl_shm`
//! rendering is the default; GPU (EGL/GLES2) is opt-in via `WLAUNCH_GPU=1`.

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

use crate::bench::Bench;
use crate::{anim, apps, draw, font, gpu, icons, power};

enum Outcome {
    Cancel,
    Launch(usize),
}

/// Active rasterization path; software by default, GPU when opted in and available.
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
    /// Buffer px per logical px. Layout, animation and margins stay in logical
    /// px; only buffers scale, so `width`/`height` are buffer px.
    scale: i32,
    /// The layer surface's logical size.
    logical: (u32, u32),
    /// The launcher lists power actions instead of apps.
    power_menu: bool,
    exit: Option<LoopSignal>,
    outcome: Outcome,
    bench: Bench,
}

/// Run `f` under `catch_unwind`: the documented containment for driver panics.
/// Any `Err` or panic means software, after one stderr line.
fn guarded<T>(what: &str, f: impl FnOnce() -> Result<T, String>) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(value)) => Some(value),
        Ok(Err(e)) => {
            eprintln!("wlaunch: GPU {what} unavailable ({e}); using software rendering");
            None
        }
        Err(p) => {
            eprintln!(
                "wlaunch: GPU {what} panicked ({}); using software rendering",
                panic_message(&*p)
            );
            None
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else {
        "unknown panic".into()
    }
}

/// Try to acquire the EGL display. Any failure or panic means software.
fn acquire_gpu_display(conn: &wayland_client::Connection) -> Option<gpu::GpuDisplay> {
    guarded("init", || {
        gpu::GpuDisplay::new(conn.backend().display_ptr().cast())
    })
}

/// Create the GPU renderer on a `wl_surface`. Any failure or panic means
/// software.
fn create_render(
    gpu_display: gpu::GpuDisplay,
    surface_id: wayland_client::backend::ObjectId,
    width: i32,
    height: i32,
) -> Render {
    guarded("renderer", || {
        gpu_display
            .create_renderer(surface_id, width, height)
            .map(Box::new)
    })
    .map_or(Render::Shm, |gpu| {
        eprintln!("wlaunch: GPU rendering active ({})", gpu.renderer_name());
        Render::Gpu(gpu)
    })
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

pub fn run(initial_query: &str, power_menu: bool) -> Result<(), String> {
    session_env()?;
    let mut bench = Bench {
        t0: Bench::active().then(Instant::now),
        ..Default::default()
    };
    let Session {
        conn,
        globals,
        queue,
        compositor: compositor_state,
        layer_shell,
        shm,
        pool,
    } = open()?;
    let qh = queue.handle();
    let t_scan = Bench::active().then(Instant::now);
    let app_list = list_entries(power_menu);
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
        scale: 1,
        logical: (draw::WIDTH as u32, draw::HEIGHT as u32),
        power_menu,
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

/// An open Wayland connection with every global the launcher needs bound.
struct Session {
    conn: Connection,
    globals: wayland_client::globals::GlobalList,
    queue: wayland_client::EventQueue<Launcher>,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
}

/// Fail when there is no Wayland session to connect to.
fn session_env() -> Result<(), String> {
    if env::var_os("WAYLAND_DISPLAY").is_none() && env::var_os("WAYLAND_SOCKET").is_none() {
        return Err("not in a Wayland session: WAYLAND_DISPLAY is unset".into());
    }
    Ok(())
}

/// The entries to list: power actions, or the installed applications.
fn list_entries(power_menu: bool) -> Vec<apps::App> {
    if power_menu {
        power::entries()
    } else {
        apps::scan()
    }
}

/// Connect and bind `wl_compositor`, `wlr-layer-shell` and `wl_shm`.
fn open() -> Result<Session, String> {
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
    Ok(Session {
        conn,
        globals,
        queue,
        compositor: compositor_state,
        layer_shell,
        shm,
        pool,
    })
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
        let rows = visible_rows(
            &self.apps,
            &self.filtered,
            page,
            &mut self.icon_cache,
            self.scale,
        );
        let window_alpha = (self.anim.alpha * 255.0).round() as u8;
        self.bench.fold_key();
        let t_build = Bench::active().then(Instant::now);
        let frame = {
            let Self { text, query, .. } = self;
            let noun = if self.power_menu { "actions" } else { "apps" };
            let list = draw::List {
                total: self.filtered.len(),
                noun,
                rows: &rows,
            };
            draw::build_frame(
                text,
                query,
                &list,
                self.selected - page,
                self.anim.highlight_y,
                draw::View {
                    w,
                    h,
                    scale: self.scale,
                },
            )
        };
        let build_us = t_build.map_or(0, |t| t.elapsed().as_micros() as u64);
        let t_draw = Bench::active().then(Instant::now);
        let layer = layer.clone();
        // The slide moves the window for both renderers; the margin is logical px.
        layer.set_margin(-self.anim.offset.round() as i32, 0, 0, 0);

        // The GPU path is panic-contained: NVIDIA's EGL can return NULL
        // displays without an error, which makes khronos-egl panic.
        let gpu = std::mem::replace(&mut self.render, Render::Shm);
        let mut gpu = match gpu {
            Render::Gpu(gpu) => gpu,
            Render::Shm => {
                paint_shm(&mut self.pool, &layer, &mut self.text, &frame, window_alpha);
                if Bench::active() {
                    let total = t_draw.map_or(0, |t| t.elapsed().as_micros() as u64);
                    self.bench.frame(build_us, total);
                }
                return;
            }
        };
        let text = &mut self.text;
        let drawn = guarded("draw", || gpu.draw(text, &frame, window_alpha));
        if Bench::active() {
            let total = t_draw.map_or(0, |t| t.elapsed().as_micros() as u64);
            self.bench.frame(build_us, total);
            self.bench.gpu_cpu(gpu.cpu_us);
        }
        if drawn.is_some() {
            self.render = Render::Gpu(gpu);
        } else {
            paint_shm(&mut self.pool, &layer, text, &frame, window_alpha);
        }
    }

    /// Size the buffers for the current logical size and scale.
    fn resize_buffers(&mut self) {
        let w = self.logical.0.max(draw::WIDTH as u32) * self.scale as u32;
        let h = self.logical.1.max(draw::HEIGHT as u32) * self.scale as u32;
        if (w, h) != (self.width, self.height) {
            self.width = w;
            self.height = h;
            let _ = self.pool.resize((w * h * 4) as usize);
            if let Render::Gpu(gpu) = &mut self.render {
                gpu.resize(w as i32, h as i32);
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
            Keysym::Return | Keysym::KP_Enter => {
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
                // libxkbcommon maps Tab and Delete to control bytes; only real
                // text belongs in the query.
                if let Some(s) = event.utf8
                    && !s.chars().any(char::is_control)
                {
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
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self
            .layer
            .as_ref()
            .is_none_or(|l| l.wl_surface() != surface)
            || new_factor < 1
            || new_factor == self.scale
        {
            return;
        }
        // Before any buffer is committed at the new size.
        surface.set_buffer_scale(new_factor);
        self.scale = new_factor;
        self.text.set_scale(new_factor);
        self.icon_cache.clear(); // icons are decoded per scale
        if let Render::Gpu(gpu) = &mut self.render {
            gpu.invalidate_caches();
        }
        self.resize_buffers();
        if self.configured {
            // Never attach a buffer before the initial layer-shell configure.
            self.redraw();
        }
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
        // No frame-callback pacing: input, configure and timer ticks draw.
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
        self.logical = configure.new_size;
        self.resize_buffers();
        self.redraw();
    }
}

/// The visible page's rows, loading their icons into `cache` on first use.
fn visible_rows<'a>(
    apps: &'a [apps::App],
    filtered: &[usize],
    page: usize,
    cache: &'a mut HashMap<usize, Option<icons::Icon>>,
    scale: i32,
) -> Vec<draw::Row<'a>> {
    for &i in filtered.iter().skip(page).take(draw::VISIBLE_ROWS) {
        cache.entry(i).or_insert_with(|| {
            icons::load(
                apps[i].icon_name.as_deref().unwrap_or(""),
                icons::ICON_SIZE * scale as u32,
            )
        });
    }
    filtered
        .iter()
        .skip(page)
        .take(draw::VISIBLE_ROWS)
        .map(|&i| draw::Row {
            name: apps[i].name.as_str(),
            icon: cache.get(&i).and_then(|s| s.as_ref()),
            key: i,
        })
        .collect()
}

/// Rasterize `frame` into a shm buffer and commit it on `layer`.
fn paint_shm(
    pool: &mut SlotPool,
    layer: &LayerSurface,
    text: &mut font::Text,
    frame: &draw::Frame<'_>,
    window_alpha: u8,
) {
    let (w, h) = (frame.w, frame.h);
    let Ok((buffer, px)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else {
        return;
    };
    let mut canvas = crate::canvas::Canvas::new(px, w, h);
    draw::render_shm(&mut canvas, text, frame);
    canvas.fade(window_alpha);
    layer.wl_surface().damage_buffer(0, 0, w, h);
    if buffer.attach_to(layer.wl_surface()).is_ok() {
        layer.commit();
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
