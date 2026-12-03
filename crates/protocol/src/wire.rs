//! Tramas de los canales internos (sección 7 de `docs/Arquitectura.md`).
//!
//! Cada trama lleva una cabecera de 8 bytes (longitud del cuerpo y número de descriptores
//! adjuntos, ambos `u32` little-endian) seguida del cuerpo en MessagePack. Los descriptores
//! viajan por `SCM_RIGHTS` en el mismo `sendmsg` que la cabecera. El receptor lee exactamente la
//! longitud de cada trama, así que los descriptores que recibe mientras la lee son los suyos: Linux
//! no junta en una lectura datos de un envío con descriptores y datos del envío siguiente.

use std::fmt;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Mutex;

use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Tamaño máximo del cuerpo de una trama.
pub const MAX_FRAME: usize = 16 << 20;
/// Número máximo de descriptores adjuntos a una trama.
pub const MAX_FDS: usize = 8;
const HEADER: usize = 8;

#[derive(Debug)]
pub enum WireError {
    Io(io::Error),
    Encode(rmp_serde::encode::Error),
    Decode(rmp_serde::decode::Error),
    /// El cuerpo supera [`MAX_FRAME`].
    TooLarge(usize),
    /// La trama declara o adjunta más de [`MAX_FDS`] descriptores.
    TooManyFds(usize),
    /// La cabecera declara un número de descriptores distinto del recibido.
    FdMismatch {
        declared: usize,
        received: usize,
    },
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::Io(e) => write!(f, "E/S: {e}"),
            WireError::Encode(e) => write!(f, "serialización: {e}"),
            WireError::Decode(e) => write!(f, "deserialización: {e}"),
            WireError::TooLarge(n) => write!(f, "trama de {n} bytes (máximo {MAX_FRAME})"),
            WireError::TooManyFds(n) => write!(f, "{n} descriptores (máximo {MAX_FDS})"),
            WireError::FdMismatch { declared, received } => {
                write!(
                    f,
                    "la trama declara {declared} descriptores y llegaron {received}"
                )
            }
        }
    }
}

impl std::error::Error for WireError {}

impl From<io::Error> for WireError {
    fn from(e: io::Error) -> Self {
        WireError::Io(e)
    }
}

impl From<Errno> for WireError {
    fn from(e: Errno) -> Self {
        WireError::Io(e.into())
    }
}

/// Crea el socketpair Unix (`SOCK_STREAM`, con `CLOEXEC`) de un canal interno.
pub fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    Ok(rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?)
}

/// Divide un extremo del canal en emisor y receptor (el emisor usa un duplicado del descriptor).
pub fn split(fd: OwnedFd) -> io::Result<(Sender, Receiver)> {
    let tx = fd.try_clone()?;
    Ok((Sender::new(tx), Receiver::new(fd)))
}

/// Emisor de tramas. Se puede compartir entre hilos: cada trama se escribe entera bajo un cerrojo.
pub struct Sender {
    fd: Mutex<OwnedFd>,
}

impl Sender {
    pub fn new(fd: OwnedFd) -> Sender {
        Sender { fd: Mutex::new(fd) }
    }

    pub fn send<T: Serialize>(&self, msg: &T) -> Result<(), WireError> {
        self.send_with_fds(msg, &[])
    }

    /// Envía un mensaje con descriptores adjuntos. El receptor recibe duplicados; los originales
    /// siguen siendo del llamante.
    pub fn send_with_fds<T: Serialize>(
        &self,
        msg: &T,
        fds: &[BorrowedFd<'_>],
    ) -> Result<(), WireError> {
        let body = rmp_serde::to_vec_named(msg).map_err(WireError::Encode)?;
        if body.len() > MAX_FRAME {
            return Err(WireError::TooLarge(body.len()));
        }
        if fds.len() > MAX_FDS {
            return Err(WireError::TooManyFds(fds.len()));
        }
        let mut frame = Vec::with_capacity(HEADER + body.len());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&(fds.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);

        let fd = self.fd.lock().unwrap_or_else(|e| e.into_inner());
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut sent = loop {
            let mut anc = SendAncillaryBuffer::new(&mut space);
            if !fds.is_empty() && !anc.push(SendAncillaryMessage::ScmRights(fds)) {
                return Err(WireError::TooManyFds(fds.len()));
            }
            match rustix::net::sendmsg(
                fd.as_fd(),
                &[IoSlice::new(&frame)],
                &mut anc,
                SendFlags::NOSIGNAL,
            ) {
                Ok(n) => break n,
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        };
        // El resto de la trama, si el primer envío fue parcial, va sin descriptores.
        while sent < frame.len() {
            match rustix::net::send(fd.as_fd(), &frame[sent..], SendFlags::NOSIGNAL) {
                Ok(n) => sent += n,
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

/// Receptor de tramas. Bloqueante; se usa desde un hilo propio.
pub struct Receiver {
    fd: OwnedFd,
}

impl Receiver {
    pub fn new(fd: OwnedFd) -> Receiver {
        Receiver { fd }
    }

    /// Recibe el siguiente mensaje con sus descriptores. `Ok(None)` si el otro extremo cerró el
    /// canal entre dos tramas.
    pub fn recv<T: DeserializeOwned>(&mut self) -> Result<Option<(T, Vec<OwnedFd>)>, WireError> {
        let mut fds = Vec::new();
        let mut header = [0u8; HEADER];
        if !self.read_exact(&mut header, &mut fds, true)? {
            return Ok(None);
        }
        let len = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        let declared = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        if len > MAX_FRAME {
            return Err(WireError::TooLarge(len));
        }
        if declared > MAX_FDS {
            return Err(WireError::TooManyFds(declared));
        }
        let mut body = vec![0u8; len];
        self.read_exact(&mut body, &mut fds, false)?;
        if fds.len() != declared {
            return Err(WireError::FdMismatch {
                declared,
                received: fds.len(),
            });
        }
        let msg = rmp_serde::from_slice(&body).map_err(WireError::Decode)?;
        Ok(Some((msg, fds)))
    }

    /// Lee exactamente `buf.len()` bytes, recogiendo los descriptores que lleguen. Devuelve
    /// `false` si el canal se cerró antes del primer byte y `at_boundary` es cierto.
    fn read_exact(
        &self,
        buf: &mut [u8],
        fds: &mut Vec<OwnedFd>,
        at_boundary: bool,
    ) -> Result<bool, WireError> {
        let mut got = 0;
        while got < buf.len() {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
            let mut anc = RecvAncillaryBuffer::new(&mut space);
            let mut iov = [IoSliceMut::new(&mut buf[got..])];
            let r = match rustix::net::recvmsg(
                self.fd.as_fd(),
                &mut iov,
                &mut anc,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Ok(r) => r,
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            };
            for m in anc.drain() {
                if let RecvAncillaryMessage::ScmRights(received) = m {
                    fds.extend(received);
                }
            }
            if r.bytes == 0 {
                if got == 0 && at_boundary {
                    return Ok(false);
                }
                return Err(WireError::Io(io::ErrorKind::UnexpectedEof.into()));
            }
            got += r.bytes;
        }
        Ok(true)
    }
}
