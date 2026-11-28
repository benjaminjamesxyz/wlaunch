//! EGL/GLES2 renderer — opt-in via `WLAUNCH_GPU=1`; software `wl_shm` is the
//! default.
//!
//! Composites the same [`draw::Frame`] op list as the software renderer:
//! panel and selection as signed-distance rounded rects (GPU-native edge AA),
//! text and icons as quads from a shared coverage/RGBA atlas. Callers fall
//! back to software rendering on `Err` or panic.

use std::collections::HashMap;
use std::os::raw::c_void;
use std::time::Instant;

use glow::{self as gl, HasContext};
use khronos_egl as egl;
use wayland_client::backend::ObjectId;
use wayland_egl::WlEglSurface;

use crate::draw::{Frame, Op};
use crate::font::Text;

const ATLAS_SIZE: i32 = 1024;
/// `EGL_PLATFORM_WAYLAND` is not exposed by khronos-egl 6.
const EGL_PLATFORM_WAYLAND: egl::Enum = 0x31D8;

type Egl = egl::DynamicInstance<egl::EGL1_5>;

const A_POS: u32 = 0;
const A_UV: u32 = 1;
const A_COLOR: u32 = 2;

/// Rect program with its uniform locations, queried once after linking.
struct RectProgram {
    program: gl::Program,
    size: Option<gl::UniformLocation>,
    rect: Option<gl::UniformLocation>,
    radius: Option<gl::UniformLocation>,
    color: Option<gl::UniformLocation>,
}

/// Textured-quad program with its uniform locations, queried once after linking.
struct TexProgram {
    program: gl::Program,
    size: Option<gl::UniformLocation>,
    tex: Option<gl::UniformLocation>,
}

const TEX_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_color;
uniform vec2 u_size;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    gl_Position = vec4(a_pos.x / u_size.x * 2.0 - 1.0, 1.0 - a_pos.y / u_size.y * 2.0, 0.0, 1.0);
    v_uv = a_uv;
    v_color = a_color;
}
";

const TEX_FS: &str = "
precision mediump float;
uniform sampler2D u_tex;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    gl_FragColor = v_color * texture2D(u_tex, v_uv);
}
";

const RECT_VS: &str = "
attribute vec2 a_pos;
uniform vec2 u_size;
varying vec2 v_pos;
void main() {
    gl_Position = vec4(a_pos.x / u_size.x * 2.0 - 1.0, 1.0 - a_pos.y / u_size.y * 2.0, 0.0, 1.0);
    v_pos = a_pos;
}
";

const RECT_FS: &str = "
precision mediump float;
uniform vec4 u_rect;
uniform float u_radius;
uniform vec4 u_color;
varying vec2 v_pos;
void main() {
    vec2 center = u_rect.xy + u_rect.zw * 0.5;
    vec2 half = u_rect.zw * 0.5 - vec2(u_radius);
    vec2 d = abs(v_pos - center) - half;
    float dist = length(max(d, vec2(0.0))) + min(max(d.x, d.y), 0.0) - u_radius;
    float cov = clamp(0.5 - dist, 0.0, 1.0);
    gl_FragColor = vec4(u_color.rgb, u_color.a * cov);
}
";

/// Row-packing glyph/icon atlas: one 1024-wide RGBA texture.
struct Atlas {
    tex: gl::Texture,
    x: i32,
    y: i32,
    row_h: i32,
}

impl Atlas {
    fn new(gl: &gl::Context) -> Self {
        let tex = unsafe { gl.create_texture() }.expect("create atlas texture");
        unsafe {
            gl.bind_texture(gl::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR as i32);
            gl.tex_parameter_i32(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
            gl.tex_parameter_i32(gl::TEXTURE_2D, gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(gl::TEXTURE_2D, gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE as i32);
            let blank = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize];
            gl.tex_image_2d(
                gl::TEXTURE_2D,
                0,
                gl::RGBA as i32,
                ATLAS_SIZE,
                ATLAS_SIZE,
                0,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                gl::PixelUnpackData::Slice(Some(blank.as_slice())),
            );
        }
        Self {
            tex,
            x: 0,
            y: 0,
            row_h: 0,
        }
    }

    /// Reserve a cell and return its top-left slot in atlas pixels.
    fn reserve(&mut self, w: i32, h: i32) -> (i32, i32) {
        if self.x + w > ATLAS_SIZE {
            self.x = 0;
            self.y += self.row_h;
            self.row_h = 0;
        }
        let slot = (self.x, self.y);
        self.x += w;
        self.row_h = self.row_h.max(h);
        slot
    }

    /// Restart packing at the origin; later uploads overwrite the old cells.
    fn reset(&mut self) {
        self.x = 0;
        self.y = 0;
        self.row_h = 0;
    }
}

/// Expand a top-left anchored rect into six triangle vertices (2 floats/vert).
fn quad_verts(x: i32, y: i32, w: i32, h: i32) -> [f32; 12] {
    let (x, y, w, h) = (x as f32, y as f32, w as f32, h as f32);
    [
        x,
        y,
        x + w,
        y,
        x,
        y + h, //
        x + w,
        y,
        x + w,
        y + h,
        x,
        y + h,
    ]
}

/// Append one textured quad (`at`/`size` in px, atlas `slot` in px) to `batch`.
fn push_tex_quad(
    batch: &mut Vec<f32>,
    at: (i32, i32),
    size: (i32, i32),
    slot: (i32, i32),
    color: [u8; 3],
) {
    let ((x, y), (w, h), (ax, ay)) = (
        (at.0 as f32, at.1 as f32),
        (size.0 as f32, size.1 as f32),
        (slot.0 as f32, slot.1 as f32),
    );
    // UVs are atlas-pixel slots; normalize into 0..1 sampler space.
    let (ux, uy, uw, uh) = (
        ax / ATLAS_SIZE as f32,
        ay / ATLAS_SIZE as f32,
        w / ATLAS_SIZE as f32,
        h / ATLAS_SIZE as f32,
    );
    let verts = [
        (x, y, ux, uy),
        (x + w, y, ux + uw, uy),
        (x, y + h, ux, uy + uh),
        (x + w, y, ux + uw, uy),
        (x + w, y + h, ux + uw, uy + uh),
        (x, y + h, ux, uy + uh),
    ];
    for (vx, vy, ux, uy) in verts {
        batch.extend_from_slice(&[
            vx,
            vy,
            ux,
            uy,
            color[0] as f32 / 255.0,
            color[1] as f32 / 255.0,
            color[2] as f32 / 255.0,
            1.0,
        ]);
    }
}

/// Compile a vertex+fragment pair into a linked GLES2 program.
fn compile(gl: &gl::Context, vs: &str, fs: &str) -> Result<gl::Program, String> {
    unsafe {
        let program = gl.create_program().expect("create program");
        let v = gl
            .create_shader(gl::VERTEX_SHADER)
            .expect("create vertex shader");
        let f = gl
            .create_shader(gl::FRAGMENT_SHADER)
            .expect("create fragment shader");
        gl.shader_source(v, vs);
        gl.compile_shader(v);
        gl.shader_source(f, fs);
        gl.compile_shader(f);
        if !gl.get_shader_compile_status(v) || !gl.get_shader_compile_status(f) {
            return Err(format!(
                "shader compile failed: {} / {}",
                gl.get_shader_info_log(v),
                gl.get_shader_info_log(f)
            ));
        }
        gl.attach_shader(program, v);
        gl.attach_shader(program, f);
        // Fixed attribute locations, bound before linking.
        gl.bind_attrib_location(program, A_POS, "a_pos");
        gl.bind_attrib_location(program, A_UV, "a_uv");
        gl.bind_attrib_location(program, A_COLOR, "a_color");
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        gl.detach_shader(program, v);
        gl.detach_shader(program, f);
        gl.delete_shader(v);
        gl.delete_shader(f);
        Ok(program)
    }
}

/// Upload a coverage-alpha glyph (RGB white, A = coverage).
fn upload_coverage(gl: &gl::Context, atlas: &Atlas, x: i32, y: i32, bitmap: &[u8], w: i32, h: i32) {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for cov in bitmap {
        rgba.extend_from_slice(&[255, 255, 255, *cov]);
    }
    unsafe {
        gl.bind_texture(gl::TEXTURE_2D, Some(atlas.tex));
        gl.tex_sub_image_2d(
            gl::TEXTURE_2D,
            0,
            x,
            y,
            w,
            h,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            gl::PixelUnpackData::Slice(Some(rgba.as_slice())),
        );
    }
}

/// Upload a straight-alpha RGBA image (icons).
fn upload_rgba(gl: &gl::Context, atlas: &Atlas, x: i32, y: i32, rgba: &[u8], w: i32, h: i32) {
    unsafe {
        gl.bind_texture(gl::TEXTURE_2D, Some(atlas.tex));
        gl.tex_sub_image_2d(
            gl::TEXTURE_2D,
            0,
            x,
            y,
            w,
            h,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            gl::PixelUnpackData::Slice(Some(rgba)),
        );
    }
}

/// EGL display acquired before any surface exists.
pub struct GpuDisplay {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
}

impl GpuDisplay {
    /// Acquire the EGL display on the Wayland connection. `Err` or panic
    /// means no usable EGL and the caller should fall back to software.
    pub fn new(wl_display: *mut c_void) -> Result<Self, String> {
        if !wayland_egl::is_available() {
            return Err("libwayland-egl is not available".into());
        }

        // SAFETY: libEGL.so.1 stays loaded inside the returned instance.
        let lib = unsafe { libloading::Library::new("libEGL.so.1") }
            .map_err(|e| format!("loading libEGL.so.1: {e}"))?;
        // SAFETY: an EGL implementation able to drive Wayland exposes EGL 1.5.
        let egl: egl::DynamicInstance<egl::EGL1_5> =
            unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required_from(lib) }
                .map_err(|e| format!("EGL 1.5 entry points: {e:?}"))?;
        // SAFETY: wl_display is the live connection's display; the platform
        // extension routes EGL to it (the default display may not on NVIDIA).
        // The attrib list must be EGL_NONE-terminated — an empty slice is a
        // dangling pointer that EGL dereferences (BadParameter).
        let display = unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_WAYLAND,
                wl_display as egl::NativeDisplayType,
                &[egl::NONE as usize],
            )
            .or_else(|_e| {
                egl.get_display(egl::DEFAULT_DISPLAY as egl::NativeDisplayType)
                    .ok_or(egl::Error::BadDisplay)
            })
        }
        .map_err(|e| format!("eglGetPlatformDisplay: {e:?}"))?;
        egl.initialize(display)
            .map_err(|e| format!("eglInitialize: {e:?}"))?;
        Ok(Self { egl, display })
    }

    /// Create the GLES2 renderer bound to a `wl_surface`. Consumes the display
    /// handles (they move into the renderer).
    pub fn create_renderer(
        self,
        surface_id: ObjectId,
        width: i32,
        height: i32,
    ) -> Result<Gpu, String> {
        let attrs: [egl::Int; 17] = [
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES2_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::DEPTH_SIZE,
            0,
            egl::STENCIL_SIZE,
            0,
            egl::NONE,
        ];
        // Config + context selection must precede wl_egl_window creation:
        // NVIDIA's wayland platform reports zero configs once a window is
        // attached to the display's surface.
        // Pre-allocate: an empty Vec means a NULL buffer to EGL, and
        // khronos-egl then only returns the count without filling configs.
        let mut configs = Vec::with_capacity(64);
        self.egl
            .choose_config(self.display, &attrs, &mut configs)
            .map_err(|e| format!("choosing EGL config: {e:?}"))?;
        let config = configs.into_iter().next().ok_or("no matching EGL config")?;
        let context = self
            .egl
            .create_context(self.display, config, None, &[0x3098, 2, egl::NONE])
            .map_err(|e| format!("creating EGL context: {e:?}"))?;
        self.egl
            .bind_api(egl::OPENGL_ES_API)
            .map_err(|e| format!("binding GLES API: {e:?}"))?;
        let wl_window = WlEglSurface::new(surface_id, width, height)
            .map_err(|e| format!("EGL window: {e:?}"))?;
        // SAFETY: wl_window is a live wl_egl_window backing this surface.
        let surface = unsafe {
            self.egl.create_window_surface(
                self.display,
                config,
                wl_window.ptr() as egl::NativeWindowType,
                None,
            )
        }
        .map_err(|e| format!("creating EGL window surface: {e:?}"))?;
        self.egl
            .make_current(self.display, Some(surface), Some(surface), Some(context))
            .map_err(|e| format!("eglMakeCurrent: {e:?}"))?;

        // SAFETY: EGL context is current; the loader pulls GL pointers from it.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| match self.egl.get_proc_address(name) {
                Some(p) => p as *const c_void,
                None => std::ptr::null(),
            })
        };
        let (rect_program, tex_program) = build_programs(&gl)?;
        let vbo = unsafe { gl.create_buffer() }.expect("create vbo");
        let atlas = Atlas::new(&gl);
        unsafe {
            gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, 1);
            gl.enable(gl::BLEND);
            gl.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
            gl.viewport(0, 0, width, height);
        }
        // SAFETY: a current GLES context is required, established above.
        let renderer = unsafe { gl.get_parameter_string(gl::RENDERER) };

        Ok(Gpu {
            egl: self.egl,
            display: self.display,
            surface,
            wl_window,
            gl,
            rect_program,
            tex_program,
            vbo,
            atlas,
            glyph_slots: HashMap::new(),
            icon_slots: HashMap::new(),
            renderer,
            cpu_us: 0,
        })
    }
}

/// The GPU renderer: owns the EGL context/surface and GL objects.
pub struct Gpu {
    egl: Egl,
    display: egl::Display,
    surface: egl::Surface,
    wl_window: WlEglSurface,
    gl: gl::Context,
    rect_program: RectProgram,
    tex_program: TexProgram,
    vbo: gl::Buffer,
    atlas: Atlas,
    glyph_slots: HashMap<char, (i32, i32)>,
    icon_slots: HashMap<usize, (i32, i32)>,
    renderer: String,
    /// CPU-side GL command cost of the last draw, excluding swap wait.
    pub cpu_us: u64,
}

impl Gpu {
    pub fn renderer_name(&self) -> &str {
        &self.renderer
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        self.wl_window.resize(width, height, 0, 0);
        unsafe { self.gl.viewport(0, 0, width, height) };
    }

    /// Forget every glyph and icon atlas slot. Call after the output scale
    /// changes: glyphs and icons come back at a new size.
    pub fn invalidate_caches(&mut self) {
        self.atlas.reset();
        self.glyph_slots.clear();
        self.icon_slots.clear();
    }

    /// Composite one frame and swap. `Err` marks the GPU path unusable.
    /// `window_alpha` (0..=255) fades the whole framebuffer, as the software
    /// path's window-level alpha does.
    pub fn draw(
        &mut self,
        text: &mut Text,
        frame: &Frame<'_>,
        window_alpha: u8,
    ) -> Result<(), String> {
        let t_cpu = Instant::now();
        let view = (frame.w, frame.h);
        unsafe {
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(gl::COLOR_BUFFER_BIT);
            self.gl.enable(gl::BLEND);
            self.gl.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
            self.gl.bind_buffer(gl::ARRAY_BUFFER, Some(self.vbo));
        }
        for op in &frame.ops {
            if let Op::RoundRect {
                x,
                y,
                w,
                h,
                radius,
                color,
            } = op
            {
                self.draw_round_rect(view, (*x, *y), (*w, *h), *radius, *color);
            }
        }
        self.draw_text_icons(text, frame);
        if window_alpha != 255 {
            // dst = dst * src_alpha on all four channels.
            unsafe {
                self.gl.blend_func(gl::ZERO, gl::SRC_ALPHA);
            }
            // One px past the view on every side: the outer pixel centres
            // would sit at distance -0.5, where mediump rounding can halve
            // the coverage of the last column.
            self.draw_round_rect(
                view,
                (-1, -1),
                (view.0 + 2, view.1 + 2),
                0,
                [0, 0, 0, window_alpha],
            );
            unsafe {
                self.gl.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
            }
        }
        self.cpu_us = t_cpu.elapsed().as_micros() as u64;
        self.egl
            .swap_buffers(self.display, self.surface)
            .map_err(|e| format!("eglSwapBuffers: {e:?}"))
    }

    /// One SDF rounded rect through the rect program.
    fn draw_round_rect(
        &self,
        view: (i32, i32),
        at: (i32, i32),
        size: (i32, i32),
        radius: i32,
        color: [u8; 4],
    ) {
        let gl = &self.gl;
        let (x, y) = at;
        let (w, h) = size;
        let RectProgram {
            program,
            size: view_loc,
            rect,
            radius: radius_loc,
            color: color_loc,
        } = &self.rect_program;
        let bytes: Vec<u8> = quad_verts(x, y, w, h)
            .iter()
            .flat_map(|f| f.to_ne_bytes())
            .collect();
        unsafe {
            gl.use_program(Some(*program));
            gl.uniform_2_f32(view_loc.as_ref(), view.0 as f32, view.1 as f32);
            gl.uniform_4_f32(rect.as_ref(), x as f32, y as f32, w as f32, h as f32);
            gl.uniform_1_f32(radius_loc.as_ref(), radius as f32);
            gl.uniform_4_f32(
                color_loc.as_ref(),
                color[0] as f32 / 255.0,
                color[1] as f32 / 255.0,
                color[2] as f32 / 255.0,
                color[3] as f32 / 255.0,
            );
            gl.buffer_data_u8_slice(gl::ARRAY_BUFFER, &bytes, gl::STREAM_DRAW);
            gl.vertex_attrib_pointer_f32(A_POS, 2, gl::FLOAT, false, 2 * 4, 0);
            gl.enable_vertex_attrib_array(A_POS);
            gl.draw_arrays(gl::TRIANGLES, 0, 6);
        }
    }

    /// Glyph and icon quads from the shared atlas, one streamed batch.
    fn draw_text_icons(&mut self, text: &mut Text, frame: &Frame<'_>) {
        let Self {
            atlas,
            glyph_slots,
            icon_slots,
            tex_program,
            ..
        } = self;
        let gl = &self.gl;
        unsafe {
            gl.use_program(Some(tex_program.program));
            gl.uniform_2_f32(tex_program.size.as_ref(), frame.w as f32, frame.h as f32);
            gl.active_texture(gl::TEXTURE0);
            gl.bind_texture(gl::TEXTURE_2D, Some(atlas.tex));
            gl.uniform_1_i32(tex_program.tex.as_ref(), 0);
        }
        let mut batch: Vec<f32> = Vec::new();
        for op in &frame.ops {
            match op {
                Op::Text { x, y, color, s } => {
                    text.for_each_glyph(*x, *y, s, frame.w, |gx, top, ch, metrics, bitmap| {
                        let slot = if let Some(slot) = glyph_slots.get(&ch) {
                            *slot
                        } else {
                            let w = metrics.width as i32;
                            let h = metrics.height as i32;
                            let slot = atlas.reserve(w, h);
                            upload_coverage(gl, atlas, slot.0, slot.1, bitmap, w, h);
                            glyph_slots.insert(ch, slot);
                            slot
                        };
                        push_tex_quad(
                            &mut batch,
                            (gx, top),
                            (metrics.width as i32, metrics.height as i32),
                            slot,
                            *color,
                        );
                    });
                }
                Op::Icon { x, y, icon, key } => {
                    let slot = if let Some(slot) = icon_slots.get(key) {
                        *slot
                    } else {
                        let w = icon.width as i32;
                        let h = icon.height as i32;
                        let slot = atlas.reserve(w, h);
                        upload_rgba(gl, atlas, slot.0, slot.1, &icon.rgba, w, h);
                        icon_slots.insert(*key, slot);
                        slot
                    };
                    push_tex_quad(
                        &mut batch,
                        (*x, *y),
                        (icon.width as i32, icon.height as i32),
                        slot,
                        [255, 255, 255],
                    );
                }
                Op::RoundRect { .. } => {}
            }
        }
        unsafe {
            let bytes: Vec<u8> = batch.iter().flat_map(|f| f.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(gl::ARRAY_BUFFER, &bytes, gl::STREAM_DRAW);
            let stride = 8 * 4;
            gl.vertex_attrib_pointer_f32(A_POS, 2, gl::FLOAT, false, stride, 0);
            gl.vertex_attrib_pointer_f32(A_UV, 2, gl::FLOAT, false, stride, 2 * 4);
            gl.vertex_attrib_pointer_f32(A_COLOR, 4, gl::FLOAT, false, stride, 4 * 4);
            gl.enable_vertex_attrib_array(A_POS);
            gl.enable_vertex_attrib_array(A_UV);
            gl.enable_vertex_attrib_array(A_COLOR);
            gl.draw_arrays(gl::TRIANGLES, 0, (batch.len() / 8) as i32);
        }
    }
}

/// Link both programs and query their uniform locations once.
fn build_programs(gl: &gl::Context) -> Result<(RectProgram, TexProgram), String> {
    let rect_program = compile(gl, RECT_VS, RECT_FS)?;
    let tex_program = compile(gl, TEX_VS, TEX_FS)?;
    Ok(unsafe {
        (
            RectProgram {
                program: rect_program,
                size: gl.get_uniform_location(rect_program, "u_size"),
                rect: gl.get_uniform_location(rect_program, "u_rect"),
                radius: gl.get_uniform_location(rect_program, "u_radius"),
                color: gl.get_uniform_location(rect_program, "u_color"),
            },
            TexProgram {
                program: tex_program,
                size: gl.get_uniform_location(tex_program, "u_size"),
                tex: gl.get_uniform_location(tex_program, "u_tex"),
            },
        )
    })
}
