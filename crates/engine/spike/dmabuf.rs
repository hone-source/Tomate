//! Spike 2, fase D: recepción de frames de CEF por un socketpair con SCM_RIGHTS e importación en
//! GStreamer. Se incluye desde `src/bin/spike.rs` con `#[path]`. El mensaje es local del spike, no
//! el crate `protocol`.

use std::io::IoSliceMut;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, IntoRawFd, OwnedFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use gstreamer as gst;
use gstreamer_allocators as gst_alloc;
use gstreamer_allocators::prelude::{DmaBufAllocatorExtManual, FdAllocatorExtManual};
use gstreamer_video as gst_video;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SocketFlags, SocketType,
    recvmsg, socketpair,
};

const MAGIC: u32 = 0x4244_4d54;
const HEADER_LEN: usize = 64;
pub const KIND_DMABUF: u32 = 1;

pub struct Header {
    pub kind: u32,
    pub seq: u64,
    pub mono_ns: u64,
    pub w: u32,
    pub h: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    pub size: u64,
}

pub struct Frame {
    pub hdr: Header,
    pub fd: OwnedFd,
    /// CLOCK_MONOTONIC al recibirlo (el mismo reloj que usa el emisor).
    pub recv_ns: u64,
}

pub fn mono_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

pub struct Browser {
    pub child: Child,
    pub sock: OwnedFd,
}

/// Lanza el browser-host de prueba. El extremo del socketpair que se queda el motor es el «núcleo»;
/// el otro se entrega al hijo como entrada estándar.
pub fn spawn_browser(extra_args: &[&str], page: Option<&Path>, log: &Path) -> Browser {
    let (mine, theirs) = socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .expect("socketpair");
    let exe = std::env::current_exe().unwrap();
    let host = exe.parent().unwrap().join("tomate-browser-spike");
    let log_file = std::fs::File::create(log).unwrap();
    let mut cmd = Command::new(host);
    cmd.arg("--no-sandbox")
        .arg("--export-stdin")
        .args(extra_args)
        .stdin(Stdio::from(theirs))
        .stdout(log_file.try_clone().unwrap())
        .stderr(log_file);
    if let Some(p) = page {
        cmd.env("SPIKE_PAGE", format!("file://{}", p.display()));
    }
    let child = cmd.spawn().expect("lanzar tomate-browser-spike");
    Browser { child, sock: mine }
}

/// Recibe un frame. `None` en EOF (el browser-host terminó).
pub fn recv_frame(sock: &OwnedFd) -> Option<Frame> {
    let mut hdr = [0u8; HEADER_LEN];
    let mut got = 0usize;
    let mut fd: Option<OwnedFd> = None;
    while got < HEADER_LEN {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut cmsg = RecvAncillaryBuffer::new(&mut space);
        let mut iov = [IoSliceMut::new(&mut hdr[got..])];
        let r = recvmsg(sock, &mut iov, &mut cmsg, RecvFlags::CMSG_CLOEXEC).ok()?;
        if r.bytes == 0 {
            return None;
        }
        got += r.bytes;
        for m in cmsg.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = m {
                for f in fds {
                    fd.get_or_insert(f);
                }
            }
        }
    }
    let u32_at = |i: usize| u32::from_le_bytes(hdr[i..i + 4].try_into().unwrap());
    let u64_at = |i: usize| u64::from_le_bytes(hdr[i..i + 8].try_into().unwrap());
    assert_eq!(u32_at(0), MAGIC, "cabecera inválida");
    Some(Frame {
        hdr: Header {
            kind: u32_at(4),
            seq: u64_at(8),
            mono_ns: u64_at(16),
            w: u32_at(24),
            h: u32_at(28),
            modifier: u64_at(40),
            stride: u32_at(48),
            offset: u32_at(52),
            size: u64_at(56),
        },
        fd: fd.expect("frame sin descriptor"),
        recv_ns: mono_ns(),
    })
}

/// Envuelve el descriptor recibido en un `GstBuffer` sin copiar los píxeles (DMA-BUF: memoria
/// `DmaBuf`; memfd: memoria `Fd` mapeable) y devuelve las *caps* que lo describen.
pub fn into_buffer(f: Frame) -> (gst::Buffer, gst::Caps) {
    let h = &f.hdr;
    let size = if h.size > 0 {
        h.size as usize
    } else {
        rustix::fs::seek(f.fd.as_fd(), rustix::fs::SeekFrom::End(0)).unwrap_or(0) as usize
    };
    let (w, hh, stride, offset, modifier, kind) =
        (h.w, h.h, h.stride, h.offset, h.modifier, h.kind);
    let fd = f.fd.into_raw_fd();
    let (mem, caps) = if kind == KIND_DMABUF {
        // SAFETY: el descriptor es nuestro y pasa a ser propiedad de la memoria.
        let mem = unsafe { gst_alloc::DmaBufAllocator::new().alloc_dmabuf(fd, size) }
            .expect("dmabuf alloc");
        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", format!("AR24:{modifier:#018x}"))
            .field("width", w as i32)
            .field("height", hh as i32)
            .field("framerate", gst::Fraction::new(0, 1))
            .build();
        (mem, caps)
    } else {
        // SAFETY: igual que arriba.
        let mem = unsafe {
            gst_alloc::FdAllocator::new().alloc_fd(fd, size, gst_alloc::FdMemoryFlags::NONE)
        }
        .expect("fd alloc");
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "BGRA")
            .field("width", w as i32)
            .field("height", hh as i32)
            .field("framerate", gst::Fraction::new(0, 1))
            .build();
        (mem, caps)
    };
    let mut buf = gst::Buffer::new();
    {
        let b = buf.get_mut().unwrap();
        b.append_memory(mem);
        gst_video::VideoMeta::add_full(
            b,
            gst_video::VideoFrameFlags::empty(),
            gst_video::VideoFormat::Bgra,
            w,
            hh,
            &[offset as usize],
            &[stride as i32],
        )
        .expect("VideoMeta");
    }
    (buf, caps)
}

pub fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[(((v.len() - 1) as f64) * p).round() as usize]
}
