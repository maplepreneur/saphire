//! Saphire relay: Opal C1 sensor → v4l2loopback “Saphire” virtual camera.
//!
//! Single process that owns the whole data path:
//!   1. one-mmap-buffer 4K NV12 capture from the physical Opal C1 (multi-buffer
//!      stalls the sensor),
//!   2. plain `write()` of those frames to /dev/video10 (no crop/scale/zoom).
//!
//! Framing and encoding for Meet/Signal belong in OBS. Saphire only keeps the
//! flaky Opal alive and exposes raw 4K as a stable V4L2 source for OBS.
//!
//! OBS Virtual Camera uses a *second* loopback node (`/dev/video11`); this
//! binary never touches it.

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

/// Opal is only reliable at full 4K with a single mmap buffer.
const WIDTH: u32 = 3840;
const HEIGHT: u32 = 2160;
const FRAME_TIMEOUT_MS: u16 = 5000;

#[derive(Parser, Debug)]
#[command(
    name = "saphire-capture",
    about = "Relay raw 4K NV12 from the Opal C1 to the Saphire virtual camera"
)]
struct Args {
    /// Physical camera device (e.g. /dev/video2)
    src: String,
    /// v4l2loopback device to feed (Saphire; never the OBS Virtual Camera node)
    #[arg(long, default_value = "/dev/video10")]
    dst: String,
}

fn log(msg: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    eprintln!("[saphire-capture t={secs}] {msg}");
}

fn frame_bytes() -> usize {
    (WIDTH * HEIGHT * 3 / 2) as usize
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

/// v4l2loopback private control: once set, S_FMT is ignored until cleared.
const V4L2LOOPBACK_CID_KEEP_FORMAT: u32 = 0x0098_f900;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Control {
    id: u32,
    value: i32,
}

nix::ioctl_readwrite!(set_format, b'V', 5, V4l2Format);
nix::ioctl_readwrite!(request_buffers, b'V', 8, V4l2RequestBuffers);
nix::ioctl_readwrite!(query_buffer, b'V', 9, V4l2Buffer);
nix::ioctl_readwrite!(queue_buffer, b'V', 15, V4l2Buffer);
nix::ioctl_readwrite!(dequeue_buffer, b'V', 17, V4l2Buffer);
nix::ioctl_write_ptr!(stream_on, b'V', 18, u32);
nix::ioctl_write_ptr!(stream_off, b'V', 19, u32);
nix::ioctl_readwrite!(s_ctrl, b'V', 28, V4l2Control);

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

// ─────────────────────── device setup ───────────────────────

fn open_capture(src: &str) -> Result<(File, MappedBuffer, V4l2Buffer)> {
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(src)
        .with_context(|| format!("open {src}"))?;
    let fd = device.as_raw_fd();

    let mut format = V4l2Format {
        buffer_type: V4L2_BUF_TYPE_VIDEO_CAPTURE,
        data: V4l2FormatData {
            pix: V4l2PixFormat {
                width: WIDTH,
                height: HEIGHT,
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
    if applied.width != WIDTH
        || applied.height != HEIGHT
        || applied.pixel_format != V4L2_PIX_FMT_NV12
    {
        bail!(
            "camera rejected {}x{} NV12 (got {}x{}, fourcc={:#x})",
            WIDTH,
            HEIGHT,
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

fn set_nv12_output(fd: i32) -> Result<V4l2PixFormat> {
    let mut format = V4l2Format {
        buffer_type: V4L2_BUF_TYPE_VIDEO_OUTPUT,
        data: V4l2FormatData {
            pix: V4l2PixFormat {
                width: WIDTH,
                height: HEIGHT,
                pixel_format: V4L2_PIX_FMT_NV12,
                field: V4L2_FIELD_NONE,
                bytes_per_line: WIDTH,
                size_image: WIDTH * HEIGHT * 3 / 2,
                ..V4l2PixFormat::default()
            },
        },
    };
    unsafe {
        set_format(fd, &mut format).context("set NV12 output format on loopback")?;
    }
    Ok(unsafe { format.data.pix })
}

fn nv12_applied(applied: &V4l2PixFormat) -> bool {
    applied.width == WIDTH
        && applied.height == HEIGHT
        && applied.pixel_format == V4L2_PIX_FMT_NV12
}

fn clear_loopback_keep_format(fd: i32) -> bool {
    let mut ctrl = V4l2Control {
        id: V4L2LOOPBACK_CID_KEEP_FORMAT,
        value: 0,
    };
    unsafe { s_ctrl(fd, &mut ctrl) }.is_ok()
}

fn restore_loopback_keep_format(fd: i32) {
    let mut ctrl = V4l2Control {
        id: V4L2LOOPBACK_CID_KEEP_FORMAT,
        value: 1,
    };
    let _ = unsafe { s_ctrl(fd, &mut ctrl) };
}

fn open_output(dst: &str) -> Result<File> {
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dst)
        .with_context(|| format!("open {dst}"))?;
    let fd = device.as_raw_fd();

    let mut applied = set_nv12_output(fd)?;
    if !nv12_applied(&applied) {
        log(&format!(
            "loopback format locked (got {}x{} fourcc={:#x}); clearing keep_format and retrying",
            applied.width, applied.height, applied.pixel_format
        ));
        if !clear_loopback_keep_format(fd) {
            bail!(
                "loopback rejected {}x{} NV12 (got {}x{}, fourcc={:#x})",
                WIDTH,
                HEIGHT,
                applied.width,
                applied.height,
                applied.pixel_format
            );
        }
        applied = set_nv12_output(fd)?;
        if !nv12_applied(&applied) {
            bail!(
                "loopback rejected {}x{} NV12 after clearing keep_format (got {}x{}, fourcc={:#x})",
                WIDTH,
                HEIGHT,
                applied.width,
                applied.height,
                applied.pixel_format
            );
        }
        restore_loopback_keep_format(fd);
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

fn run(args: &Args) -> Result<()> {
    if mem::size_of::<V4l2Format>() != 208
        || mem::size_of::<V4l2RequestBuffers>() != 20
        || mem::size_of::<V4l2Buffer>() != 88
    {
        bail!("unsupported V4L2 ABI layout on this architecture");
    }

    let (camera, mapped, mut buffer) = open_capture(&args.src)?;
    let out_dev = open_output(&args.dst)?;
    let cam_fd = camera.as_raw_fd();
    let out_fd = out_dev.as_raw_fd();

    log(&format!(
        "relaying {} {}x{} NV12 → {} (raw passthrough, no framing)",
        args.src, WIDTH, HEIGHT, args.dst
    ));

    let need = frame_bytes();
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
        if used < need {
            log(&format!("short frame: {used} of {need} bytes"));
        } else {
            let frame = unsafe { std::slice::from_raw_parts(mapped.pointer.cast::<u8>(), need) };
            write_full_frame(out_fd, frame)?;
            delivered += 1;
            if delivered == 1 {
                log("first frame delivered to virtual camera");
            }
        }
        unsafe {
            queue_buffer(cam_fd, &mut buffer).context("requeue camera buffer")?;
        }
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
    use super::{frame_bytes, HEIGHT, WIDTH};

    #[test]
    fn nv12_4k_frame_size() {
        assert_eq!(WIDTH, 3840);
        assert_eq!(HEIGHT, 2160);
        assert_eq!(frame_bytes(), 3840 * 2160 * 3 / 2);
    }
}
