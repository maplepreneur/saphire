//! YUYV (OBS Virtual Camera) → NV12 (Saphire Call) for browsers.
//!
//! OBS always writes packed YUYV. Firefox WebRTC crashes in libyuv
//! `YUY2ToUVRow_AVX2` on that path. Chrome/Signal also need exclusive_caps so
//! the OBS node looks like a real capture device.
//!
//! This process reads /dev/video11 (OBS output) and rebroadcasts NV12 to
//! /dev/video12 “Saphire Call” — pick that in Meet / Proton / Signal / Firefox.

use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::fd::{AsFd, AsRawFd};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::Parser;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const FRAME_TIMEOUT_MS: u16 = 2000;
const V4L2LOOPBACK_CID_KEEP_FORMAT: u32 = 0x0098_f900;

#[derive(Parser, Debug)]
#[command(name = "saphire-call-bridge", about = "OBS YUYV → Saphire Call NV12")]
struct Args {
    /// OBS Virtual Camera device (writer = OBS)
    #[arg(long, default_value = "/dev/video11")]
    src: String,
    /// Browser-facing device
    #[arg(long, default_value = "/dev/video12")]
    dst: String,
    #[arg(long, default_value_t = 1920)]
    width: u32,
    #[arg(long, default_value_t = 1080)]
    height: u32,
}

fn log(msg: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    eprintln!("[saphire-call-bridge t={secs}] {msg}");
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
struct V4l2Control {
    id: u32,
    value: i32,
}

nix::ioctl_readwrite!(set_format, b'V', 5, V4l2Format);
nix::ioctl_write_ptr!(stream_on, b'V', 18, u32);
nix::ioctl_readwrite!(s_ctrl, b'V', 28, V4l2Control);

/// YUYV packed → NV12 (Y plane + interleaved UV at half res).
fn yuyv_to_nv12(yuyv: &[u8], w: usize, h: usize, nv12: &mut [u8]) {
    let y_size = w * h;
    let (y_plane, uv_plane) = nv12.split_at_mut(y_size);
    // Luma: every even byte of YUYV
    for row in 0..h {
        let src = &yuyv[row * w * 2..(row + 1) * w * 2];
        let dst = &mut y_plane[row * w..(row + 1) * w];
        for x in 0..w {
            dst[x] = src[x * 2];
        }
    }
    // Chroma: average 2x2 U/V from YUYV pairs
    for row in 0..(h / 2) {
        let src0 = &yuyv[(row * 2) * w * 2..];
        let src1 = &yuyv[(row * 2 + 1) * w * 2..];
        let dst = &mut uv_plane[row * w..(row + 1) * w];
        for x in 0..(w / 2) {
            let i0 = x * 4;
            let u = ((src0[i0 + 1] as u16 + src1[i0 + 1] as u16) / 2) as u8;
            let v = ((src0[i0 + 3] as u16 + src1[i0 + 3] as u16) / 2) as u8;
            dst[x * 2] = u;
            dst[x * 2 + 1] = v;
        }
    }
}

fn set_fmt(fd: i32, buf_type: u32, w: u32, h: u32, fourcc: u32, bpl: u32, size: u32) -> Result<V4l2PixFormat> {
    let mut format = V4l2Format {
        buffer_type: buf_type,
        data: V4l2FormatData {
            pix: V4l2PixFormat {
                width: w,
                height: h,
                pixel_format: fourcc,
                field: V4L2_FIELD_NONE,
                bytes_per_line: bpl,
                size_image: size,
                ..V4l2PixFormat::default()
            },
        },
    };
    unsafe {
        set_format(fd, &mut format).context("VIDIOC_S_FMT")?;
    }
    Ok(unsafe { format.data.pix })
}

fn clear_keep_format(fd: i32) {
    let mut ctrl = V4l2Control {
        id: V4L2LOOPBACK_CID_KEEP_FORMAT,
        value: 0,
    };
    let _ = unsafe { s_ctrl(fd, &mut ctrl) };
}

fn set_keep_format(fd: i32) {
    let mut ctrl = V4l2Control {
        id: V4L2LOOPBACK_CID_KEEP_FORMAT,
        value: 1,
    };
    let _ = unsafe { s_ctrl(fd, &mut ctrl) };
}

fn open_obs_capture(path: &str, w: u32, h: u32) -> Result<(File, u32, u32)> {
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("open {path}"))?;
    let fd = device.as_raw_fd();

    // Prefer whatever OBS negotiated; fall back to requested size.
    let applied = set_fmt(
        fd,
        V4L2_BUF_TYPE_VIDEO_CAPTURE,
        w,
        h,
        V4L2_PIX_FMT_YUYV,
        w * 2,
        w * h * 2,
    )?;
    if applied.pixel_format != V4L2_PIX_FMT_YUYV || applied.width == 0 || applied.height == 0 {
        bail!(
            "OBS device not producing YUYV yet (fourcc={:#x} {}x{})",
            applied.pixel_format,
            applied.width,
            applied.height
        );
    }
    let aw = applied.width;
    let ah = applied.height;

    // v4l2loopback supports read() after STREAMON without mmap buffers.
    unsafe {
        stream_on(fd, &V4L2_BUF_TYPE_VIDEO_CAPTURE).context("STREAMON capture")?;
    }
    Ok((device, aw, ah))
}

fn open_call_output(path: &str, w: u32, h: u32) -> Result<File> {
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("open {path}"))?;
    let fd = device.as_raw_fd();
    clear_keep_format(fd);
    let applied = set_fmt(
        fd,
        V4L2_BUF_TYPE_VIDEO_OUTPUT,
        w,
        h,
        V4L2_PIX_FMT_NV12,
        w,
        w * h * 3 / 2,
    )?;
    if applied.pixel_format != V4L2_PIX_FMT_NV12 || applied.width != w || applied.height != h {
        bail!(
            "call device rejected NV12 {}x{} (got fourcc={:#x} {}x{})",
            w,
            h,
            applied.pixel_format,
            applied.width,
            applied.height
        );
    }
    set_keep_format(fd);
    Ok(device)
}

fn write_full(fd: i32, data: &[u8]) -> Result<()> {
    let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
    if n < 0 {
        return Err(io::Error::last_os_error()).context("write NV12");
    }
    if n as usize != data.len() {
        bail!("short write {n}/{}", data.len());
    }
    Ok(())
}

fn run_once(args: &Args) -> Result<()> {
    if mem::size_of::<V4l2Format>() != 208 {
        bail!("unsupported V4L2 ABI");
    }

    let (src, w, h) = open_obs_capture(&args.src, args.width, args.height)?;
    let dst = open_call_output(&args.dst, w, h)?;
    let src_fd = src.as_raw_fd();
    let dst_fd = dst.as_raw_fd();

    let yuyv_len = (w * h * 2) as usize;
    let nv12_len = (w * h * 3 / 2) as usize;
    let mut yuyv = vec![0u8; yuyv_len];
    let mut nv12 = vec![0u8; nv12_len];

    log(&format!(
        "bridging {} {}x{} YUYV → {} NV12 (Firefox-safe)",
        args.src, w, h, args.dst
    ));

    let mut delivered = 0u64;
    loop {
        let mut fds = [PollFd::new(src.as_fd(), PollFlags::POLLIN)];
        let n = poll(&mut fds, PollTimeout::from(FRAME_TIMEOUT_MS)).context("poll OBS cam")?;
        if n == 0 {
            bail!("no frames from OBS Virtual Camera for {FRAME_TIMEOUT_MS} ms (is Virtual Camera started?)");
        }
        let got = unsafe { libc::read(src_fd, yuyv.as_mut_ptr().cast(), yuyv_len) };
        if got < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                continue;
            }
            return Err(err).context("read OBS cam");
        }
        if (got as usize) < yuyv_len {
            log(&format!("short OBS frame: {got}/{yuyv_len}"));
            continue;
        }
        yuyv_to_nv12(&yuyv, w as usize, h as usize, &mut nv12);
        write_full(dst_fd, &nv12)?;
        delivered += 1;
        if delivered == 1 {
            log("first NV12 frame on Saphire Call");
        }
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    // Wait until OBS Virtual Camera exists and is producing.
    loop {
        if !std::path::Path::new(&args.src).exists() || !std::path::Path::new(&args.dst).exists() {
            thread::sleep(Duration::from_secs(2));
            continue;
        }
        match run_once(&args) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(e) => {
                log(&format!("retry: {e:#}"));
                thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::yuyv_to_nv12;

    #[test]
    fn yuyv_uniform_to_nv12() {
        let w = 4usize;
        let h = 2usize;
        // YUYV: Y0 U Y1 V
        let mut yuyv = vec![0u8; w * h * 2];
        for pair in yuyv.chunks_exact_mut(4) {
            pair[0] = 100;
            pair[1] = 80;
            pair[2] = 100;
            pair[3] = 160;
        }
        let mut nv12 = vec![0u8; w * h * 3 / 2];
        yuyv_to_nv12(&yuyv, w, h, &mut nv12);
        assert!(nv12[..w * h].iter().all(|&y| y == 100));
        assert_eq!(nv12[w * h], 80);
        assert_eq!(nv12[w * h + 1], 160);
    }
}
