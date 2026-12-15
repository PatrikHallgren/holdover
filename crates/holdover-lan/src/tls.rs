//! TLS 1.3 with a pinned key. There is no certificate authority.

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Error, ServerConfig, ServerConnection,
    SignatureScheme, StreamOwned,
};
use sha2::{Digest, Sha256};
use x509_parser::certificate::X509Certificate;
use x509_parser::prelude::FromDer;

use crate::identity::Identity;

const MAX_FRAME: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanError {
    pub code: String,
    /// Addresses and ports that were tried, for the on-screen error. Empty
    /// when the failure has no dial list.
    pub detail: String,
}

impl LanError {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: String::new(),
        }
    }

    pub fn with_detail(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for LanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for LanError {}

pub fn install_crypto() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub fn spki_sha256(cert_der: &[u8]) -> Result<[u8; 32], LanError> {
    let (_, cert) = X509Certificate::from_der(cert_der).map_err(|_| LanError::new("tls"))?;
    let digest = Sha256::digest(cert.tbs_certificate.subject_pki.raw);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, LanError> {
    if text.len() % 2 != 0 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LanError::new("pair-invalid"));
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let hi = (bytes[index] as char).to_digit(16).unwrap();
        let lo = (bytes[index + 1] as char).to_digit(16).unwrap();
        out.push(((hi << 4) | lo) as u8);
        index += 2;
    }
    Ok(out)
}

#[derive(Debug)]
struct PinServer {
    pin: [u8; 32],
}

impl ServerCertVerifier for PinServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        match spki_sha256(end_entity.as_ref()) {
            Ok(spki) if spki == self.pin => Ok(ServerCertVerified::assertion()),
            _ => Err(Error::General("pair-pin".into())),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct AnyClient;

impl ClientCertVerifier for AnyClient {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        // The pairing code, or the pinned key checked after the handshake,
        // is what admits the peer. A certificate that does not parse is not
        // a key we can pin.
        spki_sha256(end_entity.as_ref()).map_err(|_| Error::General("tls".into()))?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    install_crypto();
    Arc::new(rustls::crypto::ring::default_provider())
}

fn cert_and_key(
    identity: &Identity,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), LanError> {
    let cert = CertificateDer::from(identity.cert_der());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der()));
    Ok((vec![cert], key))
}

pub fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>, LanError> {
    let (certs, key) = cert_and_key(identity)?;
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| LanError::new("tls"))?
        .with_client_cert_verifier(Arc::new(AnyClient))
        .with_single_cert(certs, key)
        .map_err(|_| LanError::new("tls"))?;
    Ok(Arc::new(config))
}

pub fn client_config(
    identity: &Identity,
    server_pin: [u8; 32],
) -> Result<Arc<ClientConfig>, LanError> {
    let (certs, key) = cert_and_key(identity)?;
    let config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| LanError::new("tls"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinServer { pin: server_pin }))
        .with_client_auth_cert(certs, key)
        .map_err(|_| LanError::new("tls"))?;
    Ok(Arc::new(config))
}

pub type ServerStream = StreamOwned<ServerConnection, std::net::TcpStream>;
pub type ClientStream = StreamOwned<ClientConnection, std::net::TcpStream>;

fn set_deadline_timeout(sock: &std::net::TcpStream, deadline: Instant) -> Result<(), LanError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(LanError::new("disconnected"));
    }
    let _ = sock.set_read_timeout(Some(remaining));
    let _ = sock.set_write_timeout(Some(remaining));
    Ok(())
}

pub fn accept_tls_until(
    tcp: std::net::TcpStream,
    config: Arc<ServerConfig>,
    deadline: Instant,
) -> Result<ServerStream, LanError> {
    let conn = ServerConnection::new(config).map_err(|_| LanError::new("tls"))?;
    let mut stream = StreamOwned::new(conn, tcp);
    while stream.conn.is_handshaking() {
        while stream.conn.wants_write() {
            set_deadline_timeout(&stream.sock, deadline)?;
            match stream.conn.write_tls(&mut stream.sock) {
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    return Err(LanError::new("disconnected"));
                }
                Err(_) => return Err(LanError::new("tls")),
            }
        }
        if !stream.conn.is_handshaking() {
            break;
        }
        if stream.conn.wants_read() {
            set_deadline_timeout(&stream.sock, deadline)?;
            match stream.conn.read_tls(&mut stream.sock) {
                Ok(0) => return Err(LanError::new("tls")),
                Ok(_) => {
                    stream
                        .conn
                        .process_new_packets()
                        .map_err(|_| LanError::new("tls"))?;
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    return Err(LanError::new("disconnected"));
                }
                Err(_) => return Err(LanError::new("tls")),
            }
        }
    }
    while stream.conn.wants_write() {
        set_deadline_timeout(&stream.sock, deadline)?;
        match stream.conn.write_tls(&mut stream.sock) {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                return Err(LanError::new("disconnected"));
            }
            Err(_) => return Err(LanError::new("tls")),
        }
    }
    if stream.conn.peer_certificates().is_none() {
        return Err(LanError::new("tls"));
    }
    Ok(stream)
}

pub fn connect_tls(
    tcp: std::net::TcpStream,
    identity: &Identity,
    server_pin: [u8; 32],
) -> Result<ClientStream, LanError> {
    let name = ServerName::try_from("holdover.local").map_err(|_| LanError::new("tls"))?;
    let conn = ClientConnection::new(client_config(identity, server_pin)?, name)
        .map_err(|_| LanError::new("tls"))?;
    let mut stream = StreamOwned::new(conn, tcp);
    stream
        .conn
        .complete_io(&mut stream.sock)
        .map_err(|err| handshake_error(&err))?;
    Ok(stream)
}

/// A verifier rejection is a pin mismatch. Every other handshake failure
/// (a reset, a timeout, an alert) stays `tls`, so the phone does not call
/// a dropped socket a different device.
fn handshake_error(err: &std::io::Error) -> LanError {
    let mut text = err.to_string();
    let mut source = std::error::Error::source(err);
    let mut guard = 0;
    while let Some(inner) = source {
        if guard > 8 {
            break;
        }
        guard += 1;
        text.push(' ');
        text.push_str(&inner.to_string());
        source = std::error::Error::source(inner);
    }
    if text.contains("pair-pin") {
        LanError::new("pair-pin")
    } else {
        LanError::new("tls")
    }
}

pub fn peer_spki_of(certs: Option<&[CertificateDer<'_>]>) -> Result<[u8; 32], LanError> {
    let cert = certs
        .and_then(|items| items.first())
        .ok_or_else(|| LanError::new("tls"))?;
    spki_sha256(cert.as_ref())
}

pub fn write_json(stream: &mut impl Write, value: &serde_json::Value) -> Result<(), LanError> {
    let bytes = serde_json::to_vec(value).map_err(|_| LanError::new("corrupt"))?;
    if bytes.len() > MAX_FRAME {
        return Err(LanError::new("too-large"));
    }
    let len = (bytes.len() as u32).to_be_bytes();
    stream
        .write_all(&len)
        .map_err(|_| LanError::new("disconnected"))?;
    stream
        .write_all(&bytes)
        .map_err(|_| LanError::new("disconnected"))?;
    stream.flush().map_err(|_| LanError::new("disconnected"))?;
    Ok(())
}

pub fn read_json(stream: &mut impl Read) -> Result<serde_json::Value, LanError> {
    read_json_limit(stream, MAX_FRAME)
}

pub fn read_json_limit(
    stream: &mut impl Read,
    max_bytes: usize,
) -> Result<serde_json::Value, LanError> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|_| LanError::new("disconnected"))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(LanError::new("corrupt"));
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    let read = stream
        .take(len as u64)
        .read_to_end(&mut buf)
        .map_err(|_| LanError::new("disconnected"))?;
    if read != len {
        return Err(LanError::new("disconnected"));
    }
    serde_json::from_slice(&buf).map_err(|_| LanError::new("corrupt"))
}

fn read_exact_until(
    stream: &mut ServerStream,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<(), LanError> {
    let mut offset = 0;
    while offset < buf.len() {
        set_deadline_timeout(&stream.sock, deadline)?;
        match stream.read(&mut buf[offset..]) {
            Ok(0) => return Err(LanError::new("disconnected")),
            Ok(n) => offset += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(LanError::new("disconnected")),
        }
    }
    Ok(())
}

pub fn read_json_limit_until(
    stream: &mut ServerStream,
    max_bytes: usize,
    deadline: Instant,
) -> Result<serde_json::Value, LanError> {
    let mut len_buf = [0u8; 4];
    read_exact_until(stream, &mut len_buf, deadline)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(LanError::new("corrupt"));
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    let mut chunk = [0u8; 8192];
    while buf.len() < len {
        let want = (len - buf.len()).min(chunk.len());
        read_exact_until(stream, &mut chunk[..want], deadline)?;
        buf.extend_from_slice(&chunk[..want]);
    }
    serde_json::from_slice(&buf).map_err(|_| LanError::new("corrupt"))
}

fn read_exact_poll(
    stream: &mut ClientStream,
    buf: &mut [u8],
    deadline: Instant,
    poll: Duration,
    stop: &AtomicBool,
) -> Result<(), LanError> {
    let mut offset = 0;
    while offset < buf.len() {
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(LanError::new("disconnected"));
        }
        let _ = stream.sock.set_read_timeout(Some(remaining.min(poll)));
        match stream.read(&mut buf[offset..]) {
            Ok(0) => return Err(LanError::new("disconnected")),
            Ok(n) => offset += n,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::Interrupted | ErrorKind::TimedOut | ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return Err(LanError::new("disconnected")),
        }
    }
    Ok(())
}

pub fn read_json_poll(
    stream: &mut ClientStream,
    deadline: Instant,
    poll: Duration,
    stop: &AtomicBool,
) -> Result<serde_json::Value, LanError> {
    let mut len_buf = [0u8; 4];
    read_exact_poll(stream, &mut len_buf, deadline, poll, stop)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME {
        return Err(LanError::new("corrupt"));
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    let mut chunk = [0u8; 8192];
    while buf.len() < len {
        let want = (len - buf.len()).min(chunk.len());
        read_exact_poll(stream, &mut chunk[..want], deadline, poll, stop)?;
        buf.extend_from_slice(&chunk[..want]);
    }
    serde_json::from_slice(&buf).map_err(|_| LanError::new("corrupt"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

pub fn token_hash(token: &str) -> [u8; 32] {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

#[allow(deprecated)]
pub fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    ring::constant_time::verify_slices_are_equal(left, right).is_ok()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{ct_eq, read_json_limit, write_json};

    #[test]
    fn read_json_limit_rejects_oversized_and_truncated_frames() {
        let mut wire = Vec::new();
        write_json(&mut wire, &serde_json::json!({"t": "hello"})).unwrap();
        let val = read_json_limit(&mut Cursor::new(&wire), 1024).unwrap();
        assert_eq!(val["t"], "hello");

        let err = read_json_limit(&mut Cursor::new(&wire), 4).unwrap_err();
        assert_eq!(err.code, "corrupt");

        // Large declared length with truncated body must fail with disconnected, not OOM.
        let mut fake = Vec::new();
        fake.extend_from_slice(&(16 * 1024 * 1024u32).to_be_bytes());
        fake.extend_from_slice(b"short");
        let err = read_json_limit(&mut Cursor::new(&fake), 32 * 1024 * 1024).unwrap_err();
        assert_eq!(err.code, "disconnected");
    }

    #[test]
    fn ct_eq_matches_slices() {
        assert!(ct_eq(b"secret", b"secret"));
        assert!(!ct_eq(b"secret", b"secreT"));
        assert!(!ct_eq(b"secret", b"sec"));
    }

    #[test]
    fn write_json_rejects_oversized_payload_with_too_large() {
        let mut sink = Vec::new();
        let big = serde_json::json!({ "pad": "x".repeat(super::MAX_FRAME) });
        let err = write_json(&mut sink, &big).unwrap_err();
        assert_eq!(err.code, "too-large");
    }

    #[test]
    fn accept_tls_until_enforces_deadline_against_slow_loris() {
        use std::io::Write;
        use std::net::{TcpListener, TcpStream};
        use std::thread;
        use std::time::{Duration, Instant};

        let server_id = crate::identity::new_identity("srv", "Server").unwrap();
        let config = super::server_config(&server_id).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let client = thread::spawn(move || {
            let mut tcp = TcpStream::connect(addr).unwrap();
            // Valid TLS record header (0x16 0x03 0x01, length 512) followed by slow trickle.
            let header = [0x16u8, 0x03, 0x01, 0x02, 0x00];
            let _ = tcp.write_all(&header);
            for _ in 0..30 {
                thread::sleep(Duration::from_millis(40));
                if tcp.write_all(&[0x01]).is_err() {
                    break;
                }
            }
        });

        let (tcp, _) = listener.accept().unwrap();
        let started = Instant::now();
        let err =
            super::accept_tls_until(tcp, config, started + Duration::from_millis(200)).unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(err.code, "disconnected");
        assert!(
            elapsed < Duration::from_millis(800),
            "slow-loris TLS handshake exceeded deadline: {elapsed:?}"
        );
        let _ = client.join();
    }

    #[test]
    fn read_json_limit_until_enforces_deadline_against_slow_loris() {
        use std::io::Write;
        use std::net::{TcpListener, TcpStream};
        use std::thread;
        use std::time::{Duration, Instant};

        let server_id = crate::identity::new_identity("srv", "Server").unwrap();
        let client_id = crate::identity::new_identity("cli", "Client").unwrap();
        let config = super::server_config(&server_id).unwrap();
        let pin = server_id.spki;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let client = thread::spawn(move || {
            let tcp = TcpStream::connect(addr).unwrap();
            let mut tls = super::connect_tls(tcp, &client_id, pin).unwrap();
            let payload = br#"{"t":"sync-hello","schema":1,"device_id":"cli"}"#;
            let len = (payload.len() as u32).to_be_bytes();
            let _ = tls.write_all(&len);
            let _ = tls.flush();
            for byte in payload {
                thread::sleep(Duration::from_millis(40));
                if tls.write_all(&[*byte]).is_err() || tls.flush().is_err() {
                    break;
                }
            }
        });

        let (tcp, _) = listener.accept().unwrap();
        let mut server_tls =
            super::accept_tls_until(tcp, config, Instant::now() + Duration::from_secs(2)).unwrap();
        let started = Instant::now();
        let err = super::read_json_limit_until(
            &mut server_tls,
            1024,
            started + Duration::from_millis(200),
        )
        .unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(err.code, "disconnected");
        assert!(
            elapsed < Duration::from_millis(800),
            "slow-loris hello read exceeded deadline: {elapsed:?}"
        );
        let _ = client.join();
    }
}
