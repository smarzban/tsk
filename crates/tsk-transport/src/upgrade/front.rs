//! For tests, here and in the crates above: what stands in for `tailscale serve`. It ends TLS for
//! `localhost` and hands on the stream. The key in `testdata/` is public. Only [`Tls::for_tests`]
//! trusts the authority behind it, and [`trusting_fronts`] on one thread of a test.

use std::cell::Cell;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{RootCertStore, ServerConfig, ServerConnection};

use super::head::Head;
use super::*;
use crate::connection::Streams;

thread_local! {
    static TRUSTED: Cell<bool> = const { Cell::new(false) };
}

/// Run `body` with a [`Tls::new`] that trusts the fronts here, and nobody else. On this thread
/// alone.
pub fn trusting_fronts<T>(body: impl FnOnce() -> T) -> T {
    TRUSTED.set(true);
    let made = body();
    TRUSTED.set(false);
    made
}

/// What [`Tls::new`] gives within [`trusting_fronts`].
pub(super) fn trusted() -> Option<Tls> {
    TRUSTED.get().then(Tls::for_tests)
}

struct Asking<W, F>(W, F);

impl<W: Write, F: Fn()> Write for Asking<W, F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (self.1)();
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Streams {
    /// The same, with `before` run before each write. It may hold it up.
    pub fn asking_before_writes(self, before: impl Fn() + Send + 'static) -> Self {
        Self {
            writer: Box::new(Asking(self.writer, before)),
            ..self
        }
    }
}

/// An `https://` address on `localhost`, with a [`Listener`] behind it or nobody.
pub struct HttpsFront {
    front: Front,
    called: Arc<AtomicUsize>,
}

impl HttpsFront {
    /// Each link that arrives goes to `serve`, with the address it came to.
    pub fn open(serve: impl Fn(Arrival, &str) + Send + Sync + 'static) -> Self {
        let socket = on_localhost();
        let port = socket.local_addr().expect("address").port();
        let authority = format!("localhost:{port}");
        let listener = Listener::bind(0, [authority.clone()]).expect("bind");
        let behind = listener.local_addr().expect("address").port();
        thread::spawn(move || listener.run(move |arrival| serve(arrival, &authority)));
        Self::on(socket, move |streams| pass_on(streams, behind))
    }

    /// `tailscale serve` is there, and what it leads to is not.
    pub fn without_home() -> Self {
        Self::on(on_localhost(), |mut streams| {
            let _ = Head::read(&mut streams.reader);
            let _ = streams
                .writer
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            (streams.close)();
        })
    }

    fn on(listener: TcpListener, serve: impl Fn(Streams) + Send + Sync + 'static) -> Self {
        let called = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&called);
        let config = server_config(LOCALHOST, b"http/1.1");
        let front = front_on(listener, move |socket| {
            calls.fetch_add(1, Ordering::SeqCst);
            serve_securely(&config, socket, &serve);
        });
        Self { front, called }
    }

    #[cfg(test)]
    pub(super) fn into_front(self) -> Front {
        self.front
    }

    pub fn url(&self) -> String {
        format!("https://localhost:{}", self.front.port)
    }

    /// How many connections came.
    pub fn called(&self) -> usize {
        self.called.load(Ordering::SeqCst)
    }
}

impl Tls {
    /// Trusts the test authority and nobody else.
    pub(crate) fn for_tests() -> Self {
        let mut roots = RootCertStore::empty();
        let authority = CertificateDer::from_slice(include_bytes!("testdata/ca.der"));
        roots.add(authority).expect("test authority");
        Self::trusting(roots).expect("tls")
    }
}

/// For `localhost`, and for `board.test`.
pub(super) const LOCALHOST: &[u8] = include_bytes!("testdata/localhost.der");
#[cfg(test)]
pub(super) const OTHER_NAME: &[u8] = include_bytes!("testdata/other-name.der");

pub(super) struct Front {
    pub(super) port: u16,
}

#[cfg(test)]
impl Front {
    pub(super) fn url(&self) -> LinkUrl {
        LinkUrl::parse(&format!("https://localhost:{}", self.port)).expect("url")
    }
}

/// Listens on the address that a dial to `localhost` tries first. Windows takes two seconds to
/// refuse one that nobody listens on.
pub(super) fn on_localhost() -> TcpListener {
    TcpListener::bind("localhost:0").expect("bind")
}

/// Listen on loopback and give each connection to `serve`, on a thread of its own.
#[cfg(test)]
pub(super) fn plain_front(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> Front {
    front_on(on_localhost(), serve)
}

fn front_on(listener: TcpListener, serve: impl Fn(TcpStream) + Send + Sync + 'static) -> Front {
    let port = listener.local_addr().expect("address").port();
    let serve = Arc::new(serve);
    thread::spawn(move || {
        for socket in listener.incoming() {
            let (socket, serve) = (socket.expect("accept"), Arc::clone(&serve));
            thread::spawn(move || serve(socket));
        }
    });
    Front { port }
}

#[cfg(test)]
pub(super) fn secure_front(serve: impl Fn(Streams) + Send + Sync + 'static) -> Front {
    secure_front_with(LOCALHOST, b"http/1.1", serve)
}

#[cfg(test)]
pub(super) fn secure_front_with(
    certificate: &'static [u8],
    protocol: &[u8],
    serve: impl Fn(Streams) + Send + Sync + 'static,
) -> Front {
    let config = server_config(certificate, protocol);
    plain_front(move |socket| serve_securely(&config, socket, &serve))
}

fn serve_securely(config: &Arc<ServerConfig>, mut socket: TcpStream, serve: &impl Fn(Streams)) {
    let mut session = ServerConnection::new(Arc::clone(config)).expect("session");
    while session.is_handshaking() {
        if session.complete_io(&mut socket).is_err() {
            return;
        }
    }
    serve(tls::split(session.into(), socket));
}

pub(super) fn server_config(certificate: &'static [u8], protocol: &[u8]) -> Arc<ServerConfig> {
    let certificate = CertificateDer::from_slice(certificate);
    let key = PrivatePkcs8KeyDer::from(&include_bytes!("testdata/key.der")[..]);
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(vec![certificate], PrivateKeyDer::Pkcs8(key))
            .expect("certificate");
    config.alpn_protocols = vec![protocol.to_vec()];
    Arc::new(config)
}

/// Pass everything on to loopback `port` and back, until either side ends.
pub(super) fn pass_on(streams: Streams, port: u16) {
    let backend = TcpStream::connect(("127.0.0.1", port)).expect("backend");
    let mut backend = Socket::new(backend);
    let mut up = backend.clone();
    let (mut reader, mut writer) = (streams.reader, streams.writer);
    let upwards = thread::spawn(move || {
        let _ = io::copy(&mut reader, &mut up);
        up.end();
    });
    let _ = io::copy(&mut backend, &mut writer);
    drop(writer);
    (streams.close)();
    upwards.join().expect("upwards");
}
