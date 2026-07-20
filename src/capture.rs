//! One-buffer V4L2 capture bridge for the Opal C1.
//!
//! The camera's 4K mode stalls when clients request the two-or-more buffers
//! used by generic capture frameworks. This process owns one mmap buffer and
//! writes complete NV12 frames to stdout for the GStreamer processing stage.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::mem;
use std::os::fd::AsRawFd;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;

use anyhow::{bail, Context, Result};

const WIDTH: u32 = 3840;
const HEIGHT: u32 = 2160;
const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");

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

fn write_frame<W: Write>(writer: &mut W, frame: &[u8]) -> io::Result<()> {
    writer.write_all(frame)
}

fn try_queue_frame(sender: &SyncSender<Vec<u8>>, frame: Vec<u8>) -> Result<bool, ()> {
    match sender.try_send(frame) {
        Ok(()) => Ok(true),
        Err(TrySendError::Full(_)) => Ok(false),
        Err(TrySendError::Disconnected(_)) => Err(()),
    }
}

fn run(device_path: &str) -> Result<()> {
    if mem::size_of::<V4l2Format>() != 208
        || mem::size_of::<V4l2RequestBuffers>() != 20
        || mem::size_of::<V4l2Buffer>() != 88
    {
        bail!("unsupported V4L2 ABI layout on this architecture");
    }

    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open(device_path)
        .with_context(|| format!("open {device_path}"))?;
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
        set_format(fd, &mut format).context("set 4K NV12 capture format")?;
    }
    let applied = unsafe { format.data.pix };
    if applied.width != WIDTH
        || applied.height != HEIGHT
        || applied.pixel_format != V4L2_PIX_FMT_NV12
    {
        bail!(
            "camera rejected 4K NV12 (got {}x{}, fourcc={:#x})",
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

    let (frame_tx, frame_rx) = mpsc::sync_channel::<Vec<u8>>(2);
    let output_open = Arc::new(AtomicBool::new(true));
    let output_open_writer = Arc::clone(&output_open);
    let writer = thread::spawn(move || {
        let stdout = io::stdout();
        let mut output = stdout.lock();
        for frame in frame_rx {
            if write_frame(&mut output, &frame).is_err() {
                output_open_writer.store(false, Ordering::Release);
                break;
            }
        }
    });

    loop {
        if !output_open.load(Ordering::Acquire) {
            break;
        }
        buffer.buffer_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buffer.memory = V4L2_MEMORY_MMAP;
        unsafe {
            dequeue_buffer(fd, &mut buffer).context("dequeue camera frame")?;
        }
        let used = buffer.bytes_used as usize;
        if used > mapped.length {
            bail!(
                "camera frame ({used} bytes) exceeds mmap ({})",
                mapped.length
            );
        }
        let frame = unsafe { std::slice::from_raw_parts(mapped.pointer.cast::<u8>(), used) };
        let owned_frame = frame.to_vec();
        unsafe {
            queue_buffer(fd, &mut buffer).context("requeue camera buffer")?;
        }
        if try_queue_frame(&frame_tx, owned_frame).is_err() {
            break;
        }
    }

    unsafe {
        let _ = stream_off(fd, &V4L2_BUF_TYPE_VIDEO_CAPTURE);
    }
    drop(frame_tx);
    let _ = writer.join();
    Ok(())
}

fn main() -> Result<()> {
    let device = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/dev/video2".to_string());
    run(&device)
}

#[cfg(test)]
mod tests {
    use super::{try_queue_frame, write_frame};
    use std::io::{self, Write};
    use std::sync::mpsc;

    #[derive(Default)]
    struct ChunkedWriter {
        bytes: Vec<u8>,
    }

    impl Write for ChunkedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let count = buf.len().min(3);
            self.bytes.extend_from_slice(&buf[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writes_the_entire_frame_when_output_accepts_partial_writes() {
        let frame = b"one complete camera frame";
        let mut writer = ChunkedWriter::default();

        write_frame(&mut writer, frame).unwrap();

        assert_eq!(writer.bytes, frame);
    }

    #[test]
    fn drops_a_frame_instead_of_blocking_when_processing_is_behind() {
        let (sender, receiver) = mpsc::sync_channel(1);
        sender.send(vec![1]).unwrap();

        let queued = try_queue_frame(&sender, vec![2]).unwrap();

        assert!(!queued);
        assert_eq!(receiver.recv().unwrap(), vec![1]);
    }
}
