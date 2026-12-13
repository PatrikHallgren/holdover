//! Pairing and one sync at a time. The database is not touched until both
//! sides agree to commit.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use holdover_core::{
    is_deleted, lan_commit, lan_preview, record_value, referenced_blobs, strip_private, FieldStamp,
    LanChoice, LanCommit, LanPreview, MergeStatus, Stamped, SyncBase, SyncRecord, LAN_SCHEMA,
    RECORD_KINDS,
};
use serde_json::{json, Map, Value};

use crate::discover::{bind_listener, bind_tailscale_listener};
use crate::identity::{make_offer, pin_from_hex, Identity, Offer};
use crate::tls::{
    accept_tls, connect_tls, ct_eq, hex_encode, peer_spki_of, read_json, read_json_limit,
    server_config, sha256_hex, token_hash, write_json, ClientStream, LanError, ServerStream,
};

pub const PREVIEW_WAIT: Duration = Duration::from_secs(600);

/// How long a sync may take to reach a preview or a visible error.
pub const SYNC_HANDSHAKE: Duration = Duration::from_secs(12);

/// Maximum size of the initial unauthenticated hello frame.
const PRE_AUTH_MAX_FRAME: usize = 16 * 1024;

/// Maximum raw size of a single synced attachment (matches bundle MAX_ENTRY).
const MAX_BLOB_BYTES: usize = 32 * 1024 * 1024;

/// Raw bytes per blob chunk frame (4 MiB raw -> ~5.3 MiB base64, well under MAX_FRAME).
const BLOB_CHUNK_BYTES: usize = 4 * 1024 * 1024;

pub trait Catalog {
    fn schema(&self) -> i64 {
        LAN_SCHEMA
    }
    fn device_id(&self) -> &str;
    fn library(&self) -> Result<Library, LanError>;
    fn blob(&self, hash: &str) -> Result<Option<Vec<u8>>, LanError>;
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

pub struct PairWait {
    listener: TcpListener,
    identity: Identity,
    offer: Offer,
    consumed: Arc<AtomicBool>,
    config: Arc<rustls::ServerConfig>,
    tailscale_only: bool,
}

pub struct Pending {
    stream: ServerStream,
    device_id: String,
    name: String,
    spki: [u8; 32],
    host: String,
    hosts: Vec<String>,
    consumed: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
}

impl PairWait {
    pub fn start(
        identity: Identity,
        hosts: Vec<String>,
        now: u64,
    ) -> Result<(Self, Offer), LanError> {
        Self::start_on(identity, hosts, now, 0)
    }

    pub fn start_on(
        identity: Identity,
        hosts: Vec<String>,
        now: u64,
        preferred_port: u16,
    ) -> Result<(Self, Offer), LanError> {
        let (listener, port) = bind_listener(preferred_port)?;
        let offer = make_offer(&identity, port, hosts, now);
        let config = server_config(&identity)?;
        Ok((
            Self {
                listener,
                identity,
                offer: offer.clone(),
                consumed: Arc::new(AtomicBool::new(false)),
                config,
                tailscale_only: false,
            },
            offer,
        ))
    }

    /// Drop TCP connections that are not from 100.64.0.0/10 before the handshake.
    pub fn accept_tailscale_only(&mut self) {
        self.tailscale_only = true;
    }

    pub fn offer(&self) -> &Offer {
        &self.offer
    }

    pub fn device_name(&self) -> &str {
        &self.identity.name
    }

    pub fn device_id(&self) -> &str {
        &self.identity.device_id
    }

    pub fn port(&self) -> u16 {
        self.offer.port
    }

    pub fn next(&mut self, now: u64, timeout: Duration) -> Result<Pending, LanError> {
        let stream = accept_one(&self.listener, timeout)?;
        if self.tailscale_only && !stream_is_tailscale(&stream) {
            drop(stream);
            return Err(LanError::new("not-tailscale"));
        }
        // A socket that never starts TLS must not sit here for the whole
        // accept wait. The phone may have another address connected.
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|_| LanError::new("disconnected"))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .map_err(|_| LanError::new("disconnected"))?;
        let mut tls = accept_tls(stream, self.config.clone()).map_err(|err| {
            if err.code == "tls" {
                LanError::new("tls")
            } else {
                err
            }
        })?;
        let peer = peer_spki_of(tls.conn.peer_certificates())?;
        let hello = read_json_limit(&mut tls, PRE_AUTH_MAX_FRAME)?;
        if hello.get("t").and_then(Value::as_str) != Some("pair-hello") {
            write_json(
                &mut tls,
                &json!({"t": "pair-reject", "code": "pair-invalid"}),
            )?;
            return Err(LanError::new("pair-invalid"));
        }
        let schema = hello.get("schema").and_then(Value::as_i64).unwrap_or(0);
        if schema > LAN_SCHEMA {
            refuse(&mut tls, "schema-newer")?;
            return Err(LanError::new("schema-newer"));
        }
        if schema < LAN_SCHEMA {
            refuse(&mut tls, "schema-older")?;
            return Err(LanError::new("schema-older"));
        }
        let token = hello.get("token").and_then(Value::as_str).unwrap_or("");
        let hash = token_hash(token);
        let expected = token_hash(&self.offer.token);
        if self.consumed.load(Ordering::SeqCst) && ct_eq(&hash, &expected) {
            refuse(&mut tls, "pair-replayed")?;
            return Err(LanError::new("pair-replayed"));
        }
        if !ct_eq(&hash, &expected) {
            refuse(&mut tls, "pair-invalid")?;
            return Err(LanError::new("pair-invalid"));
        }
        if now >= self.offer.expires {
            refuse(&mut tls, "pair-expired")?;
            return Err(LanError::new("pair-expired"));
        }
        let device_id = hello
            .get("device_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = hello
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if device_id.is_empty() || name.trim().is_empty() {
            refuse(&mut tls, "pair-invalid")?;
            return Err(LanError::new("pair-invalid"));
        }
        let host = tls
            .sock
            .peer_addr()
            .map(|addr| addr.ip().to_string())
            .unwrap_or_default();
        let _ = tls.sock.set_read_timeout(Some(PREVIEW_WAIT));
        let _ = tls.sock.set_write_timeout(Some(PREVIEW_WAIT));
        let hosts = announced_hosts(hello.get("hosts"));
        Ok(Pending {
            stream: tls,
            device_id,
            name,
            spki: peer,
            host,
            hosts,
            consumed: self.consumed.clone(),
            busy: Arc::new(AtomicBool::new(false)),
        })
    }
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending")
            .field("device_id", &self.device_id)
            .field("name", &self.name)
            .field("fingerprint", &self.fingerprint())
            .finish()
    }
}

impl Pending {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn fingerprint(&self) -> String {
        hex_encode(&self.spki)
    }

    pub fn client_hosts(&self) -> &[String] {
        &self.hosts
    }

    pub fn accept_with(mut self, server_name: &str, server_device: &str) -> Result<Peer, LanError> {
        write_json(
            &mut self.stream,
            &json!({
                "t": "pair-accept",
                "device_id": server_device,
                "name": server_name,
                "schema": LAN_SCHEMA,
            }),
        )?;
        let ack = read_json(&mut self.stream)?;
        if ack.get("t").and_then(Value::as_str) != Some("pair-ack") {
            return Err(LanError::new("disconnected"));
        }
        self.consumed.store(true, Ordering::SeqCst);
        Ok(Peer {
            device_id: std::mem::take(&mut self.device_id),
            name: std::mem::take(&mut self.name),
            spki_hex: hex_encode(&self.spki),
            spki: self.spki,
            host: std::mem::take(&mut self.host),
            port: 0,
        })
    }

    pub fn reject(mut self) -> Result<(), LanError> {
        self.consumed.store(true, Ordering::SeqCst);
        write_json(&mut self.stream, &json!({"t": "pair-denied"}))?;
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.consumed.load(Ordering::SeqCst) {
            self.busy.store(false, Ordering::SeqCst);
        }
    }
}

pub fn join_pair(
    identity: &Identity,
    offer: &Offer,
    now: u64,
    timeout: Duration,
) -> Result<Peer, LanError> {
    join_pair_with(identity, offer, now, timeout, |_| {})
}

/// `progress` receives `reaching` while addresses are tried and `awaiting`
/// after the pinned session is up and the other side has yet to accept.
pub fn join_pair_with(
    identity: &Identity,
    offer: &Offer,
    now: u64,
    timeout: Duration,
    mut progress: impl FnMut(&str),
) -> Result<Peer, LanError> {
    if offer.schema > LAN_SCHEMA {
        return Err(LanError::new("schema-newer"));
    }
    if offer.schema < LAN_SCHEMA {
        return Err(LanError::new("schema-older"));
    }
    if now >= offer.expires {
        return Err(LanError::new("pair-expired"));
    }
    let pin = pin_from_hex(&offer.spki_hex)?;
    progress("reaching");
    let mut last = LanError::new("pair-unreachable");
    let (tx, rx) = mpsc::channel();
    let mut started = 0u32;
    for host in &offer.hosts {
        let Some(addr) = socket_for(host, offer.port) else {
            continue;
        };
        started += 1;
        let tx = tx.clone();
        let host = host.clone();
        thread::spawn(move || {
            if let Ok(stream) = TcpStream::connect_timeout(&addr, timeout) {
                let _ = stream.set_read_timeout(Some(PREVIEW_WAIT));
                let _ = stream.set_write_timeout(Some(PREVIEW_WAIT));
                let _ = tx.send((host, stream));
            }
        });
    }
    drop(tx);
    if started == 0 {
        return Err(LanError::new("pair-unreachable"));
    }
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let (host, stream) = match rx.recv_timeout(remaining) {
            Ok(item) => item,
            Err(_) => break,
        };
        match pair_on_stream(stream, identity, offer, pin, &host, &mut progress) {
            Ok(peer) => return Ok(peer),
            Err(err) if matches!(err.code.as_str(), "tls" | "pair-pin" | "disconnected") => {
                last = err;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last)
}

fn announced_hosts(value: Option<&Value>) -> Vec<String> {
    let mut hosts = Vec::new();
    let Some(list) = value.and_then(Value::as_array) else {
        return hosts;
    };
    for item in list.iter().take(8) {
        let Some(text) = item.as_str() else {
            continue;
        };
        let Ok(addr) = text.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if addr.is_unspecified() || addr.is_broadcast() || addr.is_link_local() {
            continue;
        }
        let text = addr.to_string();
        if !hosts.contains(&text) {
            hosts.push(text);
        }
    }
    crate::discover::sort_hosts(&mut hosts);
    hosts
}

fn socket_for(host: &str, port: u16) -> Option<SocketAddr> {
    let text = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    text.parse().ok()
}

fn pair_on_stream(
    stream: TcpStream,
    identity: &Identity,
    offer: &Offer,
    pin: [u8; 32],
    host: &str,
    progress: &mut impl FnMut(&str),
) -> Result<Peer, LanError> {
    // The handshake is short. The wait after the hello is the other person
    // reading the request and pressing Accept.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));
    let mut tls = connect_tls(stream, identity, pin)?;
    write_json(
        &mut tls,
        &json!({
            "t": "pair-hello",
            "token": offer.token,
            "schema": LAN_SCHEMA,
            "device_id": identity.device_id,
            "name": identity.name,
            "hosts": crate::discover::tailscale_hosts(),
        }),
    )?;
    let _ = tls.sock.set_read_timeout(Some(PREVIEW_WAIT));
    let _ = tls.sock.set_write_timeout(Some(PREVIEW_WAIT));
    progress("awaiting");
    let reply = read_json(&mut tls)?;
    let kind = reply.get("t").and_then(Value::as_str).unwrap_or("");
    if kind == "pair-reject" {
        return Err(LanError::new(
            reply
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("pair-invalid"),
        ));
    }
    if kind == "pair-denied" {
        return Err(LanError::new("pair-denied"));
    }
    if kind != "pair-accept" {
        return Err(LanError::new("disconnected"));
    }
    let schema = reply.get("schema").and_then(Value::as_i64).unwrap_or(0);
    if schema != LAN_SCHEMA {
        return Err(LanError::new(if schema > LAN_SCHEMA {
            "schema-newer"
        } else {
            "schema-older"
        }));
    }
    write_json(&mut tls, &json!({"t": "pair-ack"}))?;
    Ok(Peer {
        device_id: reply
            .get("device_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        name: reply
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&offer.name)
            .to_string(),
        spki_hex: offer.spki_hex.clone(),
        spki: pin,
        host: host.to_string(),
        port: offer.port,
    })
}

pub struct SyncListener {
    listener: TcpListener,
    door: Arc<ListenerDoor>,
    pub port: u16,
}

/// Shared TLS identity, pin list, and pairing token for the one listener.
/// `pair-start` updates this while the socket stays bound.
pub struct ListenerDoor {
    inner: Mutex<DoorInner>,
}

struct DoorInner {
    identity: Identity,
    config: Arc<rustls::ServerConfig>,
    pins: Vec<[u8; 32]>,
    pairing: Option<PairGate>,
    tailscale_only: bool,
}

struct PairGate {
    token: String,
    expires: u64,
    consumed: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
}

struct DoorSnap {
    identity: Identity,
    config: Arc<rustls::ServerConfig>,
    pins: Vec<[u8; 32]>,
    pairing: Option<PairGate>,
    tailscale_only: bool,
}

impl ListenerDoor {
    fn new(identity: Identity, config: Arc<rustls::ServerConfig>, pins: Vec<[u8; 32]>) -> Self {
        Self {
            inner: Mutex::new(DoorInner {
                identity,
                config,
                pins,
                pairing: None,
                tailscale_only: false,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DoorInner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Rebuild the server certificate from the saved identity before a code is shown.
    pub fn reload(&self, identity: Identity, pins: Vec<[u8; 32]>) -> Result<(), LanError> {
        let config = server_config(&identity)?;
        let mut door = self.lock();
        door.identity = identity;
        door.config = config;
        door.pins = pins;
        Ok(())
    }

    /// Publish a pairing token on the listener that is already bound.
    pub fn arm_pairing(&self, hosts: Vec<String>, port: u16, now: u64) -> Result<Offer, LanError> {
        let mut door = self.lock();
        let offer = make_offer(&door.identity, port, hosts, now);
        door.pairing = Some(PairGate {
            token: offer.token.clone(),
            expires: offer.expires,
            consumed: Arc::new(AtomicBool::new(false)),
            busy: Arc::new(AtomicBool::new(false)),
        });
        Ok(offer)
    }

    pub fn clear_pairing(&self) {
        self.lock().pairing = None;
    }

    pub fn set_tailscale_only(&self, on: bool) {
        self.lock().tailscale_only = on;
    }

    fn snapshot(&self) -> DoorSnap {
        let door = self.lock();
        DoorSnap {
            identity: door.identity.clone(),
            config: door.config.clone(),
            pins: door.pins.clone(),
            pairing: door.pairing.as_ref().map(|gate| PairGate {
                token: gate.token.clone(),
                expires: gate.expires,
                consumed: gate.consumed.clone(),
                busy: gate.busy.clone(),
            }),
            tailscale_only: door.tailscale_only,
        }
    }
}

impl SyncListener {
    pub fn bind(identity: Identity, pins: Vec<[u8; 32]>) -> Result<Self, LanError> {
        Self::bind_on(identity, pins, 0)
    }

    pub fn bind_on(
        identity: Identity,
        pins: Vec<[u8; 32]>,
        preferred_port: u16,
    ) -> Result<Self, LanError> {
        let (listener, port) = bind_listener(preferred_port)?;
        let config = server_config(&identity)?;
        let door = Arc::new(ListenerDoor::new(identity, config, pins));
        Ok(Self {
            listener,
            door,
            port,
        })
    }

    pub fn bind_tailscale_on(
        identity: Identity,
        pins: Vec<[u8; 32]>,
        preferred_port: u16,
    ) -> Result<Self, LanError> {
        let (listener, port) = bind_tailscale_listener(preferred_port)?;
        let config = server_config(&identity)?;
        let door = Arc::new(ListenerDoor::new(identity, config, pins));
        Ok(Self {
            listener,
            door,
            port,
        })
    }

    pub fn share(&self) -> Arc<ListenerDoor> {
        self.door.clone()
    }

    /// Drop TCP connections that are not from 100.64.0.0/10 before the handshake.
    pub fn accept_tailscale_only(&mut self) {
        self.door.set_tailscale_only(true);
    }

    pub fn accept_sync(&mut self, timeout: Duration) -> Result<AcceptedSync, LanError> {
        let tcp = accept_one(&self.listener, timeout)?;
        let _ = tcp.set_read_timeout(Some(SYNC_HANDSHAKE));
        let _ = tcp.set_write_timeout(Some(SYNC_HANDSHAKE));
        let snap = self.door.snapshot();
        Ok(AcceptedSync {
            tcp,
            identity: snap.identity,
            pins: snap.pins,
            config: snap.config,
            tailscale_only: snap.tailscale_only,
            pairing: snap.pairing.map(|gate| AcceptedPair {
                token: gate.token,
                expires: gate.expires,
                consumed: gate.consumed,
                busy: gate.busy,
            }),
            on_pair: None,
        })
    }

    pub fn serve_one<C: Catalog>(
        &mut self,
        catalog: &mut C,
        timeout: Duration,
    ) -> Result<(), LanError> {
        let accepted = self.accept_sync(timeout)?;
        let dialing = AtomicU64::new(0);
        let serving = AtomicUsize::new(0);
        accepted.serve(catalog, &dialing, &serving, |_| {})
    }
}

struct AcceptedPair {
    token: String,
    expires: u64,
    consumed: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
}

type PairHandler = Box<dyn FnOnce(Pending) -> Result<(), LanError> + Send>;

/// One accepted TCP connection, served off the accept thread.
pub struct AcceptedSync {
    tcp: TcpStream,
    identity: Identity,
    pins: Vec<[u8; 32]>,
    config: Arc<rustls::ServerConfig>,
    tailscale_only: bool,
    pairing: Option<AcceptedPair>,
    on_pair: Option<PairHandler>,
}

impl AcceptedSync {
    pub fn set_pins(&mut self, pins: Vec<[u8; 32]>) {
        self.pins = pins;
    }

    pub fn local_name(&self) -> &str {
        &self.identity.name
    }

    pub fn local_device(&self) -> &str {
        &self.identity.device_id
    }

    pub fn on_pair(
        &mut self,
        handler: impl FnOnce(Pending) -> Result<(), LanError> + Send + 'static,
    ) {
        self.on_pair = Some(Box::new(handler));
    }

    pub fn serve<C: Catalog>(
        mut self,
        catalog: &mut C,
        dialing: &AtomicU64,
        serving: &AtomicUsize,
        stage: impl Fn(&str),
    ) -> Result<(), LanError> {
        stage("accept");
        let tcp = self.tcp;
        if self.tailscale_only && !stream_is_tailscale(&tcp) {
            drop(tcp);
            return Err(LanError::new("not-tailscale"));
        }
        let mut tls = match accept_tls(tcp, self.config.clone()) {
            Ok(tls) => tls,
            Err(_) => return Err(LanError::new("tls")),
        };
        let peer = match peer_spki_of(tls.conn.peer_certificates()) {
            Ok(peer) => peer,
            Err(_) => return Err(LanError::new("tls")),
        };
        let hello = read_json_limit(&mut tls, PRE_AUTH_MAX_FRAME)?;
        let kind = hello.get("t").and_then(Value::as_str);
        if kind == Some("pair-hello") {
            return finish_accepted_pair(
                self.pairing.take(),
                self.on_pair.take(),
                tls,
                hello,
                peer,
            );
        }
        if kind != Some("sync-hello") {
            write_json(
                &mut tls,
                &json!({"t": "sync-refuse", "code": "unauthorized"}),
            )?;
            return Err(LanError::new("unauthorized"));
        }
        if !self.pins.iter().any(|pin| pin == &peer) {
            write_json(
                &mut tls,
                &json!({"t": "sync-refuse", "code": "unauthorized"}),
            )?;
            return Err(LanError::with_detail("unauthorized", "pin"));
        }
        stage("hello");
        let remote_id = hello.get("device_id").and_then(Value::as_str).unwrap_or("");
        let local_id = catalog.device_id();
        // When both sides dial, the smaller device id stays the initiator.
        // The other side closes its outbound attempt and only serves this one.
        if dialing.load(Ordering::SeqCst) != 0 && !remote_id.is_empty() && remote_id > local_id {
            write_json(&mut tls, &json!({"t": "sync-refuse", "code": "sync-yield"}))?;
            return Err(LanError::new("sync-yield"));
        }
        let schema = hello.get("schema").and_then(Value::as_i64).unwrap_or(0);
        if schema > LAN_SCHEMA {
            write_json(
                &mut tls,
                &json!({"t": "sync-refuse", "code": "schema-newer"}),
            )?;
            return Err(LanError::new("schema-newer"));
        }
        if schema < LAN_SCHEMA {
            write_json(
                &mut tls,
                &json!({"t": "sync-refuse", "code": "schema-older"}),
            )?;
            return Err(LanError::new("schema-older"));
        }
        if catalog.schema() != LAN_SCHEMA {
            let code = if catalog.schema() > LAN_SCHEMA {
                "schema-newer"
            } else {
                "schema-older"
            };
            write_json(&mut tls, &json!({"t": "sync-refuse", "code": code}))?;
            return Err(LanError::new(code));
        }
        let include_location = hello
            .get("include_location")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        write_json(
            &mut tls,
            &json!({"t": "sync-hello", "schema": LAN_SCHEMA, "device_id": self.identity.device_id}),
        )?;
        let remote_msg = read_json(&mut tls)?;
        if remote_msg.get("t").and_then(Value::as_str) != Some("snapshot") {
            return Err(LanError::new("disconnected"));
        }
        let remote = parse_library(remote_msg.get("library").unwrap_or(&Value::Null))?;
        let local = stripped(&catalog.library()?, include_location);
        // A connection that has not reached a preview must not hold the
        // listener's only session. The slot is taken here, after the short
        // handshake, so a half-open socket cannot pin the next sync.
        if serving.fetch_add(1, Ordering::SeqCst) > 0 {
            serving.fetch_sub(1, Ordering::SeqCst);
            write_json(&mut tls, &json!({"t": "sync-refuse", "code": "sync-busy"}))?;
            return Err(LanError::new("sync-busy"));
        }
        let _serving = Serving(serving);
        write_json(
            &mut tls,
            &json!({"t": "snapshot", "library": library_value(&local)}),
        )?;
        stage("snapshot");
        stage("preview");
        let _ = tls.sock.set_read_timeout(Some(PREVIEW_WAIT));
        let _ = tls.sock.set_write_timeout(Some(PREVIEW_WAIT));
        let choice_msg = read_json(&mut tls)?;
        stage("choices");
        if choice_msg.get("t").and_then(Value::as_str) == Some("abort") {
            return Err(LanError::new(
                choice_msg
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("disconnected"),
            ));
        }
        let choices = parse_choices(choice_msg.get("choices").unwrap_or(&json!({})))?;
        // Swapped on purpose. `remote` is the initiator's library and `local` is
        // this device, so the call is lan_preview(initiator, responder). That
        // matches open_sync_connected and keeps keep-mine / take-theirs the
        // same choice on both sides.
        let preview = lan_preview(&remote.records, &local.records, &remote.bases, &local.bases);
        let commit = match lan_commit(&preview, &choices) {
            Ok(commit) => commit,
            Err(_) => {
                write_json(&mut tls, &json!({"t": "abort", "code": "unresolved"}))?;
                return Err(LanError::new("unresolved"));
            }
        };
        let got = exchange_blobs(&mut tls, catalog, &commit)?;
        let go = read_json(&mut tls)?;
        if go.get("t").and_then(Value::as_str) != Some("commit-now") {
            return Err(LanError::new("disconnected"));
        }
        if let Err(err) = catalog.apply(&commit, &got, include_location) {
            let _ = write_json(&mut tls, &json!({"t": "failed", "code": err.code}));
            return Err(err);
        }
        write_json(&mut tls, &json!({"t": "committed"}))?;
        Ok(())
    }
}

fn finish_accepted_pair(
    pairing: Option<AcceptedPair>,
    on_pair: Option<PairHandler>,
    mut tls: ServerStream,
    hello: Value,
    peer: [u8; 32],
) -> Result<(), LanError> {
    let Some(gate) = pairing else {
        refuse(&mut tls, "pair-invalid")?;
        return Err(LanError::with_detail("pair-invalid", "token"));
    };
    let schema = hello.get("schema").and_then(Value::as_i64).unwrap_or(0);
    if schema > LAN_SCHEMA {
        refuse(&mut tls, "schema-newer")?;
        return Err(LanError::new("schema-newer"));
    }
    if schema < LAN_SCHEMA {
        refuse(&mut tls, "schema-older")?;
        return Err(LanError::new("schema-older"));
    }
    let token = hello.get("token").and_then(Value::as_str).unwrap_or("");
    let hash = token_hash(token);
    let expected = token_hash(&gate.token);
    if gate.consumed.load(Ordering::SeqCst) && ct_eq(&hash, &expected) {
        refuse(&mut tls, "pair-replayed")?;
        return Err(LanError::new("pair-replayed"));
    }
    if !ct_eq(&hash, &expected) {
        refuse(&mut tls, "pair-invalid")?;
        return Err(LanError::with_detail("pair-invalid", "token"));
    }
    if crate::unix_now() >= gate.expires {
        refuse(&mut tls, "pair-expired")?;
        return Err(LanError::new("pair-expired"));
    }
    if gate
        .busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        refuse(&mut tls, "pair-invalid")?;
        return Err(LanError::new("pair-invalid"));
    }
    let device_id = hello
        .get("device_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = hello
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if device_id.is_empty() || name.trim().is_empty() {
        gate.busy.store(false, Ordering::SeqCst);
        refuse(&mut tls, "pair-invalid")?;
        return Err(LanError::new("pair-invalid"));
    }
    let host = tls
        .sock
        .peer_addr()
        .map(|addr| addr.ip().to_string())
        .unwrap_or_default();
    let _ = tls.sock.set_read_timeout(Some(PREVIEW_WAIT));
    let _ = tls.sock.set_write_timeout(Some(PREVIEW_WAIT));
    let hosts = announced_hosts(hello.get("hosts"));
    let pending = Pending {
        stream: tls,
        device_id,
        name,
        spki: peer,
        host,
        hosts,
        consumed: gate.consumed,
        busy: gate.busy,
    };
    match on_pair {
        Some(handler) => handler(pending),
        None => {
            let _ = pending.reject();
            Err(LanError::with_detail("pair-invalid", "token"))
        }
    }
}

struct Serving<'a>(&'a AtomicUsize);

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct ClientSync {
    stream: Option<ClientStream>,
    pub preview: LanPreview,
    include_location: bool,
    peer: Peer,
}

impl std::fmt::Debug for ClientSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientSync")
            .field("peer", &self.peer.device_id)
            .field("rows", &self.preview.rows.len())
            .finish()
    }
}

impl Drop for ClientSync {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.sock.shutdown(Shutdown::Both);
        }
    }
}

impl ClientSync {
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    pub fn finish<C: Catalog>(
        mut self,
        catalog: &mut C,
        choices: &BTreeMap<String, LanChoice>,
    ) -> Result<(), LanError> {
        let mut stream = self
            .stream
            .take()
            .ok_or_else(|| LanError::new("disconnected"))?;
        let commit = match lan_commit(&self.preview, choices) {
            Ok(commit) => commit,
            Err(_) => {
                let _ = write_json(&mut stream, &json!({"t": "abort", "code": "unresolved"}));
                return Err(LanError::new("unresolved"));
            }
        };
        write_json(
            &mut stream,
            &json!({"t": "choices", "choices": choices_value(choices)}),
        )?;
        let reply = read_json(&mut stream)?;
        if reply.get("t").and_then(Value::as_str) == Some("abort") {
            return Err(LanError::new(
                reply
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("unresolved"),
            ));
        }
        let got = finish_blobs(&mut stream, catalog, &commit, &reply)?;
        write_json(&mut stream, &json!({"t": "commit-now"}))?;
        let done = read_json(&mut stream)?;
        if done.get("t").and_then(Value::as_str) != Some("committed") {
            return Err(LanError::new(
                done.get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("disconnected"),
            ));
        }
        catalog.apply(&commit, &got, self.include_location)?;
        Ok(())
    }
}

pub fn open_sync<C: Catalog>(
    catalog: &mut C,
    identity: &Identity,
    address: SocketAddr,
    server_pin: [u8; 32],
    include_location: bool,
    timeout: Duration,
) -> Result<ClientSync, LanError> {
    let tcp = dial(address, timeout)?;
    let _ = tcp.set_read_timeout(Some(timeout));
    let _ = tcp.set_write_timeout(Some(timeout));
    open_sync_connected(
        catalog,
        identity,
        tcp,
        address,
        server_pin,
        include_location,
    )
}

pub fn open_sync_many<C: Catalog>(
    catalog: &mut C,
    identity: &Identity,
    addresses: &[SocketAddr],
    server_pin: [u8; 32],
    include_location: bool,
    timeout: Duration,
) -> Result<ClientSync, LanError> {
    let targets: Vec<SocketAddr> = addresses
        .iter()
        .copied()
        .filter(|addr| addr.port() != 0)
        .collect();
    if targets.is_empty() {
        return Err(LanError::with_detail("sync-unreachable", "no port"));
    }
    let (tx, rx) = mpsc::channel();
    for address in &targets {
        let tx = tx.clone();
        let address = *address;
        thread::spawn(move || {
            let outcome = match TcpStream::connect_timeout(&address, timeout) {
                Ok(stream) => Ok((address, stream)),
                Err(err) => Err((address, dial_why(err.kind()))),
            };
            let _ = tx.send(outcome);
        });
    }
    drop(tx);
    let mut pending = targets;
    let mut tried: Vec<(SocketAddr, String)> = Vec::new();
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let outcome = if remaining.is_zero() {
            match rx.try_recv() {
                Ok(item) => item,
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(remaining) {
                Ok(item) => item,
                Err(_) => match rx.try_recv() {
                    Ok(item) => item,
                    Err(_) => break,
                },
            }
        };
        match outcome {
            Ok((address, stream)) => {
                pending.retain(|item| *item != address);
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    tried.push((address, "timeout".to_string()));
                    break;
                }
                let _ = stream.set_read_timeout(Some(left));
                let _ = stream.set_write_timeout(Some(left));
                match open_sync_connected(
                    catalog,
                    identity,
                    stream,
                    address,
                    server_pin,
                    include_location,
                ) {
                    Ok(session) => return Ok(session),
                    Err(err)
                        if matches!(err.code.as_str(), "tls" | "disconnected" | "unauthorized") =>
                    {
                        tried.push((address, err.code));
                    }
                    Err(err) => return Err(err),
                }
            }
            Err((address, why)) => {
                pending.retain(|item| *item != address);
                tried.push((address, why.to_string()));
            }
        }
    }
    for address in pending {
        tried.push((address, "timeout".to_string()));
    }
    Err(LanError::with_detail(
        "sync-unreachable",
        describe_tries(&tried),
    ))
}

fn dial_why(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::TimedOut => "timeout",
        ErrorKind::ConnectionRefused => "refused",
        ErrorKind::ConnectionReset => "reset",
        ErrorKind::ConnectionAborted => "reset",
        _ => "unreachable",
    }
}

fn describe_tries(tries: &[(SocketAddr, String)]) -> String {
    if tries.is_empty() {
        return "no port".into();
    }
    tries
        .iter()
        .filter(|(addr, _)| addr.port() != 0)
        .map(|(addr, why)| format!("tried {addr} {why}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn open_sync_connected<C: Catalog>(
    catalog: &mut C,
    identity: &Identity,
    tcp: TcpStream,
    address: SocketAddr,
    server_pin: [u8; 32],
    include_location: bool,
) -> Result<ClientSync, LanError> {
    let mut tls = connect_tls(tcp, identity, server_pin).map_err(|err| {
        if err.code == "pair-pin" {
            LanError::new("unauthorized")
        } else {
            err
        }
    })?;
    write_json(
        &mut tls,
        &json!({
            "t": "sync-hello",
            "schema": catalog.schema(),
            "device_id": catalog.device_id(),
            "include_location": include_location,
        }),
    )?;
    let hello = read_json(&mut tls)?;
    match hello.get("t").and_then(Value::as_str) {
        Some("sync-refuse") => {
            return Err(LanError::new(
                hello
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("unauthorized"),
            ));
        }
        Some("sync-hello") => {}
        _ => return Err(LanError::new("disconnected")),
    }
    let schema = hello.get("schema").and_then(Value::as_i64).unwrap_or(0);
    if schema > LAN_SCHEMA {
        return Err(LanError::new("schema-newer"));
    }
    if schema < LAN_SCHEMA {
        return Err(LanError::new("schema-older"));
    }
    let local = stripped(&catalog.library()?, include_location);
    write_json(
        &mut tls,
        &json!({"t": "snapshot", "library": library_value(&local)}),
    )?;
    let remote_msg = read_json(&mut tls)?;
    if remote_msg.get("t").and_then(Value::as_str) == Some("sync-refuse") {
        return Err(LanError::new(
            remote_msg
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("disconnected"),
        ));
    }
    if remote_msg.get("t").and_then(Value::as_str) != Some("snapshot") {
        return Err(LanError::new("disconnected"));
    }
    let remote = parse_library(remote_msg.get("library").unwrap_or(&Value::Null))?;
    // The initiator's copy is "local" in the preview the person resolves.
    let preview = lan_preview(&local.records, &remote.records, &local.bases, &remote.bases);
    let _ = tls.sock.set_read_timeout(Some(PREVIEW_WAIT));
    let _ = tls.sock.set_write_timeout(Some(PREVIEW_WAIT));
    let peer_spki = server_pin;
    Ok(ClientSync {
        stream: Some(tls),
        preview,
        include_location,
        peer: Peer {
            device_id: hello
                .get("device_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: String::new(),
            spki_hex: hex_encode(&peer_spki),
            spki: peer_spki,
            host: address.ip().to_string(),
            port: address.port(),
        },
    })
}

fn committed_blobs(commit: &LanCommit) -> BTreeSet<String> {
    let records: Vec<SyncRecord> = commit.writes.iter().map(|row| row.record.clone()).collect();
    referenced_blobs(&records).into_iter().collect()
}

fn parse_asked_hashes(
    message: &Value,
    allowed: &BTreeSet<String>,
) -> Result<Vec<String>, LanError> {
    if message.get("t").and_then(Value::as_str) != Some("need") {
        return Err(LanError::new("disconnected"));
    }
    let Some(items) = message.get("hashes").and_then(Value::as_array) else {
        return Err(LanError::new("blob"));
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(hash) = item.as_str() else {
            return Err(LanError::new("blob"));
        };
        if !allowed.contains(hash) {
            return Err(LanError::new("blob"));
        }
        if seen.insert(hash.to_string()) {
            out.push(hash.to_string());
        }
    }
    Ok(out)
}

fn send_blobs<C: Catalog, W: Write>(
    stream: &mut W,
    catalog: &C,
    asked: &[String],
) -> Result<(), LanError> {
    for hash in asked {
        let bytes = match catalog.blob(hash)? {
            Some(bytes)
                if bytes.len() <= MAX_BLOB_BYTES
                    && sha256_hex(&bytes) == *hash
                    && attachment_ok(&bytes) =>
            {
                bytes
            }
            _ => {
                let _ = write_json(stream, &json!({"t": "failed", "code": "blob"}));
                return Err(LanError::new("blob"));
            }
        };
        let total_chunks = bytes.len().div_ceil(BLOB_CHUNK_BYTES).max(1);
        for (idx, chunk) in bytes.chunks(BLOB_CHUNK_BYTES).enumerate() {
            let is_final = idx + 1 == total_chunks;
            write_json(
                stream,
                &json!({
                    "t": "blob-chunk",
                    "hash": hash,
                    "b64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, chunk),
                    "final": is_final,
                }),
            )?;
        }
    }
    write_json(stream, &json!({"t": "blobs-done"}))
}

fn recv_blobs<R: Read>(
    stream: &mut R,
    need: &[String],
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    let expected: BTreeSet<String> = need.iter().cloned().collect();
    let mut partial: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut completed: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(expected.len());
    loop {
        let msg = read_json(stream)?;
        match msg.get("t").and_then(Value::as_str) {
            Some("failed") => {
                return Err(LanError::new(
                    msg.get("code").and_then(Value::as_str).unwrap_or("blob"),
                ));
            }
            Some("blobs-done") => break,
            Some("blob-chunk") => {
                let hash = msg.get("hash").and_then(Value::as_str).unwrap_or("");
                let b64 = msg.get("b64").and_then(Value::as_str).unwrap_or("");
                let is_final = msg.get("final").and_then(Value::as_bool).unwrap_or(false);
                if !expected.contains(hash) || completed.contains(hash) {
                    return Err(LanError::new("blob"));
                }
                let chunk = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64)
                    .map_err(|_| LanError::new("blob"))?;
                let buf = partial.entry(hash.to_string()).or_default();
                if buf.len().saturating_add(chunk.len()) > MAX_BLOB_BYTES {
                    return Err(LanError::new("blob"));
                }
                buf.extend_from_slice(&chunk);
                if is_final {
                    let bytes = partial.remove(hash).unwrap_or_default();
                    if sha256_hex(&bytes) != hash || !attachment_ok(&bytes) {
                        return Err(LanError::new("blob"));
                    }
                    completed.insert(hash.to_string());
                    out.push((hash.to_string(), bytes));
                }
            }
            _ => return Err(LanError::new("disconnected")),
        }
    }
    if !partial.is_empty() || completed.len() != expected.len() {
        return Err(LanError::new("blob"));
    }
    Ok(out)
}

fn exchange_blobs<C: Catalog>(
    stream: &mut ServerStream,
    catalog: &C,
    commit: &LanCommit,
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    let allowed = committed_blobs(commit);
    let need = missing(catalog, commit)?;
    write_json(stream, &json!({"t": "need", "hashes": need}))?;
    let got = recv_blobs(stream, &need)?;
    let ask = read_json(stream)?;
    let asked = match parse_asked_hashes(&ask, &allowed) {
        Ok(asked) => asked,
        Err(err) => {
            let _ = write_json(stream, &json!({"t": "failed", "code": "blob"}));
            return Err(err);
        }
    };
    send_blobs(stream, catalog, &asked)?;
    Ok(got)
}

fn finish_blobs<C: Catalog>(
    stream: &mut ClientStream,
    catalog: &C,
    commit: &LanCommit,
    first: &Value,
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    let allowed = committed_blobs(commit);
    let asked = match parse_asked_hashes(first, &allowed) {
        Ok(asked) => asked,
        Err(err) => {
            let _ = write_json(stream, &json!({"t": "failed", "code": "blob"}));
            return Err(err);
        }
    };
    send_blobs(stream, catalog, &asked)?;
    let need = missing(catalog, commit)?;
    write_json(stream, &json!({"t": "need", "hashes": need}))?;
    recv_blobs(stream, &need)
}

fn missing<C: Catalog>(catalog: &C, commit: &LanCommit) -> Result<Vec<String>, LanError> {
    let records: Vec<SyncRecord> = commit.writes.iter().map(|row| row.record.clone()).collect();
    let mut need = Vec::new();
    for hash in referenced_blobs(&records) {
        match catalog.blob(&hash)? {
            Some(bytes) if sha256_hex(&bytes) == hash => {}
            _ => need.push(hash),
        }
    }
    Ok(need)
}

fn attachment_ok(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF")
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}

fn refuse(stream: &mut ServerStream, code: &str) -> Result<(), LanError> {
    write_json(stream, &json!({"t": "pair-reject", "code": code}))
}

fn stream_is_tailscale(stream: &TcpStream) -> bool {
    match stream.peer_addr() {
        Ok(addr) => match addr.ip() {
            IpAddr::V4(ip) => crate::discover::is_tailscale(&ip.to_string()),
            IpAddr::V6(_) => false,
        },
        Err(_) => false,
    }
}

fn accept_one(listener: &TcpListener, timeout: Duration) -> Result<TcpStream, LanError> {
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

fn dial(addr: SocketAddr, timeout: Duration) -> Result<TcpStream, LanError> {
    let stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|_| LanError::new("disconnected"))?;
    stream.set_read_timeout(Some(PREVIEW_WAIT)).ok();
    stream.set_write_timeout(Some(PREVIEW_WAIT)).ok();
    Ok(stream)
}

pub fn stripped(library: &Library, include_location: bool) -> Library {
    let records = library
        .records
        .iter()
        .map(|row| {
            let mut copy = row.clone();
            strip_private(&copy.record.kind, &mut copy.record.body, include_location);
            let live = holdover_core::field_values(&copy.record.body);
            copy.fields.retain(|key, _| live.contains_key(key));
            copy
        })
        .collect();
    Library {
        records,
        bases: library.bases.clone(),
    }
}

fn library_value(library: &Library) -> Value {
    json!({
        "records": library.records.iter().map(stamped_value).collect::<Vec<_>>(),
        "bases": bases_value(&library.bases),
    })
}

fn stamped_value(row: &Stamped) -> Value {
    let mut value = record_value(&row.record);
    let mut fields = Map::new();
    for (key, stamp) in &row.fields {
        fields.insert(
            key.clone(),
            json!({"updated_at": stamp.updated_at, "device_id": stamp.device_id, "revision": stamp.revision}),
        );
    }
    value["fields"] = Value::Object(fields);
    value
}

fn parse_library(value: &Value) -> Result<Library, LanError> {
    let records = value
        .get("records")
        .and_then(Value::as_array)
        .ok_or_else(|| LanError::new("corrupt"))?;
    let mut parsed = Vec::new();
    for item in records {
        parsed.push(parse_stamped(item)?);
    }
    let mut bases = BTreeMap::new();
    if let Some(map) = value.get("bases").and_then(Value::as_object) {
        for (id, base) in map {
            bases.insert(id.clone(), parse_base(base)?);
        }
    }
    Ok(Library {
        records: parsed,
        bases,
    })
}

fn parse_stamped(value: &Value) -> Result<Stamped, LanError> {
    let object = value.as_object().ok_or_else(|| LanError::new("corrupt"))?;
    let kind = text(object, "kind")?;
    if !RECORD_KINDS.contains(&kind.as_str()) {
        return Err(LanError::new("corrupt"));
    }
    let revision = object
        .get("revision")
        .and_then(Value::as_i64)
        .filter(|rev| *rev >= 1)
        .ok_or_else(|| LanError::new("corrupt"))?;
    let deleted_at = match object.get("deleted_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(Value::String(text)) => Some(text.clone()),
        _ => return Err(LanError::new("corrupt")),
    };
    let body = object
        .get("body")
        .filter(|item| item.is_object())
        .cloned()
        .ok_or_else(|| LanError::new("corrupt"))?;
    let mut fields = BTreeMap::new();
    if let Some(map) = object.get("fields").and_then(Value::as_object) {
        for (key, stamp) in map {
            fields.insert(
                key.clone(),
                FieldStamp {
                    updated_at: stamp
                        .get("updated_at")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    device_id: stamp
                        .get("device_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    revision: stamp.get("revision").and_then(Value::as_i64).unwrap_or(1),
                },
            );
        }
    }
    Ok(Stamped {
        record: SyncRecord {
            id: text(object, "id")?,
            kind,
            created_at: text(object, "created_at")?,
            updated_at: text(object, "updated_at")?,
            revision,
            deleted_at,
            device_id: text(object, "device_id")?,
            body,
        },
        fields,
    })
}

fn parse_base(value: &Value) -> Result<SyncBase, LanError> {
    let object = value.as_object().ok_or_else(|| LanError::new("corrupt"))?;
    let mut fields = BTreeMap::new();
    if let Some(map) = object.get("fields").and_then(Value::as_object) {
        for (key, stamp) in map {
            fields.insert(
                key.clone(),
                FieldStamp {
                    updated_at: stamp
                        .get("updated_at")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    device_id: stamp
                        .get("device_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    revision: stamp.get("revision").and_then(Value::as_i64).unwrap_or(1),
                },
            );
        }
    }
    Ok(SyncBase {
        device_id: text(object, "device_id")?,
        revision: object.get("revision").and_then(Value::as_i64).unwrap_or(1),
        updated_at: text(object, "updated_at")?,
        deleted: object
            .get("deleted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        devices: Vec::new(),
        seen: Vec::new(),
        fields,
    })
}

fn bases_value(bases: &BTreeMap<String, SyncBase>) -> Value {
    let mut map = Map::new();
    for (id, base) in bases {
        let mut fields = Map::new();
        for (key, stamp) in &base.fields {
            fields.insert(
                key.clone(),
                json!({"updated_at": stamp.updated_at, "device_id": stamp.device_id, "revision": stamp.revision}),
            );
        }
        map.insert(
            id.clone(),
            json!({
                "device_id": base.device_id,
                "revision": base.revision,
                "updated_at": base.updated_at,
                "deleted": base.deleted,
                "fields": Value::Object(fields),
            }),
        );
    }
    Value::Object(map)
}

fn choices_value(choices: &BTreeMap<String, LanChoice>) -> Value {
    let mut map = Map::new();
    for (id, choice) in choices {
        map.insert(
            id.clone(),
            match choice {
                LanChoice::KeepMine => json!({"choice": "keep-mine"}),
                LanChoice::TakeTheirs => json!({"choice": "take-theirs"}),
                LanChoice::KeepBoth { copy_id } => {
                    json!({"choice": "keep-both", "copy_id": copy_id})
                }
                LanChoice::Fields(fields) => {
                    let mut picked = Map::new();
                    for (key, side) in fields {
                        picked.insert(key.clone(), json!(side.as_str()));
                    }
                    json!({"choice": "fields", "fields": Value::Object(picked)})
                }
            },
        );
    }
    Value::Object(map)
}

fn parse_choices(value: &Value) -> Result<BTreeMap<String, LanChoice>, LanError> {
    let mut out = BTreeMap::new();
    let Some(map) = value.as_object() else {
        return Ok(out);
    };
    for (id, choice) in map {
        let parsed = LanChoice::parse(choice).ok_or_else(|| LanError::new("unresolved"))?;
        out.insert(id.clone(), parsed);
    }
    Ok(out)
}

fn text(object: &Map<String, Value>, key: &str) -> Result<String, LanError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| LanError::new("corrupt"))
}

pub fn preview_value(preview: &LanPreview) -> Value {
    let rows: Vec<Value> = preview
        .rows
        .iter()
        .filter(|row| row.status != MergeStatus::Unchanged)
        .map(|row| {
            json!({
                "id": row.id,
                "kind": row.kind,
                "status": row.status.as_str(),
                "push": row.push,
                "label": row.label,
                "local_label": row.local_label,
                "remote_label": row.remote_label,
                "keep_both": row.keep_both,
                "conflicts": row.conflicts.iter().map(|item| json!({
                    "field": item.field,
                    "local": item.local_text,
                    "remote": item.remote_text,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "schema_version": preview.schema,
        "unchanged": unchanged_count(preview),
        "rows": rows,
    })
}

pub fn unchanged_count(preview: &LanPreview) -> usize {
    preview
        .rows
        .iter()
        .filter(|row| row.status == MergeStatus::Unchanged)
        .count()
}

#[allow(dead_code)]
fn _deleted(record: &SyncRecord) -> bool {
    is_deleted(record)
}

#[cfg(test)]
mod tests {
    use super::socket_for;

    #[test]
    fn serve_one_previews_the_initiator_library_first() {
        let source = include_str!("session.rs");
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
        let parsed = super::parse_asked_hashes(&msg, &allowed).unwrap();
        assert_eq!(parsed, vec!["aaa", "bbb"]);

        let bad = serde_json::json!({"t": "need", "hashes": ["aaa", "unreferenced"]});
        assert_eq!(
            super::parse_asked_hashes(&bad, &allowed).unwrap_err().code,
            "blob"
        );
    }

    #[test]
    fn recv_blobs_rejects_missing_or_unrequested_blobs() {
        use std::io::Cursor;
        let mut wire = Vec::new();
        super::write_json(&mut wire, &serde_json::json!({"t": "blobs-done"})).unwrap();
        let err =
            super::recv_blobs(&mut Cursor::new(&wire), &["missing-hash".to_string()]).unwrap_err();
        assert_eq!(err.code, "blob");

        let ok = super::recv_blobs(&mut Cursor::new(&wire), &[]).unwrap();
        assert!(ok.is_empty());
    }
}
