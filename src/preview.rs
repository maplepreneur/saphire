//! Live preview of the Saphire virtual camera with client-side zoom/pan crop.
//!
//! Captures RGB frames from `/dev/video10` (current relay output) and optionally
//! crops them to match the framing sliders relative to the last-applied framing.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Shared framing knobs (updated from the UI thread).
#[derive(Clone)]
pub struct FramingShared {
    pub zoom: Arc<AtomicI32>,
    pub pan_x: Arc<AtomicI32>,
    pub pan_y: Arc<AtomicI32>,
    /// Last framing actually applied to the relay (sensor-relative base of video10).
    pub applied_zoom: Arc<AtomicI32>,
    pub applied_pan_x: Arc<AtomicI32>,
    pub applied_pan_y: Arc<AtomicI32>,
    pub out_w: Arc<AtomicI32>,
    pub out_h: Arc<AtomicI32>,
}

impl FramingShared {
    pub fn new(zoom: i32, pan_x: i32, pan_y: i32, out_w: u32, out_h: u32) -> Self {
        Self {
            zoom: Arc::new(AtomicI32::new(zoom)),
            pan_x: Arc::new(AtomicI32::new(pan_x)),
            pan_y: Arc::new(AtomicI32::new(pan_y)),
            applied_zoom: Arc::new(AtomicI32::new(zoom)),
            applied_pan_x: Arc::new(AtomicI32::new(pan_x)),
            applied_pan_y: Arc::new(AtomicI32::new(pan_y)),
            out_w: Arc::new(AtomicI32::new(out_w as i32)),
            out_h: Arc::new(AtomicI32::new(out_h as i32)),
        }
    }

    pub fn set_target(&self, zoom: i32, pan_x: i32, pan_y: i32) {
        self.zoom.store(zoom, Ordering::Relaxed);
        self.pan_x.store(pan_x, Ordering::Relaxed);
        self.pan_y.store(pan_y, Ordering::Relaxed);
    }

    pub fn set_applied(&self, zoom: i32, pan_x: i32, pan_y: i32) {
        self.applied_zoom.store(zoom, Ordering::Relaxed);
        self.applied_pan_x.store(pan_x, Ordering::Relaxed);
        self.applied_pan_y.store(pan_y, Ordering::Relaxed);
        self.set_target(zoom, pan_x, pan_y);
    }

    pub fn set_output(&self, w: u32, h: u32) {
        self.out_w.store(w as i32, Ordering::Relaxed);
        self.out_h.store(h as i32, Ordering::Relaxed);
    }
}

pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

pub struct PreviewWorker {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    /// Start capturing from `device` (usually `/dev/video10`).
    /// Frames are sent on `tx` (~10–15 fps when the relay is up).
    pub fn start(
        device: String,
        framing: FramingShared,
        tx: std::sync::mpsc::SyncSender<PreviewFrame>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("saphire-preview".into())
            .spawn(move || capture_loop(device, framing, tx, stop_t))
            .ok();
        Self { stop, join }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

const PREVIEW_W: u32 = 640;
const PREVIEW_H: u32 = 360;
const SRC_W: f64 = 3840.0;
const SRC_H: f64 = 2160.0;
/// When the relay is down, v4l2src blocks forever waiting for a frame. That
/// leaves gst-launch holding /dev/video10 open, which can lock the loopback
/// to a wrong format (e.g. 640x480 BGR4) once keep_format is enabled.
const PREVIEW_CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

/// Sensor crop window (left, top, width, height) in 4K pixel space — matches helper.
fn sensor_window(
    zoom: i32,
    pan_x: i32,
    pan_y: i32,
    out_w: i32,
    out_h: i32,
) -> (f64, f64, f64, f64) {
    let z = (zoom as f64 / 100.0).clamp(1.0, 4.0);
    let mut cw = SRC_W / z;
    let mut ch = SRC_H / z;
    let out_ar = (out_w.max(1) as f64) / (out_h.max(1) as f64);
    if cw / ch > out_ar {
        cw = ch * out_ar;
    } else {
        ch = cw / out_ar;
    }
    cw = cw.min(SRC_W);
    ch = ch.min(SRC_H);
    let max_left = (SRC_W - cw).max(0.0);
    let max_top = (SRC_H - ch).max(0.0);
    let pnx = (pan_x as f64 / 100.0).clamp(-1.0, 1.0);
    let pny = (pan_y as f64 / 100.0).clamp(-1.0, 1.0);
    let left = (max_left / 2.0 + pnx * (max_left / 2.0)).clamp(0.0, max_left);
    let top = (max_top / 2.0 + pny * (max_top / 2.0)).clamp(0.0, max_top);
    (left, top, cw, ch)
}

/// Map target framing into a pixel crop of a frame that already shows `applied` framing.
/// Returns (x, y, w, h) in frame pixel coordinates, or full frame if target is wider.
fn relative_crop(
    fw: u32,
    fh: u32,
    applied: (i32, i32, i32),
    target: (i32, i32, i32),
    out_w: i32,
    out_h: i32,
) -> (u32, u32, u32, u32) {
    let (al, at, aw, ah) = sensor_window(applied.0, applied.1, applied.2, out_w, out_h);
    let (tl, tt, tw, th) = sensor_window(target.0, target.1, target.2, out_w, out_h);

    // Target is a zoom-out vs applied — can't invent pixels; show full frame.
    if tw > aw * 1.02 || th > ah * 1.02 {
        return (0, 0, fw, fh);
    }

    let mut nx = (tl - al) / aw;
    let mut ny = (tt - at) / ah;
    let mut nw = tw / aw;
    let mut nh = th / ah;

    // Clamp to frame
    if nx < 0.0 {
        nw += nx;
        nx = 0.0;
    }
    if ny < 0.0 {
        nh += ny;
        ny = 0.0;
    }
    if nx + nw > 1.0 {
        nw = 1.0 - nx;
    }
    if ny + nh > 1.0 {
        nh = 1.0 - ny;
    }
    if nw <= 0.02 || nh <= 0.02 {
        return (0, 0, fw, fh);
    }

    let x = (nx * fw as f64).round().max(0.0) as u32;
    let y = (ny * fh as f64).round().max(0.0) as u32;
    let w = (nw * fw as f64).round().max(1.0) as u32;
    let h = (nh * fh as f64).round().max(1.0) as u32;
    let w = w.min(fw.saturating_sub(x).max(1));
    let h = h.min(fh.saturating_sub(y).max(1));
    (x, y, w, h)
}

fn crop_rgb(rgb: &[u8], fw: u32, fh: u32, x: u32, y: u32, w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    if x == 0 && y == 0 && w == fw && h == fh {
        return (fw, fh, rgb.to_vec());
    }
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for row in 0..h {
        let src_row = ((y + row) * fw + x) as usize * 3;
        let end = src_row + w as usize * 3;
        if end <= rgb.len() {
            out.extend_from_slice(&rgb[src_row..end]);
        }
    }
    // Scale cropped region back to preview size for stable widget aspect
    // Simple nearest-neighbor upscale/downscale to PREVIEW_W x PREVIEW_H
    scale_rgb_nn(&out, w, h, PREVIEW_W, PREVIEW_H)
}

fn scale_rgb_nn(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> (u32, u32, Vec<u8>) {
    if sw == 0 || sh == 0 || src.len() < (sw * sh * 3) as usize {
        return (dw, dh, vec![0; (dw * dh * 3) as usize]);
    }
    if sw == dw && sh == dh {
        return (dw, dh, src.to_vec());
    }
    let mut out = vec![0u8; (dw * dh * 3) as usize];
    for y in 0..dh {
        let sy = y * sh / dh;
        for x in 0..dw {
            let sx = x * sw / dw;
            let si = ((sy * sw + sx) * 3) as usize;
            let di = ((y * dw + x) * 3) as usize;
            out[di] = src[si];
            out[di + 1] = src[si + 1];
            out[di + 2] = src[si + 2];
        }
    }
    (dw, dh, out)
}

fn capture_loop(
    device: String,
    framing: FramingShared,
    tx: std::sync::mpsc::SyncSender<PreviewFrame>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        if !std::path::Path::new(&device).exists() {
            thread::sleep(Duration::from_millis(500));
            continue;
        }

        // One-shot RGB frame via GStreamer (no extra Rust GStreamer deps).
        // Hard-timeout the pipeline: a stuck v4l2src must not hold video10 open.
        let mut child = match Command::new("gst-launch-1.0")
            .args([
                "-q",
                "v4l2src",
                &format!("device={device}"),
                "num-buffers=1",
                "!",
                "videoconvert",
                "!",
                "videoscale",
                "!",
                &format!("video/x-raw,format=RGB,width={PREVIEW_W},height={PREVIEW_H}"),
                "!",
                "fdsink",
                "fd=1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                thread::sleep(Duration::from_millis(800));
                continue;
            }
        };

        let stdout = child.stdout.take();
        let reader = thread::spawn(move || {
            let mut rgb = Vec::new();
            if let Some(mut out) = stdout {
                let _ = out.read_to_end(&mut rgb);
            }
            rgb
        });

        let deadline = Instant::now() + PREVIEW_CAPTURE_TIMEOUT;
        loop {
            if stop.load(Ordering::SeqCst) || Instant::now() >= deadline {
                let _ = child.kill();
                break;
            }
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => thread::sleep(Duration::from_millis(40)),
                Err(_) => break,
            }
        }
        let _ = child.wait();
        let rgb = reader.join().unwrap_or_default();

        let need = (PREVIEW_W * PREVIEW_H * 3) as usize;
        if rgb.len() < need {
            thread::sleep(Duration::from_millis(300));
            continue;
        }
        let mut rgb = rgb;
        rgb.truncate(need);

        let target = (
            framing.zoom.load(Ordering::Relaxed),
            framing.pan_x.load(Ordering::Relaxed),
            framing.pan_y.load(Ordering::Relaxed),
        );
        let applied = (
            framing.applied_zoom.load(Ordering::Relaxed),
            framing.applied_pan_x.load(Ordering::Relaxed),
            framing.applied_pan_y.load(Ordering::Relaxed),
        );
        let out_w = framing.out_w.load(Ordering::Relaxed);
        let out_h = framing.out_h.load(Ordering::Relaxed);

        let (x, y, w, h) = relative_crop(PREVIEW_W, PREVIEW_H, applied, target, out_w, out_h);
        let (fw, fh, cropped) = crop_rgb(&rgb, PREVIEW_W, PREVIEW_H, x, y, w, h);

        let frame = PreviewFrame {
            width: fw,
            height: fh,
            rgb: cropped,
        };
        // Drop frame if UI is busy (channel full)
        if tx.try_send(frame).is_err() {
            // UI not consuming — wait a bit
            thread::sleep(Duration::from_millis(100));
        } else {
            thread::sleep(Duration::from_millis(80));
        }
    }
}
