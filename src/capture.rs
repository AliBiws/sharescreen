//! Screen capture.
//!
//! macOS: ScreenCaptureKit (via xcap's video recorder), cursor drawn by the OS.
//! Windows: DXGI desktop duplication (via xcap's video recorder); the cursor
//! position is sent separately and drawn by the viewer.
//! Linux / fallback: periodic screenshots.
//! Test pattern: a synthetic moving image, for automated tests and demos
//! (`SHARESCREEN_TEST_PATTERN=1`), works without any display.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static TEST_PATTERN: AtomicBool = AtomicBool::new(false);

/// Capture a synthetic test pattern instead of the real screen.
pub fn use_test_pattern(on: bool) {
    TEST_PATTERN.store(on, Ordering::SeqCst);
}

pub fn test_pattern() -> bool {
    TEST_PATTERN.load(Ordering::SeqCst) || std::env::var_os("SHARESCREEN_TEST_PATTERN").is_some()
}

const PATTERN_W: u32 = 1280;
const PATTERN_H: u32 = 720;

use xcap::Monitor;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

impl MonitorInfo {
    pub fn label(&self) -> String {
        let star = if self.primary { " (main)" } else { "" };
        format!("{}{} — {}×{}", self.name, star, self.width, self.height)
    }
}

pub fn list_monitors() -> Vec<MonitorInfo> {
    if test_pattern() {
        return vec![MonitorInfo {
            index: 0,
            name: "Test pattern".into(),
            width: PATTERN_W,
            height: PATTERN_H,
            primary: true,
        }];
    }
    let Ok(monitors) = Monitor::all() else { return Vec::new() };
    monitors
        .iter()
        .enumerate()
        .map(|(index, m)| {
            let scale = m.scale_factor().unwrap_or(1.0).max(1.0);
            let name = m
                .friendly_name()
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| m.name().ok())
                .unwrap_or_else(|| format!("Display {}", index + 1));
            MonitorInfo {
                index,
                name,
                width: (m.width().unwrap_or(0) as f32 * scale).round() as u32,
                height: (m.height().unwrap_or(0) as f32 * scale).round() as u32,
                primary: m.is_primary().unwrap_or(index == 0),
            }
        })
        .collect()
}

pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

enum Backend {
    Recorder { recorder: xcap::VideoRecorder, rx: xcap::FrameReceiver },
    Screenshot { interval: Duration, next: Instant },
    Pattern { interval: Duration, next: Instant, start: Instant },
}

pub struct Capturer {
    monitor: Option<Monitor>,
    backend: Backend,
    /// True when the captured image already contains the mouse cursor.
    pub cursor_in_image: bool,
    origin: (i32, i32),
    scale: f32,
}

impl Capturer {
    pub fn new(monitor_index: usize, fps: u32) -> anyhow::Result<Self> {
        let interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
        if test_pattern() {
            return Ok(Self {
                monitor: None,
                backend: Backend::Pattern { interval, next: Instant::now(), start: Instant::now() },
                cursor_in_image: false,
                origin: (0, 0),
                scale: 1.0,
            });
        }
        let monitors = Monitor::all()?;
        let monitor = monitors
            .into_iter()
            .nth(monitor_index)
            .ok_or_else(|| anyhow::anyhow!("display {} not found", monitor_index + 1))?;
        let origin = (monitor.x().unwrap_or(0), monitor.y().unwrap_or(0));
        let scale = monitor.scale_factor().unwrap_or(1.0);

        let (backend, cursor_in_image) = match start_recorder(&monitor, fps) {
            Ok((recorder, rx, cursor)) => (Backend::Recorder { recorder, rx }, cursor),
            Err(e) => {
                eprintln!("[capture] video recorder unavailable ({e}), using screenshots");
                (Backend::Screenshot { interval, next: Instant::now() }, false)
            }
        };
        Ok(Self { monitor: Some(monitor), backend, cursor_in_image, origin, scale })
    }

    /// Wait up to `timeout` for the next frame. `Ok(None)` means no new frame
    /// (the screen did not change).
    pub fn next_frame(&mut self, timeout: Duration) -> anyhow::Result<Option<RawFrame>> {
        match &mut self.backend {
            Backend::Recorder { rx, .. } => match rx.recv_timeout(timeout) {
                Ok(f) => {
                    if f.raw.len() < (f.width * f.height * 4) as usize {
                        return Ok(None); // HDR or empty frame
                    }
                    Ok(Some(RawFrame { width: f.width, height: f.height, rgba: f.raw }))
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("screen capture stopped (permission revoked or display changed)")
                }
            },
            Backend::Screenshot { interval, next } => {
                let now = Instant::now();
                if now < *next {
                    std::thread::sleep((*next - now).min(timeout));
                    if Instant::now() < *next {
                        return Ok(None);
                    }
                }
                *next = Instant::now() + *interval;
                let monitor = self.monitor.as_ref().ok_or_else(|| anyhow::anyhow!("no display"))?;
                let img = monitor.capture_image()?;
                let (width, height) = img.dimensions();
                Ok(Some(RawFrame { width, height, rgba: img.into_raw() }))
            }
            Backend::Pattern { interval, next, start } => {
                let now = Instant::now();
                if now < *next {
                    std::thread::sleep((*next - now).min(timeout));
                    if Instant::now() < *next {
                        return Ok(None);
                    }
                }
                *next = Instant::now() + *interval;
                Ok(Some(pattern_frame(start.elapsed().as_secs_f32())))
            }
        }
    }

    /// Mouse position relative to this display, in captured pixels.
    pub fn cursor_position(&self, frame_w: u32, frame_h: u32) -> Option<(i32, i32)> {
        if let Backend::Pattern { start, .. } = &self.backend {
            let t = start.elapsed().as_secs_f32();
            let x = (frame_w as f32 * (0.5 + 0.35 * (t * 0.9).cos())) as i32;
            let y = (frame_h as f32 * (0.5 + 0.30 * (t * 1.3).sin())) as i32;
            return Some((x, y));
        }
        let (x, y) = cursor::position()?;
        let (lx, ly) = (x - self.origin.0, y - self.origin.1);
        // Cursor APIs report physical pixels on Windows (the process is DPI
        // aware) and logical points elsewhere.
        let s = if cfg!(windows) { 1.0 } else { self.scale.max(1.0) };
        let (px, py) = ((lx as f32 * s) as i32, (ly as f32 * s) as i32);
        if px < 0 || py < 0 || px >= frame_w as i32 || py >= frame_h as i32 {
            return None;
        }
        Some((px, py))
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        if let Backend::Recorder { recorder, .. } = &self.backend {
            let _ = recorder.stop();
        }
    }
}

/// Soft background gradient with a few moving cards, so diffs and
/// encoding behave like a real desktop with some motion.
fn pattern_frame(t: f32) -> RawFrame {
    let (w, h) = (PATTERN_W as usize, PATTERN_H as usize);
    let mut rgba = vec![255u8; w * h * 4];
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let i = (y * w + x) * 4;
            rgba[i] = (30.0 + 40.0 * fx) as u8;
            rgba[i + 1] = (34.0 + 30.0 * fy) as u8;
            rgba[i + 2] = (60.0 + 80.0 * (1.0 - fy)) as u8;
        }
    }
    let mut card = |cx: f32, cy: f32, cw: usize, ch: usize, col: [u8; 3]| {
        let x0 = ((cx * w as f32) as usize).min(w - cw);
        let y0 = ((cy * h as f32) as usize).min(h - ch);
        for y in y0..y0 + ch {
            for x in x0..x0 + cw {
                let i = (y * w + x) * 4;
                rgba[i..i + 3].copy_from_slice(&col);
            }
        }
    };
    card(0.06, 0.08, 360, 220, [0x5B, 0x7C, 0xFF]);
    card(0.40 + 0.3 * (t * 0.7).sin(), 0.45, 280, 180, [0x34, 0xD3, 0x99]);
    card(0.70, 0.10 + 0.25 * (t * 0.5).cos().abs(), 240, 150, [0xF5, 0xB0, 0x4C]);
    card(0.10 + 0.15 * (t * 1.1).cos().abs(), 0.70, 420, 120, [0xE0, 0x5C, 0x9A]);
    RawFrame { width: PATTERN_W, height: PATTERN_H, rgba }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn start_recorder(monitor: &Monitor, fps: u32) -> anyhow::Result<(xcap::VideoRecorder, xcap::FrameReceiver, bool)> {
    let opts = xcap::VideoRecorderOptions::default()
        .fps(fps)
        .captures_cursor(true)
        .excludes_own_windows(true)
        .channel_capacity(1);
    let (recorder, rx) = monitor.video_recorder_with_options(opts)?;
    recorder.start()?;
    // ScreenCaptureKit paints the cursor; DXGI does not.
    Ok((recorder, rx, cfg!(target_os = "macos")))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn start_recorder(_monitor: &Monitor, _fps: u32) -> anyhow::Result<(xcap::VideoRecorder, xcap::FrameReceiver, bool)> {
    // The Linux recorder needs a PipeWire portal session; screenshots are
    // more reliable across X11 and Wayland desktops.
    anyhow::bail!("not used on this platform")
}

mod cursor {
    #[cfg(windows)]
    pub fn position() -> Option<(i32, i32)> {
        use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: GetCursorPos writes into the POINT we pass.
        let ok = unsafe { GetCursorPos(&mut p) };
        (ok != 0).then_some((p.x, p.y))
    }

    #[cfg(not(windows))]
    pub fn position() -> Option<(i32, i32)> {
        None
    }
}
