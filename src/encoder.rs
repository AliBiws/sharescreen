//! Presenting: capture -> downscale -> diff tiles -> parallel JPEG -> outbox.
//!
//! The encoder writes changed tiles into the connection's `Outbox` scene;
//! the connection's writer uploads the newest tiles to the host.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use rayon::prelude::*;

use crate::{
    capture::{Capturer, RawFrame},
    protocol::Cursor,
    scene::{Outbox, Rect, tile_rects},
};

#[derive(Clone, Debug)]
pub struct EncoderConfig {
    pub monitor_index: usize,
    pub fps: u32,
    pub quality: u8,
    /// Downscale so the frame height is at most this (None: native).
    pub max_height: Option<u32>,
}

#[derive(Default, Clone)]
pub struct EncoderStats {
    pub fps: f32,
    pub encode_ms: f32,
    pub width: u32,
    pub height: u32,
    pub error: Option<String>,
}

pub struct ScreenEncoder {
    stop: Arc<AtomicBool>,
    pub stats: Arc<Mutex<EncoderStats>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ScreenEncoder {
    /// Starts capturing. Returns an error right away if the screen cannot be
    /// captured (for example, no Screen Recording permission on macOS).
    pub fn start(
        cfg: EncoderConfig,
        outbox: Arc<Outbox>,
        on_change: impl Fn() + Send + 'static,
    ) -> anyhow::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(EncoderStats::default()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (stop2, stats2) = (stop.clone(), stats.clone());
        // The capturer is created on its own thread: macOS capture handles
        // are not Send.
        let thread = thread::Builder::new().name("encoder".into()).spawn(move || {
            let capturer = match Capturer::new(cfg.monitor_index, cfg.fps) {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    c
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("{e:#}")));
                    return;
                }
            };
            if let Err(e) = encode_loop(capturer, &cfg, &stop2, &stats2, &outbox, &on_change) {
                stats2.lock().error = Some(format!("{e:#}"));
            }
            let mut st = outbox.state.lock();
            st.scene.clear();
            drop(st);
            outbox.wake.notify_all();
            on_change();
        })?;
        let mut me = Self { stop, stats, thread: Some(thread) };
        match ready_rx.recv_timeout(Duration::from_secs(20)) {
            Ok(Ok(())) => Ok(me),
            Ok(Err(e)) => {
                me.halt();
                anyhow::bail!(e)
            }
            Err(_) => {
                me.halt();
                anyhow::bail!("screen capture did not start in time")
            }
        }
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ScreenEncoder {
    fn drop(&mut self) {
        self.halt();
    }
}

fn encode_loop(
    mut cap: Capturer,
    cfg: &EncoderConfig,
    stop: &AtomicBool,
    stats: &Mutex<EncoderStats>,
    outbox: &Outbox,
    on_change: &dyn Fn(),
) -> anyhow::Result<()> {
    let mut resizer = fast_image_resize::Resizer::new();
    let mut scaled: Vec<u8> = Vec::new();
    // Last frame that was encoded, for change detection.
    let mut sent: Vec<u8> = Vec::new();
    let (mut sent_w, mut sent_h) = (0u32, 0u32);
    let mut src_size = (0u32, 0u32);

    let mut frames = 0u32;
    let mut enc_total = 0.0f32;
    let mut window_start = Instant::now();
    let poll = if cap.cursor_in_image { Duration::from_millis(50) } else { Duration::from_millis(8) };

    while !stop.load(Ordering::Relaxed) {
        let frame = cap.next_frame(poll)?;

        // Cursor-only update (Windows / Linux): cheap, no image data.
        if frame.is_none() && !cap.cursor_in_image && sent_w > 0 {
            let cursor = cursor_for(&cap, src_size, (sent_w, sent_h));
            let mut st = outbox.state.lock();
            if st.scene.is_live() && st.scene.cursor != cursor {
                st.scene.cursor = cursor;
                st.scene.seq += 1;
                drop(st);
                outbox.wake.notify_all();
            }
        }
        let Some(frame) = frame else { continue };

        let t0 = Instant::now();
        let (w, h, pixels): (u32, u32, &[u8]) = match cfg.max_height {
            Some(max_h) if frame.height > max_h => {
                let nh = max_h & !1;
                let nw = ((frame.width as u64 * nh as u64 / frame.height as u64) as u32) & !1;
                downscale(&mut resizer, &frame, nw, nh, &mut scaled)?;
                (nw, nh, &scaled)
            }
            _ => (frame.width, frame.height, &frame.rgba),
        };
        src_size = (frame.width, frame.height);

        let resized = w != sent_w || h != sent_h;
        if resized {
            sent.clear();
            sent.resize((w * h * 4) as usize, 0);
            sent_w = w;
            sent_h = h;
        }

        let rects = tile_rects(w, h);
        let changed: Vec<usize> = rects
            .par_iter()
            .enumerate()
            .filter(|(_, r)| resized || tile_differs(pixels, &sent, w, **r))
            .map(|(i, _)| i)
            .collect();

        if !changed.is_empty() {
            let encoded: Vec<(usize, Vec<u8>)> =
                changed.par_iter().map(|&i| (i, encode_tile(pixels, w, rects[i], cfg.quality))).collect();
            for &i in &changed {
                copy_tile(pixels, &mut sent, w, rects[i]);
            }
            let cursor = cursor_for(&cap, src_size, (w, h));
            let mut st = outbox.state.lock();
            let scene = &mut st.scene;
            if resized || !scene.is_live() || scene.width as u32 != w || scene.height as u32 != h {
                scene.reset(w, h);
            }
            scene.seq += 1;
            let seq = scene.seq;
            for (i, jpeg) in encoded {
                scene.tiles[i].version = seq;
                scene.tiles[i].jpeg = Arc::new(jpeg);
            }
            scene.cursor = cursor;
            drop(st);
            outbox.wake.notify_all();
            frames += 1;
            enc_total += t0.elapsed().as_secs_f32() * 1000.0;
        }

        let el = window_start.elapsed().as_secs_f32();
        if el >= 1.0 {
            {
                let mut s = stats.lock();
                s.fps = frames as f32 / el;
                s.encode_ms = if frames > 0 { enc_total / frames as f32 } else { 0.0 };
                s.width = w;
                s.height = h;
            }
            frames = 0;
            enc_total = 0.0;
            window_start = Instant::now();
            on_change();
        }
    }
    Ok(())
}

/// Cursor in frame pixels, for backends that do not paint it into the image.
/// `src` is the capture size, `dst` the (possibly downscaled) frame size.
fn cursor_for(cap: &Capturer, src: (u32, u32), dst: (u32, u32)) -> Cursor {
    if cap.cursor_in_image || src.0 == 0 || src.1 == 0 {
        return Cursor::default();
    }
    match cap.cursor_position(src.0, src.1) {
        Some((x, y)) => Cursor {
            visible: true,
            x: (x as i64 * dst.0 as i64 / src.0 as i64) as i32,
            y: (y as i64 * dst.1 as i64 / src.1 as i64) as i32,
        },
        None => Cursor::default(),
    }
}

fn downscale(
    resizer: &mut fast_image_resize::Resizer,
    frame: &RawFrame,
    nw: u32,
    nh: u32,
    out: &mut Vec<u8>,
) -> anyhow::Result<()> {
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, images::Image, images::ImageRef};
    let src = ImageRef::new(frame.width, frame.height, &frame.rgba, PixelType::U8x4)?;
    out.resize((nw * nh * 4) as usize, 0);
    let mut dst = Image::from_slice_u8(nw, nh, out.as_mut_slice(), PixelType::U8x4)?;
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)).use_alpha(false);
    resizer.resize(&src, &mut dst, &opts)?;
    Ok(())
}

fn tile_differs(a: &[u8], b: &[u8], stride_px: u32, (x, y, w, h): Rect) -> bool {
    let stride = stride_px as usize * 4;
    (y..y + h).any(|row| {
        let s = row as usize * stride + x as usize * 4;
        let e = s + w as usize * 4;
        a[s..e] != b[s..e]
    })
}

fn copy_tile(src: &[u8], dst: &mut [u8], stride_px: u32, (x, y, w, h): Rect) {
    let stride = stride_px as usize * 4;
    for row in y..y + h {
        let s = row as usize * stride + x as usize * 4;
        let e = s + w as usize * 4;
        dst[s..e].copy_from_slice(&src[s..e]);
    }
}

fn encode_tile(src: &[u8], stride_px: u32, (x, y, w, h): Rect, quality: u8) -> Vec<u8> {
    let stride = stride_px as usize * 4;
    let mut tile = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let s = row as usize * stride + x as usize * 4;
        tile.extend_from_slice(&src[s..s + w as usize * 4]);
    }
    let mut out = Vec::with_capacity((w * h / 4) as usize);
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality);
    // 4:2:0 for normal quality, full color detail for the top setting
    // (sharper text, especially colored text).
    enc.set_sampling_factor(if quality >= 90 {
        jpeg_encoder::SamplingFactor::R_4_4_4
    } else {
        jpeg_encoder::SamplingFactor::R_4_2_0
    });
    if enc.encode(&tile, w as u16, h as u16, jpeg_encoder::ColorType::Rgba).is_err() {
        out.clear();
    }
    out
}
