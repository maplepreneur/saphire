//! Saphire relay: Opal C1 sensor → v4l2loopback virtual camera.
//!
//! Single process that owns the whole data path:
//!   1. one-mmap-buffer NV12 capture from the physical camera (the Opal's 4K
//!      mode stalls when clients request two or more buffers),
//!   2. zoom/pan crop + bilinear scale,
//!   3. YUYV frames written straight to /dev/video10 with plain `write()`.
//!
//! The previous design piped raw NV12 into a `gst-launch` chain whose
//! `v4l2sink` could wedge without erroring: the pipeline stayed "PLAYING",
//! a leaky queue discarded every frame, and the virtual camera never became
//! capture-ready — Meet/OBS saw a dead device. Owning the loopback write in
//! this process makes failures loud: any stall or write error exits non-zero
//! so the service wrapper can USB-reset the camera and restart.

use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::fd::{AsFd, AsRawFd};
use std::process::ExitCode;
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::Parser;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");

/// The sensor only delivers every mode at 30 fps.
const SENSOR_FPS: u32 = 30;
/// Give up if the camera delivers nothing for this long; the service wrapper
/// then USB-resets it. Frames normally arrive every 33 ms.
const FRAME_TIMEOUT_MS: u16 = 5000;

#[derive(Parser, Debug)]
#[command(
    name = "saphire-capture",
    about = "Relay the Opal C1 sensor to the Saphire virtual camera"
)]
struct Args {
    /// Physical camera device (e.g. /dev/video2)
    src: String,
    /// v4l2loopback device to feed
    #[arg(long, default_value = "/dev/video10")]
    dst: String,
    /// Sensor capture width (the Opal is captured at 4K for digital framing)
    #[arg(long, default_value_t = 3840)]
    src_width: u32,
    /// Sensor capture height
    #[arg(long, default_value_t = 2160)]
    src_height: u32,
    /// Virtual camera output width
    #[arg(long, default_value_t = 1920)]
    out_width: u32,
    /// Virtual camera output height
    #[arg(long, default_value_t = 1080)]
    out_height: u32,
    /// Output frame rate (30, 15, or 10 — the sensor always runs at 30)
    #[arg(long, default_value_t = 30)]
    fps: u32,
    /// Digital zoom percent (100–400) inside the sensor frame
    #[arg(long, default_value_t = 100)]
    zoom: i32,
    /// Horizontal pan −100…100
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    pan_x: i32,
    /// Vertical pan −100…100
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    pan_y: i32,
}

fn log(msg: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    eprintln!("[saphire-capture t={secs}] {msg}");
}

// ───────────────────────── V4L2 ABI ─────────────────────────

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixel_format: u32,
    field: u32,
    bytes_per_line: u32,
    size_image: u32,
    colorspace: u32,
    private: u32,
    flags: u32,
    ycbcr_encoding: u32,
    quantization: u32,
    transfer_function: u32,
}

#[repr(C, align(8))]
#[derive(Clone, Copy)]
union V4l2FormatData {
    pix: V4l2PixFormat,
    raw: [u8; 200],
}

impl Default for V4l2FormatData {
    fn default() -> Self {
        Self { raw: [0; 200] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Format {
    buffer_type: u32,
    data: V4l2FormatData,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2RequestBuffers {
    count: u32,
    buffer_type: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Timecode {
    kind: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    user_bits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2BufferMemory {
    offset: u32,
    user_pointer: libc::c_ulong,
    planes: *mut libc::c_void,
    fd: i32,
}

impl Default for V4l2BufferMemory {
    fn default() -> Self {
        Self { user_pointer: 0 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Buffer {
    index: u32,
    buffer_type: u32,
    bytes_used: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    location: V4l2BufferMemory,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

nix::ioctl_readwrite!(set_format, b'V', 5, V4l2Format);
nix::ioctl_readwrite!(request_buffers, b'V', 8, V4l2RequestBuffers);
nix::ioctl_readwrite!(query_buffer, b'V', 9, V4l2Buffer);
nix::ioctl_readwrite!(queue_buffer, b'V', 15, V4l2Buffer);
nix::ioctl_readwrite!(dequeue_buffer, b'V', 17, V4l2Buffer);
nix::ioctl_write_ptr!(stream_on, b'V', 18, u32);
nix::ioctl_write_ptr!(stream_off, b'V', 19, u32);

struct MappedBuffer {
    pointer: *mut libc::c_void,
    length: usize,
}

impl Drop for MappedBuffer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.pointer, self.length);
        }
    }
}

// ─────────────────────── framing math ───────────────────────

/// Crop window (left, top, width, height) in sensor pixels.
/// Mirrors the historical helper math so saved zoom/pan values keep meaning:
/// zoom shrinks the window, the window keeps the output aspect ratio, pan
/// moves it inside the slack.
fn crop_window(
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
    zoom: i32,
    pan_x: i32,
    pan_y: i32,
) -> (f64, f64, f64, f64) {
    let sw = src_w as f64;
    let sh = src_h as f64;
    let z = (zoom as f64 / 100.0).clamp(1.0, 4.0);
    let mut cw = sw / z;
    let mut ch = sh / z;
    let out_ar = (out_w.max(1) as f64) / (out_h.max(1) as f64);
    if cw / ch > out_ar {
        cw = ch * out_ar;
    } else {
        ch = cw / out_ar;
    }
    cw = cw.min(sw);
    ch = ch.min(sh);
    let max_left = (sw - cw).max(0.0);
    let max_top = (sh - ch).max(0.0);
    let pnx = (pan_x as f64 / 100.0).clamp(-1.0, 1.0);
    let pny = (pan_y as f64 / 100.0).clamp(-1.0, 1.0);
    let left = (max_left / 2.0 + pnx * (max_left / 2.0)).clamp(0.0, max_left);
    let top = (max_top / 2.0 + pny * (max_top / 2.0)).clamp(0.0, max_top);
    (left, top, cw, ch)
}

/// Fixed-point (16.16) source coordinates for each output column/row,
/// center-aligned for bilinear sampling.
fn build_axis_map(crop_start: f64, crop_len: f64, out_len: u32, src_len: u32) -> Vec<u32> {
    let max_coord = (src_len.saturating_sub(1)) as f64;
    (0..out_len)
        .map(|i| {
            let pos = crop_start + (i as f64 + 0.5) * crop_len / out_len as f64 - 0.5;
            let pos = pos.clamp(0.0, max_coord);
            (pos * 65536.0) as u32
        })
        .collect()
}

struct Scaler {
    src_w: usize,
    src_h: usize,
    out_w: usize,
    out_h: usize,
    /// 16.16 fixed-point source x for each output x.
    col_map: Vec<u32>,
    /// 16.16 fixed-point source y for each output y.
    row_map: Vec<u32>,
}

impl Scaler {
    fn new(args: &Args) -> Self {
        let (left, top, cw, ch) = crop_window(
            args.src_width,
            args.src_height,
            args.out_width,
            args.out_height,
            args.zoom,
            args.pan_x,
            args.pan_y,
        );
        Self {
            src_w: args.src_width as usize,
            src_h: args.src_height as usize,
            out_w: args.out_width as usize,
            out_h: args.out_height as usize,
            col_map: build_axis_map(left, cw, args.out_width, args.src_width),
            row_map: build_axis_map(top, ch, args.out_height, args.src_height),
        }
    }

    /// NV12 (Y plane + interleaved half-res UV plane) → packed YUYV.
    /// Bilinear on luma, nearest on chroma.
    fn convert(&self, nv12: &[u8], out: &mut [u8]) {
        let y_plane = &nv12[..self.src_w * self.src_h];
        let uv_plane = &nv12[self.src_w * self.src_h..];
        let uv_stride = self.src_w; // interleaved CbCr, half vertical res

        for oy in 0..self.out_h {
            let fy = self.row_map[oy];
            let sy = (fy >> 16) as usize;
            let wy = (fy & 0xffff) as u32;
            let sy1 = (sy + 1).min(self.src_h - 1);
            let row0 = &y_plane[sy * self.src_w..sy * self.src_w + self.src_w];
            let row1 = &y_plane[sy1 * self.src_w..sy1 * self.src_w + self.src_w];
            let uv_row = &uv_plane[(sy / 2) * uv_stride..(sy / 2) * uv_stride + uv_stride];
            let out_row = &mut out[oy * self.out_w * 2..(oy + 1) * self.out_w * 2];

            for ox2 in 0..self.out_w / 2 {
                let (y0, sx0) = sample_luma(row0, row1, self.col_map[ox2 * 2], wy, self.src_w);
                let (y1, _) = sample_luma(row0, row1, self.col_map[ox2 * 2 + 1], wy, self.src_w);
                let uv_x = (sx0 / 2) * 2;
                let u = uv_row[uv_x.min(uv_stride - 2)];
                let v = uv_row[(uv_x + 1).min(uv_stride - 1)];
                let o = ox2 * 4;
                out_row[o] = y0;
                out_row[o + 1] = u;
                out_row[o + 2] = y1;
                out_row[o + 3] = v;
            }
        }
    }
}

#[inline]
fn sample_luma(row0: &[u8], row1: &[u8], fx: u32, wy: u32, src_w: usize) -> (u8, usize) {
    let sx = (fx >> 16) as usize;
    let wx = fx & 0xffff;
    let sx1 = (sx + 1).min(src_w - 1);
    let iwx = 65536 - wx;
    let iwy = 65536 - wy;
    let top = row0[sx] as u32 * iwx + row0[sx1] as u32 * wx;
    let bot = row1[sx] as u32 * iwx + row1[sx1] as u32 * wx;
    // Two 16.16 lerps → renormalize (shift 16 each stage)
    let val = ((top >> 16) * iwy + (bot >> 16) * wy) >> 16;
    (val.min(255) as u8, sx)
}

// ─────────────────────── device setup ───────────────────────

fn open_capture(args: &Args) -> Result<(File, MappedBuffer, V4l2Buffer)> {
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&args.src)
        .with_context(|| format!("open {}", args.src))?;
    let fd = device.as_raw_fd();

    let mut format = V4l2Format {
        buffer_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
        data: V4l2FormatData {
            pix: V4l2PixFormat {
                width: args.src_width,
                height: args.src_height,
                pixel_format: V4L2_PIX_FMT_NV12,
                field: V4L2_FIELD_NONE,
                ..V4l2PixFormat::default()
            },
        },
    };
    unsafe {
        set_format(fd, &mut format).context("set NV12 capture format")?;
    }
    let applied = unsafe { format.data.pix };
    if applied.width != args.src_width
        || applied.height != args.src_height
        || applied.pixel_format != V4L2_PIX_FMT_NV12
    {
        bail!(
            "camera rejected {}x{} NV12 (got {}x{}, fourcc={:#x})",
            args.src_width,
            args.src_height,
            applied.width,
            applied.height,
            applied.pixel_format
        );
    }

    let mut request = V4l2RequestBuffers {
        count: 1,
        buffer_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
        memory: V4L2_MEMORY_MMAP,
        ..V4l2RequestBuffers::default()
    };
    unsafe {
        request_buffers(fd, &mut request).context("request one mmap buffer")?;
    }
    if request.count != 1 {
        bail!("camera allocated {} buffers instead of one", request.count);
    }

    let mut buffer = V4l2Buffer {
        index: 0,
        buffer_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
        memory: V4L2_MEMORY_MMAP,
        ..V4l2Buffer::default()
    };
    unsafe {
        query_buffer(fd, &mut buffer).context("query mmap buffer")?;
    }
    let map = unsafe {
        libc::mmap(
            ptr::null_mut(),
            buffer.length as usize,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            buffer.location.offset as libc::off_t,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(io::Error::last_os_error()).context("mmap camera buffer");
    }
    let mapped = MappedBuffer {
        pointer: map,
        length: buffer.length as usize,
    };

    unsafe {
        queue_buffer(fd, &mut buffer).context("queue initial camera buffer")?;
        stream_on(fd, &V4L2_BUF_TYPE_VIDEO_CAPTURE).context("start camera stream")?;
    }
    Ok((device, mapped, buffer))
}

fn open_output(args: &Args) -> Result<File> {
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&args.dst)
        .with_context(|| format!("open {}", args.dst))?;
    let fd = device.as_raw_fd();

    let mut format = V4l2Format {
        buffer_type: V4L2_BUF_TYPE_VIDEO_OUTPUT,
        data: V4l2FormatData {
            pix: V4l2PixFormat {
                width: args.out_width,
                height: args.out_height,
                pixel_format: V4L2_PIX_FMT_YUYV,
                field: V4L2_FIELD_NONE,
                bytes_per_line: args.out_width * 2,
                size_image: args.out_width * args.out_height * 2,
                ..V4l2PixFormat::default()
            },
        },
    };
    unsafe {
        set_format(fd, &mut format)
            .with_context(|| format!("set YUYV output format on {}", args.dst))?;
    }
    let applied = unsafe { format.data.pix };
    if applied.width != args.out_width
        || applied.height != args.out_height
        || applied.pixel_format != V4L2_PIX_FMT_YUYV
    {
        bail!(
            "loopback rejected {}x{} YUYV (got {}x{}, fourcc={:#x})",
            args.out_width,
            args.out_height,
            applied.width,
            applied.height,
            applied.pixel_format
        );
    }
    Ok(device)
}

fn write_full_frame(fd: i32, frame: &[u8]) -> Result<()> {
    let written = unsafe { libc::write(fd, frame.as_ptr().cast(), frame.len()) };
    if written < 0 {
        return Err(io::Error::last_os_error()).context("write frame to loopback");
    }
    if written as usize != frame.len() {
        bail!(
            "loopback accepted {written} of {} bytes — format mismatch",
            frame.len()
        );
    }
    Ok(())
}

/// How many sensor frames to skip between output frames (30 fps sensor).
fn frame_step(fps: u32) -> u32 {
    (SENSOR_FPS / fps.clamp(1, SENSOR_FPS)).max(1)
}

fn run(args: &Args) -> Result<()> {
    if mem::size_of::<V4l2Format>() != 208
        || mem::size_of::<V4l2RequestBuffers>() != 20
        || mem::size_of::<V4l2Buffer>() != 88
    {
        bail!("unsupported V4L2 ABI layout on this architecture");
    }
    if args.out_width % 2 != 0 || args.out_width == 0 || args.out_height == 0 {
        bail!("output size must be even and non-zero");
    }

    let scaler = Scaler::new(args);
    let step = frame_step(args.fps);

    let (camera, mapped, mut buffer) = open_capture(args)?;
    let out_dev = open_output(args)?;
    let cam_fd = camera.as_raw_fd();
    let out_fd = out_dev.as_raw_fd();

    log(&format!(
        "relaying {} {}x{} NV12 → {} {}x{} YUYV @{} (zoom={}% pan={},{})",
        args.src,
        args.src_width,
        args.src_height,
        args.dst,
        args.out_width,
        args.out_height,
        args.fps,
        args.zoom,
        args.pan_x,
        args.pan_y
    ));

    let frame_len = (args.src_width * args.src_height * 3 / 2) as usize;
    let mut out = vec![0u8; (args.out_width * args.out_height * 2) as usize];
    let mut seq: u64 = 0;
    let mut delivered: u64 = 0;

    loop {
        let mut fds = [PollFd::new(camera.as_fd(), PollFlags::POLLIN)];
        let n = poll(&mut fds, PollTimeout::from(FRAME_TIMEOUT_MS)).context("poll camera")?;
        if n == 0 {
            bail!("camera delivered no frame for {FRAME_TIMEOUT_MS} ms — stalled");
        }

        buffer.buffer_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buffer.memory = V4L2_MEMORY_MMAP;
        unsafe {
            dequeue_buffer(cam_fd, &mut buffer).context("dequeue camera frame")?;
        }
        let used = buffer.bytes_used as usize;
        let emit = seq % step as u64 == 0;
        if emit {
            if used < frame_len {
                // Partial frame: requeue and skip; persistent shortfalls will
                // show up as the loopback stalling and get us restarted.
                log(&format!("short frame: {used} of {frame_len} bytes"));
            } else {
                let frame =
                    unsafe { std::slice::from_raw_parts(mapped.pointer.cast::<u8>(), frame_len) };
                scaler.convert(frame, &mut out);
            }
        }
        unsafe {
            queue_buffer(cam_fd, &mut buffer).context("requeue camera buffer")?;
        }
        if emit && used >= frame_len {
            write_full_frame(out_fd, &out)?;
            delivered += 1;
            if delivered == 1 {
                log("first frame delivered to virtual camera");
            }
        }
        seq += 1;
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log(&format!("error: {err:#}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build_axis_map, crop_window, frame_step, Args, Scaler};

    fn args(zoom: i32, pan_x: i32, pan_y: i32) -> Args {
        Args {
            src: "/dev/null".into(),
            dst: "/dev/null".into(),
            src_width: 3840,
            src_height: 2160,
            out_width: 1920,
            out_height: 1080,
            fps: 30,
            zoom,
            pan_x,
            pan_y,
        }
    }

    #[test]
    fn full_frame_at_default_framing() {
        let (l, t, w, h) = crop_window(3840, 2160, 1920, 1080, 100, 0, 0);
        assert_eq!((l, t, w, h), (0.0, 0.0, 3840.0, 2160.0));
    }

    #[test]
    fn zoom_halves_the_window_and_pan_moves_it() {
        let (l, t, w, h) = crop_window(3840, 2160, 1920, 1080, 200, 0, 0);
        assert_eq!((w, h), (1920.0, 1080.0));
        assert_eq!((l, t), (960.0, 540.0));

        let (l, t, ..) = crop_window(3840, 2160, 1920, 1080, 200, -100, -100);
        assert_eq!((l, t), (0.0, 0.0));

        let (l, t, ..) = crop_window(3840, 2160, 1920, 1080, 200, 100, 100);
        assert_eq!((l, t), (1920.0, 1080.0));
    }

    #[test]
    fn crop_keeps_output_aspect_ratio_for_wide_output() {
        let (_, _, w, h) = crop_window(3840, 2160, 1280, 720, 150, 0, 0);
        assert!((w / h - 1280.0 / 720.0).abs() < 1e-9);
    }

    #[test]
    fn axis_map_is_monotonic_and_in_bounds() {
        let map = build_axis_map(0.0, 3840.0, 1920, 3840);
        assert_eq!(map.len(), 1920);
        for pair in map.windows(2) {
            assert!(pair[0] < pair[1]);
        }
        assert!((*map.last().unwrap() >> 16) < 3840);
    }

    #[test]
    fn converts_uniform_nv12_to_uniform_yuyv() {
        let a = args(100, 0, 0);
        let scaler = Scaler::new(&a);
        let mut nv12 = vec![0u8; 3840 * 2160 * 3 / 2];
        nv12[..3840 * 2160].fill(120); // Y
        let uv = &mut nv12[3840 * 2160..];
        for pair in uv.chunks_exact_mut(2) {
            pair[0] = 90; // Cb
            pair[1] = 200; // Cr
        }
        let mut out = vec![0u8; 1920 * 1080 * 2];
        scaler.convert(&nv12, &mut out);
        for px in out.chunks_exact(4) {
            assert_eq!(px, [120, 90, 120, 200]);
        }
    }

    #[test]
    fn fps_steps_match_supported_rates() {
        assert_eq!(frame_step(30), 1);
        assert_eq!(frame_step(15), 2);
        assert_eq!(frame_step(10), 3);
    }
}
