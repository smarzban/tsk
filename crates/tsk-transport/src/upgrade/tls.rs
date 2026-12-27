//! TLS over a blocking socket, split so that a waiting read never holds up a write.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustls::{ClientConfig, RootCertStore};

use super::{DialError, Socket};
use crate::connection::Streams;

/// The most plaintext made into one record, which is the longest TLS allows.
const MAX_RECORD: usize = 16 * 1024;

/// Which servers a client trusts, and how it speaks TLS. Clones share one session cache.
#[derive(Clone)]
pub struct Tls(pub(super) Arc<ClientConfig>);

impl Tls {
    /// Trust the certificate authorities that browsers trust, as built into this tsk.
    pub fn new() -> Result<Self, DialError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(tls) = super::front::trusted() {
            return Ok(tls);
        }
        Self::trusting(webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect())
    }

    pub(super) fn trusting(roots: RootCertStore) -> Result<Self, DialError> {
        // graviola panics on its first use on a CPU without these.
        if !graviola::util::is_cpu_supported() {
            return Err(DialError::UnsupportedCpu);
        }
        // Named, never the process's default: rustls has none in this build, and panics.
        let provider = Arc::new(rustls_graviola::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|error| DialError::Tls(error.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        // HTTP/2 has no `Upgrade`.
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self(Arc::new(config)))
    }
}

/// Both halves hold the TLS state only while they work on bytes in memory, never while they
/// wait for the socket.
#[derive(Clone)]
struct Shared(Arc<Mutex<rustls::Connection>>);

impl Shared {
    fn tls(&self) -> MutexGuard<'_, rustls::Connection> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Split a stream whose handshake is done. Its socket must have no timeouts left.
pub(super) fn split(tls: rustls::Connection, socket: TcpStream) -> Streams {
    let socket = Socket::new(socket);
    let (reader, writer) = halves(tls, socket.clone(), socket.clone());
    Streams::new(reader, writer, move || socket.end())
}

/// The two directions of `tls`, over the two of what carries it.
pub(super) fn halves<R: Read, W: Write>(
    tls: rustls::Connection,
    from: R,
    to: W,
) -> (TlsReader<R>, TlsWriter<W>) {
    let shared = Shared(Arc::new(Mutex::new(tls)));
    let reader = TlsReader {
        shared: shared.clone(),
        socket: from,
        received: vec![0; MAX_RECORD],
        unread: 0..0,
    };
    let writer = TlsWriter {
        shared,
        socket: to,
        failed: false,
    };
    (reader, writer)
}

pub(super) struct TlsReader<R> {
    shared: Shared,
    socket: R,
    /// What the socket gave.
    received: Vec<u8>,
    /// The part of `received` that TLS has not taken yet.
    unread: std::ops::Range<usize>,
}

impl<R: Read> Read for TlsReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            {
                let mut tls = self.shared.tls();
                match tls.reader().read(buf) {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    // Nothing after a goodbye, an error after an end without one.
                    result => return result,
                }
                if !self.unread.is_empty() {
                    let mut ciphertext = &self.received[self.unread.clone()];
                    self.unread.start += tls.read_tls(&mut ciphertext)?;
                    // An answer TLS wants to give now goes out with the next write: sending it
                    // here could wait for a peer that does not read.
                    tls.process_new_packets()
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    continue;
                }
            }
            match self.socket.read(&mut self.received) {
                Ok(0) => {
                    self.shared.tls().read_tls(&mut io::empty())?;
                }
                Ok(read) => self.unread = 0..read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// The only one that writes to the socket, so records go out in the order TLS made them.
pub(super) struct TlsWriter<W: Write> {
    shared: Shared,
    socket: W,
    /// A record may have gone out in part. Nothing can follow it.
    failed: bool,
}

impl<W: Write> TlsWriter<W> {
    fn send_records(&mut self) -> io::Result<()> {
        loop {
            let mut records = Vec::new();
            {
                let mut tls = self.shared.tls();
                while tls.wants_write() {
                    tls.write_tls(&mut records)?;
                }
            }
            if records.is_empty() {
                return Ok(());
            }
            if let Err(error) = self.socket.write_all(&records) {
                self.failed = true;
                return Err(error);
            }
        }
    }
}

impl<W: Write> Write for TlsWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let record = &buf[..buf.len().min(MAX_RECORD)];
        let taken = self.shared.tls().writer().write(record)?;
        self.send_records()?;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_records()
    }
}

impl<W: Write> Drop for TlsWriter<W> {
    /// Say goodbye, so the other side can tell the end from a cut line.
    fn drop(&mut self) {
        if !self.failed {
            self.shared.tls().send_close_notify();
            let _ = self.send_records();
        }
    }
}
