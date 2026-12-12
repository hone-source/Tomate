//! Frames de una vista para el motor, en los dos modos de entrega del enlace de medios (sección 5
//! de `docs/Arquitectura.md`): un memfd propio con alfa directo (`Shm`, la ruta de CPU) o un
//! duplicado del DMA-BUF de CEF (`DmaBuf`).

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::Ordering;

use cef::{AcceleratedPaintInfo, ColorType};
use rustix::fs::MemfdFlags;
use rustix::mm::{MapFlags, ProtFlags};
use tomate_protocol::browser::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, Frame, FrameMode};

use crate::clock::mono_ns;
use crate::views::ViewShared;

/// Frame `Shm`: copia los píxeles BGRA premultiplicados de CEF a un memfd nuevo, con el alfa ya
/// directo, porque `compositor` (la ruta de CPU del motor) no mezcla alfa premultiplicado. El memfd
/// no se reutiliza. `None` si no se pudo crear: se pierde ese frame.
pub fn shm(view: &ViewShared, px: &[u8], width: u32, height: u32) -> Option<(Frame, OwnedFd)> {
    let len = px.len();
    let fd = rustix::fs::memfd_create("tomate-frame", MemfdFlags::CLOEXEC).ok()?;
    rustix::fs::ftruncate(&fd, len as u64).ok()?;
    // La conversión escribe directamente en el memfd, en una sola pasada.
    unpremultiply(px, Mapping::new(&fd, len)?.bytes());
    let frame = Frame {
        view: view.id.clone(),
        seq: view.seq.fetch_add(1, Ordering::Relaxed),
        capture_ns: mono_ns(),
        mode: FrameMode::Shm,
        width,
        height,
        drm_format: DRM_FORMAT_ARGB8888,
        modifier: 0,
        stride: width * 4,
        offset: 0,
        size: len as u64,
    };
    Some((frame, fd))
}

/// Frame `DmaBuf`: el descriptor de CEF solo vale durante la llamada y CEF recicla sus 4 buffers en
/// menos de un frame (spike 2), así que se envía un duplicado de inmediato y el motor copia el
/// contenido al recibirlo. `Err` con el motivo si el enlace no puede describir la textura;
/// `Ok(None)` si no se pudo duplicar el descriptor (se pierde ese frame).
pub fn dmabuf(
    view: &ViewShared,
    info: &AcceleratedPaintInfo,
) -> Result<Option<(Frame, OwnedFd)>, String> {
    let drm_format = dmabuf_format(info)?;
    let p = &info.planes[0];
    // SAFETY: el descriptor es de CEF y sigue abierto durante la llamada a `on_accelerated_paint`.
    let fd = unsafe { BorrowedFd::borrow_raw(p.fd) };
    let Ok(dup) = rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 3) else {
        return Ok(None);
    };
    let frame = Frame {
        view: view.id.clone(),
        seq: view.seq.fetch_add(1, Ordering::Relaxed),
        capture_ns: mono_ns(),
        mode: FrameMode::DmaBuf,
        width: info.extra.coded_size.width as u32,
        height: info.extra.coded_size.height as u32,
        drm_format,
        modifier: info.modifier,
        stride: p.stride,
        offset: p.offset as u32,
        size: p.size,
    };
    Ok(Some((frame, dup)))
}

/// Formato DRM de la textura de CEF. El enlace de medios lleva un solo plano por frame: una textura
/// con planos auxiliares (compresión DCC o CCS de algunos modificadores) no se puede describir y
/// se rechaza, igual que un formato que no sea BGRA ni RGBA.
fn dmabuf_format(info: &AcceleratedPaintInfo) -> Result<u32, String> {
    if info.plane_count != 1 {
        return Err(format!(
            "DMA-BUF de {} planos (modificador {:#018x}) no soportado",
            info.plane_count, info.modifier
        ));
    }
    match info.format.get_raw() {
        f if f == ColorType::BGRA_8888.get_raw() => Ok(DRM_FORMAT_ARGB8888),
        f if f == ColorType::RGBA_8888.get_raw() => Ok(DRM_FORMAT_ABGR8888),
        f => Err(format!("DMA-BUF con formato de CEF {f} no soportado")),
    }
}

/// Proyección de un memfd en memoria, que se deshace al soltarla.
struct Mapping {
    ptr: *mut std::ffi::c_void,
    len: usize,
}

impl Mapping {
    fn new(fd: &OwnedFd, len: usize) -> Option<Mapping> {
        // SAFETY: proyección nueva de un descriptor propio, sin dirección fija.
        let ptr = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                fd,
                0,
            )
        }
        .ok()?;
        Some(Mapping { ptr, len })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: la proyección mide `len` bytes, es escribible y solo se accede a ella por aquí.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr` y `len` son los de una proyección hecha en `new`, que nada más usa ya.
        let _ = unsafe { rustix::mm::munmap(self.ptr, self.len) };
    }
}

/// `UNPREMULTIPLY[a][c]`: el canal `c` premultiplicado por el alfa `a`, en alfa directo, redondeado
/// y con tope en 255 (las filas 0 y 255 no se usan). Son 64 KB calculados al compilar: sustituyen
/// tres divisiones por píxel.
static UNPREMULTIPLY: [[u8; 256]; 256] = unpremultiply_table();

const fn unpremultiply_table() -> [[u8; 256]; 256] {
    let mut t = [[0u8; 256]; 256];
    let mut a = 1;
    while a < 255 {
        let mut c = 0;
        while c < 256 {
            let v = (c * 255 + a / 2) / a;
            t[a][c] = if v > 255 { 255 } else { v as u8 };
            c += 1;
        }
        a += 1;
    }
    t
}

/// BGRA con alfa premultiplicado (CEF) → BGRA con alfa directo, de `src` a `dst` en una sola
/// pasada. Los píxeles opacos y los transparentes se copian tal cual.
fn unpremultiply(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        let a = s[3];
        *d = if a == 0 || a == 255 {
            *s
        } else {
            let row = &UNPREMULTIPLY[a as usize];
            [
                row[s[0] as usize],
                row[s[1] as usize],
                row[s[2] as usize],
                a,
            ]
        };
    }
}
