//! Env-gated (`WLAUNCH_BENCH=1`) timing accumulation; inert otherwise.

use std::env;
use std::time::Instant;

#[derive(Default)]
pub(crate) struct Bench {
    pub(crate) t0: Option<Instant>,
    pub(crate) scan_us: u64,
    pub(crate) first_frame: Option<u64>,
    pub(crate) frames: u32,
    pub(crate) frame_min_us: u64,
    pub(crate) frame_max_us: u64,
    pub(crate) frame_total_us: u64,
    pub(crate) build_total_us: u64,
    pub(crate) key_ts: Option<Instant>,
    pub(crate) key_min_us: u64,
    pub(crate) key_max_us: u64,
    pub(crate) key_total_us: u64,
    pub(crate) keys: u32,
    /// GPU-only: CPU-side GL cost per frame, excluding swap wait.
    pub(crate) gpu_cpu_total_us: u64,
    pub(crate) gpu_cpu_max_us: u64,
    pub(crate) egl_init_us: u64,
    pub(crate) renderer_init_us: u64,
}

impl Bench {
    pub(crate) fn active() -> bool {
        env::var_os("WLAUNCH_BENCH").is_some()
    }

    pub(crate) fn frame(&mut self, build_us: u64, total_us: u64) {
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

    pub(crate) fn key(&mut self) {
        self.key_ts = Some(Instant::now());
    }

    /// Fold the pending keystroke→frame latency into the next render.
    pub(crate) fn fold_key(&mut self) {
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

    pub(crate) fn gpu_cpu(&mut self, us: u64) {
        self.gpu_cpu_total_us += us;
        self.gpu_cpu_max_us = self.gpu_cpu_max_us.max(us);
    }

    pub(crate) fn report(&self) {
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
