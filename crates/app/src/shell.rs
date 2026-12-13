//! The `tesela.exe` window: wraps `TeselaUi` in `eframe`, saves settings and window size, and provides two developer tools
//! (`--bench-hover` and, with the `capture` feature, `--screenshot`).

use crate::config::Config;
use std::path::PathBuf;
use std::time::Instant;
use tesela_ui::TeselaUi;

/// Measures CPU cost per frame by moving a synthetic pointer over the map.
pub struct Bench {
    pub secs: f32,
    warm_start: Option<Instant>,
    start: Option<Instant>,
    samples_ms: Vec<f64>,
    frames: u64,
}

impl Bench {
    pub fn new(secs: f32) -> Bench {
        Bench {
            secs,
            warm_start: None,
            start: None,
            samples_ms: Vec::new(),
            frames: 0,
        }
    }

    /// Pointer position at time `t` (seconds): a Lissajous curve that traverses the window.
    pub fn pointer_at(t: f32, w: f32, h: f32) -> (f32, f32) {
        let (cx, cy) = (w / 2.0, h / 2.0);
        (
            cx + (w * 0.36) * (t * 1.3).sin(),
            cy + (h * 0.36) * (t * 1.9 + 0.7).sin(),
        )
    }

    fn percentile(sorted: &[f64], p: f64) -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(sorted.len() - 1)]
    }

    /// Sample summary: (n, p50, p95, p99, maximum) in milliseconds.
    pub fn summary(samples: &[f64]) -> (usize, f64, f64, f64, f64) {
        let mut s = samples.to_vec();
        s.sort_by(|a, b| a.total_cmp(b));
        (
            s.len(),
            Bench::percentile(&s, 0.50),
            Bench::percentile(&s, 0.95),
            Bench::percentile(&s, 0.99),
            s.last().copied().unwrap_or(0.0),
        )
    }
}

/// `--idle-memory`: leaves the window idle for a few seconds and reads the process private working set.
pub struct IdleMemory {
    secs: f32,
    start: Option<Instant>,
}

impl IdleMemory {
    pub fn new(secs: f32) -> IdleMemory {
        IdleMemory { secs, start: None }
    }
}

pub struct Shell {
    pub ui: TeselaUi,
    pub config: Config,
    pub config_path: Option<PathBuf>,
    pub persist: bool,
    pub persist_size: bool,
    pub last_size: Option<(f32, f32)>,
    /// Settings for this session (saved values plus command-line arguments).
    pub session_settings: tesela_ui::Settings,
    pub last_title: String,
    pub bench: Option<Bench>,
    pub idle_mem: Option<IdleMemory>,
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub screenshot: Option<PathBuf>,
    /// `--overwrite`: the capture may replace an existing file.
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub screenshot_overwrite: bool,
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub shot_frames: u32,
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub shot_requested: bool,
    /// Where the screenshot callback (egui 0.37) leaves the captured image until the next frame picks it up.
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub shot_image:
        std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<eframe::egui::ColorImage>>>>,
    /// When the screenshot callback stops being waited for (`SCREENSHOT_TIMEOUT` after requesting it).
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub shot_deadline: Option<std::time::Instant>,
    pub normalize_scale: Option<(f32, f32)>,
    pub norm_frames: u32,
    /// With `--scan`: capture waits for the scan to finish and the map to appear.
    #[cfg_attr(not(feature = "capture"), allow(dead_code))]
    pub wait_explore: bool,
}

impl Shell {
    fn save_config(&mut self) {
        if !self.persist {
            return;
        }
        if self.persist_size
            && let Some((w, h)) = self.last_size
        {
            self.config.window_width = Some(w);
            self.config.window_height = Some(h);
        }
        if let Some(p) = &self.config_path
            && let Err(e) = self.config.save(p)
        {
            crate::console::print(&format!("tesela: could not save configuration: {e}"));
        }
    }

    fn finish_bench(&mut self, ctx: &eframe::egui::Context) {
        if let Some(b) = self.bench.take() {
            let (n, p50, p95, p99, max) = Bench::summary(&b.samples_ms);
            let stats = self.ui.map_stats();
            crate::console::print(&format!(
                "bench-hover: {n} frames in {:.0} s; CPU per frame: p50 {p50:.2} ms, p95 {p95:.2} ms, p99 {p99:.2} ms, max {max:.2} ms; cells {}, vertices {}",
                b.secs,
                stats.map_or(0, |s| s.cells),
                stats.map_or(0, |s| s.vertices),
            ));
        }
        ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
    }
}

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, ctx: &eframe::egui::Context, raw: &mut eframe::egui::RawInput) {
        // Move the synthetic pointer during measurement, once the map is on screen.
        if let Some(b) = &mut self.bench
            && b.start.is_some()
        {
            let t = b.start.unwrap().elapsed().as_secs_f32();
            let r = ctx.content_rect();
            let (x, y) = Bench::pointer_at(t, r.width(), r.height());
            raw.events
                .push(eframe::egui::Event::PointerMoved(eframe::egui::pos2(x, y)));
        }
    }

    fn ui(&mut self, ui: &mut eframe::egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Normalize screenshot scale to 1 point = 1 pixel so captures look the same on every display.
        if let Some((w, h)) = self.normalize_scale {
            self.norm_frames += 1;
            if self.norm_frames == 1 {
                let native = ctx.native_pixels_per_point().unwrap_or(1.0);
                ctx.set_zoom_factor(1.0 / native);
                ctx.request_repaint();
            } else if self.norm_frames == 4 {
                // At 1 point = 1 pixel, the size in points is the size in pixels.
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::InnerSize(
                    eframe::egui::vec2(w, h),
                ));
                self.normalize_scale = None;
            } else {
                ctx.request_repaint();
            }
        }
        self.ui.set_parent_window(frame);
        self.ui.show(ui);

        // Set the title based on the current screen.
        let title = self.ui.window_title();
        if title != self.last_title {
            ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
        if let Some(s) = ctx
            .input(|i| i.viewport().inner_rect)
            .map(|r| (r.width(), r.height()))
        {
            self.last_size = Some(s);
        }
        if let Some(now) = self.ui.take_settings_change() {
            // Save only changes the user made in the UI: `--theme` and `--lang` apply to this session only.
            self.config.apply_changes(self.session_settings, now);
            self.session_settings = now;
            self.save_config();
        }

        // Measure CPU cost per frame with the synthetic pointer.
        let mut done = false;
        let showing = self.ui.screen_name() == "explore";
        if let Some(b) = &mut self.bench {
            ctx.request_repaint();
            if b.start.is_none() && showing {
                // Warm-up: the first 1.5 seconds do not count (the layout and mesh are being built).
                let w = *b.warm_start.get_or_insert_with(Instant::now);
                if w.elapsed().as_secs_f32() > 1.5 {
                    b.start = Some(Instant::now());
                }
            }
            if let Some(s) = b.start {
                if let Some(cpu) = frame.info().cpu_usage {
                    b.samples_ms.push(cpu as f64 * 1000.0);
                    b.frames += 1;
                }
                if s.elapsed().as_secs_f32() >= b.secs {
                    done = true;
                }
            }
        }
        if done {
            self.finish_bench(&ctx);
        }

        // Measure idle memory starting after scanning ends. The window does not render further; it only wakes every half
        // second to check the timer.
        if let Some(m) = &mut self.idle_mem
            && self.ui.screen_name() != "scan"
        {
            let t0 = *m.start.get_or_insert_with(Instant::now);
            if t0.elapsed().as_secs_f32() >= m.secs {
                let pws = crate::memory::private_working_set().unwrap_or(0);
                crate::console::print(&format!(
                    "idle-memory: private working set {:.1} MiB after {:.0} s idle",
                    pws as f64 / 1048576.0,
                    m.secs
                ));
                self.idle_mem = None;
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }

        #[cfg(feature = "capture")]
        self.capture(&ctx);
    }

    fn on_exit(&mut self) {
        self.save_config();
    }
}

/// Maximum wait for the screenshot callback, so `--screenshot` fails with a clear error instead of hanging.
#[cfg(feature = "capture")]
const SCREENSHOT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(feature = "capture")]
impl Shell {
    /// `--screenshot`: after a few stable frames, captures the WINDOW (not the screen), saves it as a PNG without metadata,
    /// and closes.
    fn capture(&mut self, ctx: &eframe::egui::Context) {
        let Some(path) = self.screenshot.clone() else {
            return;
        };
        ctx.request_repaint();
        if self.wait_explore && self.ui.screen_name() != "explore" {
            self.shot_frames = 0;
            return;
        }
        self.shot_frames += 1;
        if !self.shot_requested && self.shot_frames > 50 {
            self.shot_requested = true;
            self.shot_deadline = Some(std::time::Instant::now() + SCREENSHOT_TIMEOUT);
            let slot = std::sync::Arc::clone(&self.shot_image);
            ctx.request_screenshot(move |image| {
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(image);
                }
            });
        }
        let image = self
            .shot_image
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if image.is_none()
            && self
                .shot_deadline
                .is_some_and(|d| std::time::Instant::now() >= d)
        {
            // egui-wgpu drops the callback (and never calls it) if it cannot read the surface back.
            crate::console::print(&format!(
                "tesela: no se obtuvo la captura en {} s (la ventana no devolvió la imagen)",
                SCREENSHOT_TIMEOUT.as_secs()
            ));
            self.screenshot = None;
            crate::output::mark_failed();
            ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            return;
        }
        if let Some(img) = image {
            let [w, h] = img.resolution();
            let mut rgba = Vec::with_capacity(w * h * 4);
            for p in img.pixels() {
                rgba.extend_from_slice(&p.to_array());
            }
            // Never overwrite an existing file unless `--overwrite` is set (also checked at startup).
            let file = match crate::output::open_output(&path, self.screenshot_overwrite) {
                Ok(f) => f,
                Err(e) => {
                    crate::console::print(&format!(
                        "tesela: {}",
                        crate::output::describe_error(&path, &e)
                    ));
                    self.screenshot = None;
                    crate::output::mark_failed();
                    ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
                    return;
                }
            };
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            // No text chunks: no software, author, or date.
            match enc
                .write_header()
                .and_then(|mut wr| wr.write_image_data(&rgba))
            {
                Ok(()) => crate::console::print(&format!("captura guardada ({w}x{h})")),
                Err(e) => {
                    crate::console::print(&format!("tesela: no se pudo escribir la captura: {e}"));
                    crate::output::mark_failed();
                }
            }
            self.screenshot = None;
            ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_puntero_sintetico_se_queda_dentro_de_la_ventana() {
        for i in 0..2000 {
            let (x, y) = Bench::pointer_at(i as f32 * 0.05, 1280.0, 800.0);
            assert!(
                (0.0..=1280.0).contains(&x) && (0.0..=800.0).contains(&y),
                "{x},{y}"
            );
        }
        // Traverse a substantial part of the area.
        let xs: Vec<f32> = (0..2000)
            .map(|i| Bench::pointer_at(i as f32 * 0.05, 1000.0, 600.0).0)
            .collect();
        assert!(xs.iter().cloned().fold(f32::MAX, f32::min) < 250.0);
        assert!(xs.iter().cloned().fold(f32::MIN, f32::max) > 750.0);
    }

    #[test]
    fn percentiles() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        let (n, p50, p95, p99, max) = Bench::summary(&v);
        assert_eq!(n, 100);
        assert!((p50 - 50.0).abs() <= 1.0);
        assert!((p95 - 95.0).abs() <= 1.0);
        assert!((p99 - 99.0).abs() <= 1.0);
        assert_eq!(max, 100.0);
        assert_eq!(Bench::summary(&[]).0, 0);
    }
}
