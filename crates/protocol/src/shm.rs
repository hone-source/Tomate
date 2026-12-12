//! Memoria compartida de los canales internos: proyección de un memfd que se deshace al soltarla.
//! El browser-host escribe en las plazas de su pool y el motor las lee (sección 7 de
//! `docs/Arquitectura.md`).

use std::io;
use std::os::fd::AsFd;

use rustix::mm::{MapFlags, ProtFlags};

/// Proyección compartida (`MAP_SHARED`) de un descriptor, de solo lectura o escribible.
pub struct Mapping {
    ptr: *mut std::ffi::c_void,
    len: usize,
    writable: bool,
}

// SAFETY: la proyección es memoria del proceso sin estado ligado a un hilo. Dentro del proceso,
// escribir exige `&mut` (`bytes_mut`) y leer, `&`, así que valen las reglas de préstamo normales.
// Lo que escriba el otro proceso lo ordena el protocolo: el browser-host no reescribe una plaza
// hasta que el motor la devuelve.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    /// Proyecta los primeros `len` bytes de `fd` para leerlos.
    pub fn read_only(fd: impl AsFd, len: usize) -> io::Result<Mapping> {
        Mapping::new(fd, len, false)
    }

    /// Proyecta los primeros `len` bytes de `fd` para leerlos y escribirlos.
    pub fn writable(fd: impl AsFd, len: usize) -> io::Result<Mapping> {
        Mapping::new(fd, len, true)
    }

    fn new(fd: impl AsFd, len: usize, writable: bool) -> io::Result<Mapping> {
        if len == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let prot = if writable {
            ProtFlags::READ | ProtFlags::WRITE
        } else {
            ProtFlags::READ
        };
        // SAFETY: proyección nueva de un descriptor válido, sin dirección fija.
        let ptr =
            unsafe { rustix::mm::mmap(std::ptr::null_mut(), len, prot, MapFlags::SHARED, fd, 0)? };
        Ok(Mapping { ptr, len, writable })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: la proyección mide `len` bytes y se puede leer mientras exista.
        unsafe { std::slice::from_raw_parts(self.ptr.cast(), self.len) }
    }

    /// Los bytes para escribirlos. Solo en una proyección escribible.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        assert!(self.writable, "proyección de solo lectura");
        // SAFETY: proyección escribible de `len` bytes; `&mut self` impide otro acceso en este
        // proceso mientras dure el préstamo.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr` y `len` son los de la proyección hecha en `new`, que ya nadie usa.
        let _ = unsafe { rustix::mm::munmap(self.ptr, self.len) };
    }
}
