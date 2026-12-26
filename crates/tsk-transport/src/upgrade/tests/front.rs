//! What stands in for `tailscale serve`: it ends TLS for `localhost` and hands on the stream.
//! The key in `testdata/` is public. Only [`Tls::for_tests`] trusts the authority behind it.

use std::net::{Shutdown, TcpListener};
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{RootCertStore, ServerConfig, ServerConnection};

use super::*;

impl Tls {
    /// Trusts the test authority and nobody else.
    pub(crate) fn for_tests() -> Self {
        let mut roots = RootCertStore::empty();
        let authority = CertificateDer::from_slice(include_bytes!("../testdata/ca.der"));
        roots.add(authority).expect("test authority");
        Self::trusting(roots).expect("tls")
    }
}

/// For `localhost`, and for `board.test`.
pub(super) const LOCALHOST: &[u8] = include_bytes!("../testdata/localhost.der");
pub(super) const OTHER_NAME: &[u8] = include_bytes!("../testdata/other-name.der");

pub(super) struct Front {
    pub(super) port: u16,
}

impl Front {
    pub(super) fn url(&self) -> LinkUrl {
        LinkUrl::parse(&format!("https://localhost:{}", self.port)).expect("url")
    }
}

/// Listen on loopback and give each connection to `serve`, on a thread of its own.
pub(super) fn plain_front(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> Front {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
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

pub(super) fn secure_front(serve: impl Fn(Streams) + Send + Sync + 'static) -> Front {
    secure_front_with(LOCALHOST, b"http/1.1", serve)
}

pub(super) fn secure_front_with(
    certificate: &'static [u8],
    protocol: &[u8],
    serve: impl Fn(Streams) + Send + Sync + 'static,
) -> Front {
    let certificate = CertificateDer::from_slice(certificate);
    let key = PrivatePkcs8KeyDer::from(&include_bytes!("../testdata/key.der")[..]);
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(vec![certificate], PrivateKeyDer::Pkcs8(key))
            .expect("certificate");
    config.alpn_protocols = vec![protocol.to_vec()];
    let config = Arc::new(config);
    plain_front(move |mut socket| {
        let mut session = ServerConnection::new(Arc::clone(&config)).expect("session");
        while session.is_handshaking() {
            if session.complete_io(&mut socket).is_err() {
                return;
            }
        }
        serve(tls::split(session.into(), socket).expect("split"));
    })
}

/// Pass everything on to loopback `port` and back, until either side ends.
pub(super) fn pass_on(streams: Streams, port: u16) {
    let backend = TcpStream::connect(("127.0.0.1", port)).expect("backend");
    let up = backend.try_clone().expect("clone");
    let (mut reader, mut writer) = (streams.reader, streams.writer);
    let upwards = thread::spawn(move || {
        let _ = io::copy(&mut reader, &mut &up);
        let _ = up.shutdown(Shutdown::Both);
    });
    let _ = io::copy(&mut &backend, &mut writer);
    drop(writer);
    (streams.close)();
    upwards.join().expect("upwards");
}
