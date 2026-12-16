//! Pairing and one sync at a time. The database is not touched until both
//! sides agree to commit.

mod blobs;
mod pair;
mod sync;
mod wire;

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use holdover_core::{is_deleted, LanCommit, Stamped, SyncBase, SyncRecord, LAN_SCHEMA};

use crate::tls::LanError;

pub use pair::{join_pair, join_pair_with, join_pair_with_stop, PairWait, Pending};
pub use sync::{
    open_sync, open_sync_many, open_sync_many_with_stop, AcceptedSync, ClientSync, ListenerDoor,
    StreamAbort, SyncListener,
};
pub use wire::preview_value;

pub const PREVIEW_WAIT: Duration = Duration::from_secs(600);

/// How long a sync may take to reach a preview or a visible error.
pub const SYNC_HANDSHAKE: Duration = Duration::from_secs(12);

/// Maximum size of the initial unauthenticated hello frame.
pub(super) const PRE_AUTH_MAX_FRAME: usize = 16 * 1024;

pub trait Catalog {
    fn schema(&self) -> i64 {
        LAN_SCHEMA
    }
    fn device_id(&self) -> &str;
    fn library(&self) -> Result<Library, LanError>;
    fn blob(&self, hash: &str) -> Result<Option<Vec<u8>>, LanError>;
    /// Re-check whether the remote peer's SPKI pin is still paired immediately
    /// before committing changes. Defaults to true for in-memory test catalogs.
    fn is_authorized(&self, _peer_spki: &[u8; 32]) -> bool {
        true
    }
    fn apply(
        &mut self,
        commit: &LanCommit,
        blobs: &[(String, Vec<u8>)],
        include_location: bool,
    ) -> Result<(), LanError>;
}

#[derive(Clone, Debug)]
pub struct Library {
    pub records: Vec<Stamped>,
    pub bases: BTreeMap<String, SyncBase>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub device_id: String,
    pub name: String,
    pub spki_hex: String,
    pub spki: [u8; 32],
    pub host: String,
    pub port: u16,
}

pub(super) fn socket_for(host: &str, port: u16) -> Option<SocketAddr> {
    let text = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    text.parse().ok()
}

pub(super) fn stream_is_tailscale(stream: &TcpStream) -> bool {
    match stream.peer_addr() {
        Ok(addr) => match addr.ip() {
            IpAddr::V4(ip) => crate::discover::is_tailscale(&ip.to_string()),
            IpAddr::V6(_) => false,
        },
        Err(_) => false,
    }
}

pub(super) fn accept_one(listener: &TcpListener, timeout: Duration) -> Result<TcpStream, LanError> {
    listener
        .set_nonblocking(true)
        .map_err(|_| LanError::new("disconnected"))?;
    let start = Instant::now();
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if start.elapsed() > timeout {
                    return Err(LanError::new("disconnected"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return Err(LanError::new("disconnected")),
        }
    };
    stream
        .set_nonblocking(false)
        .map_err(|_| LanError::new("disconnected"))?;
    // The accept wait is short so a cancelled listen can stop. The sync itself
    // stays open long enough for a person to read the preview.
    stream
        .set_read_timeout(Some(PREVIEW_WAIT))
        .map_err(|_| LanError::new("disconnected"))?;
    stream
        .set_write_timeout(Some(PREVIEW_WAIT))
        .map_err(|_| LanError::new("disconnected"))?;
    Ok(stream)
}

pub(super) fn dial(addr: SocketAddr, timeout: Duration) -> Result<TcpStream, LanError> {
    let stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|_| LanError::new("disconnected"))?;
    stream.set_read_timeout(Some(PREVIEW_WAIT)).ok();
    stream.set_write_timeout(Some(PREVIEW_WAIT)).ok();
    Ok(stream)
}

#[allow(dead_code)]
fn _deleted(record: &SyncRecord) -> bool {
    is_deleted(record)
}

#[cfg(test)]
mod tests {
    use super::blobs::{parse_asked_hashes, recv_blobs};
    use super::socket_for;
    use crate::tls::write_json;

    #[test]
    fn serve_one_previews_the_initiator_library_first() {
        let source = include_str!("sync.rs");
        let serve = source.split("fn serve<C: Catalog>").nth(1).expect("serve");
        let body = serve
            .split("fn open_sync_connected")
            .next()
            .unwrap_or(serve);
        assert!(
            body.contains(
                "lan_preview(&remote.records, &local.records, &remote.bases, &local.bases)"
            ),
            "swapping these arguments would make keep-mine mean the other library"
        );
        assert!(
            !body.contains(
                "lan_preview(&local.records, &remote.records, &local.bases, &remote.bases)"
            ),
            "serve_one must not preview its own library first"
        );
    }

    #[test]
    fn an_ipv6_host_is_bracketed_before_the_port() {
        let addr = socket_for("::1", 9).expect("address");
        assert!(addr.is_ipv6());
        assert_eq!(addr.port(), 9);
        assert_eq!(socket_for("127.0.0.1", 443).unwrap().port(), 443);
        assert!(socket_for("not a host", 1).is_none());
    }

    #[test]
    fn parse_asked_hashes_rejects_unreferenced_and_deduplicates() {
        use std::collections::BTreeSet;
        let allowed = BTreeSet::from(["aaa".to_string(), "bbb".to_string()]);
        let msg = serde_json::json!({"t": "need", "hashes": ["aaa", "aaa", "bbb"]});
        let parsed = parse_asked_hashes(&msg, &allowed).unwrap();
        assert_eq!(parsed, vec!["aaa", "bbb"]);

        let bad = serde_json::json!({"t": "need", "hashes": ["aaa", "unreferenced"]});
        assert_eq!(parse_asked_hashes(&bad, &allowed).unwrap_err().code, "blob");
    }

    #[test]
    fn recv_blobs_rejects_missing_or_unrequested_blobs() {
        use std::io::Cursor;
        let mut wire = Vec::new();
        write_json(&mut wire, &serde_json::json!({"t": "blobs-done"})).unwrap();
        let err = recv_blobs(&mut Cursor::new(&wire), &["missing-hash".to_string()]).unwrap_err();
        assert_eq!(err.code, "blob");

        let ok = recv_blobs(&mut Cursor::new(&wire), &[]).unwrap();
        assert!(ok.is_empty());
    }

    #[test]
    fn blob_exchange_enforces_count_chunk_and_total_byte_caps() {
        use std::collections::BTreeSet;
        use std::io::Cursor;

        use super::blobs::{recv_blobs_with_limits, MAX_BLOBS};
        use crate::tls::sha256_hex;

        // 1. Asking for more than MAX_BLOBS hashes is rejected.
        let hashes: Vec<String> = (0..=MAX_BLOBS).map(|i| format!("h{i:04}")).collect();
        let allowed: BTreeSet<String> = hashes.iter().cloned().collect();
        let ask = serde_json::json!({"t": "need", "hashes": hashes});
        assert_eq!(parse_asked_hashes(&ask, &allowed).unwrap_err().code, "blob");

        // 2. Receiving more than max_blobs expected hashes is rejected.
        let mut done_wire = Vec::new();
        write_json(&mut done_wire, &serde_json::json!({"t": "blobs-done"})).unwrap();
        let err = recv_blobs_with_limits(
            &mut Cursor::new(&done_wire),
            &["a".into(), "b".into(), "c".into()],
            2,
            1024,
            256,
        )
        .unwrap_err();
        assert_eq!(err.code, "blob");

        // 3. A chunk whose decoded size exceeds max_chunk_bytes is rejected.
        let pdf_a = b"%PDF-1.4 oversized chunk".to_vec();
        let hash_a = sha256_hex(&pdf_a);
        let mut chunk_wire = Vec::new();
        write_json(
            &mut chunk_wire,
            &serde_json::json!({
                "t": "blob-chunk",
                "hash": hash_a,
                "b64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pdf_a),
                "final": true,
            }),
        )
        .unwrap();
        write_json(&mut chunk_wire, &serde_json::json!({"t": "blobs-done"})).unwrap();
        let err = recv_blobs_with_limits(
            &mut Cursor::new(&chunk_wire),
            std::slice::from_ref(&hash_a),
            10,
            1024,
            8,
        )
        .unwrap_err();
        assert_eq!(err.code, "blob");

        // 4. Total buffered bytes across multiple blobs exceeding max_total_bytes is rejected.
        let pdf_b = b"%PDF-1.4 second blob here".to_vec();
        let hash_b = sha256_hex(&pdf_b);
        let mut multi_wire = Vec::new();
        for (h, bytes) in [(&hash_a, &pdf_a), (&hash_b, &pdf_b)] {
            write_json(
                &mut multi_wire,
                &serde_json::json!({
                    "t": "blob-chunk",
                    "hash": h,
                    "b64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
                    "final": true,
                }),
            )
            .unwrap();
        }
        write_json(&mut multi_wire, &serde_json::json!({"t": "blobs-done"})).unwrap();
        // Total is pdf_a.len() + pdf_b.len() (49 bytes); cap at 30 bytes.
        let err = recv_blobs_with_limits(
            &mut Cursor::new(&multi_wire),
            &[hash_a.clone(), hash_b.clone()],
            10,
            30,
            64,
        )
        .unwrap_err();
        assert_eq!(err.code, "blob");

        // Same wire succeeds when total cap is sufficient.
        let ok = recv_blobs_with_limits(
            &mut Cursor::new(&multi_wire),
            &[hash_a, hash_b],
            10,
            128,
            64,
        )
        .unwrap();
        assert_eq!(ok.len(), 2);
    }

    #[test]
    fn wire_library_round_trips_base_seen_and_devices() {
        use super::{wire, Library};
        use holdover_core::{SeenRevision, SyncBase};
        use std::collections::BTreeMap;
        let mut bases = BTreeMap::new();
        bases.insert(
            "r1".to_string(),
            SyncBase {
                device_id: "desk".to_string(),
                revision: 2,
                updated_at: "2026-11-01T00:00:02.000Z".to_string(),
                deleted: false,
                devices: vec!["phone".to_string()],
                seen: vec![SeenRevision {
                    device_id: "phone".to_string(),
                    revision: 2,
                    updated_at: "2026-11-01T00:00:03.000Z".to_string(),
                    deleted: false,
                }],
                fields: BTreeMap::new(),
            },
        );
        let lib = Library {
            records: Vec::new(),
            bases: bases.clone(),
        };
        let encoded = wire::library_value(&lib);
        let decoded = wire::parse_library(&encoded).unwrap();
        let base = decoded.bases.get("r1").expect("r1 base");
        assert_eq!(base.devices, vec!["phone".to_string()]);
        assert_eq!(base.seen, bases["r1"].seen);
    }
}
