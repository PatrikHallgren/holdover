//! Sync listener, inbound server session, and outbound client sync.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use holdover_core::{lan_commit, lan_preview, LanChoice, LanPreview, LAN_SCHEMA};
use serde_json::{json, Value};

use super::blobs::{exchange_blobs, finish_blobs};
use super::pair::{finish_accepted_pair, AcceptedPair, PairHandler, Pending};
use super::wire::{
    choices_value, library_value, msg_code, msg_type, parse_choices, parse_library, send_wire,
    stripped, WireOut,
};
use super::{
    accept_one, dial, stream_is_tailscale, Catalog, Peer, PREVIEW_WAIT, PRE_AUTH_MAX_FRAME,
    SYNC_HANDSHAKE,
};
use crate::discover::{bind_listener, bind_tailscale_listener};
use crate::identity::{make_offer, Identity, Offer};
use crate::tls::{
    accept_tls_until_stop, connect_tls_until, hex_encode, peer_spki_of, read_json, read_json_limit,
    server_config, ClientStream, DeadlineIo, LanError,
};

/// Handle that revokes an in-flight LAN stream by setting its stop flag and
/// shutting down the underlying TCP socket.
#[derive(Clone)]
pub struct StreamAbort {
    sock: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
}

impl StreamAbort {
    pub fn from_stop(stop: Arc<AtomicBool>) -> Self {
        Self {
            sock: Arc::new(Mutex::new(None)),
            stop,
        }
    }

    pub(crate) fn new(sock: Option<TcpStream>, stop: Arc<AtomicBool>) -> Self {
        Self {
            sock: Arc::new(Mutex::new(sock)),
            stop,
        }
    }

    pub fn abort(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(guard) = self.sock.lock() {
            if let Some(sock) = guard.as_ref() {
                let _ = sock.shutdown(Shutdown::Both);
            }
        }
    }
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
        let snap = self.door.snapshot();
        if snap.tailscale_only && !stream_is_tailscale(&tcp) {
            drop(tcp);
            return Err(LanError::new("not-tailscale"));
        }
        let _ = tcp.set_read_timeout(Some(SYNC_HANDSHAKE));
        let _ = tcp.set_write_timeout(Some(SYNC_HANDSHAKE));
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
            stop: Arc::new(AtomicBool::new(false)),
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

/// One accepted TCP connection, served off the accept thread.
pub struct AcceptedSync {
    tcp: TcpStream,
    identity: Identity,
    pins: Vec<[u8; 32]>,
    config: Arc<rustls::ServerConfig>,
    tailscale_only: bool,
    pairing: Option<AcceptedPair>,
    on_pair: Option<PairHandler>,
    stop: Arc<AtomicBool>,
}

impl AcceptedSync {
    pub fn set_pins(&mut self, pins: Vec<[u8; 32]>) {
        self.pins = pins;
    }

    pub fn abort_handle(&self) -> StreamAbort {
        StreamAbort::new(self.tcp.try_clone().ok(), self.stop.clone())
    }

    pub fn set_stop(&mut self, stop: Arc<AtomicBool>) {
        self.stop = stop;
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
        let handshake_deadline = Instant::now() + SYNC_HANDSHAKE;
        let stop = self.stop.clone();
        let tcp = self.tcp;
        if self.tailscale_only && !stream_is_tailscale(&tcp) {
            drop(tcp);
            return Err(LanError::new("not-tailscale"));
        }
        let mut tls =
            accept_tls_until_stop(tcp, self.config.clone(), handshake_deadline, Some(&stop))?;
        let peer = match peer_spki_of(tls.conn.peer_certificates()) {
            Ok(peer) => peer,
            Err(_) => return Err(LanError::new("tls")),
        };
        let hello = read_json_limit(
            &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
            PRE_AUTH_MAX_FRAME,
        )?;
        let kind = msg_type(&hello);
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
            let _ = send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse {
                    code: "unauthorized",
                },
            );
            return Err(LanError::new("unauthorized"));
        }
        if !self.pins.iter().any(|pin| pin == &peer) {
            let _ = send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse {
                    code: "unauthorized",
                },
            );
            return Err(LanError::with_detail("unauthorized", "pin"));
        }
        stage("hello");
        let remote_id = hello.get("device_id").and_then(Value::as_str).unwrap_or("");
        let local_id = catalog.device_id();
        // When both sides dial, the smaller device id stays the initiator.
        // The other side closes its outbound attempt and only serves this one.
        if dialing.load(Ordering::SeqCst) != 0 && !remote_id.is_empty() && remote_id > local_id {
            send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse { code: "sync-yield" },
            )?;
            return Err(LanError::new("sync-yield"));
        }
        let schema = hello.get("schema").and_then(Value::as_i64).unwrap_or(0);
        if schema > LAN_SCHEMA {
            send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse {
                    code: "schema-newer",
                },
            )?;
            return Err(LanError::new("schema-newer"));
        }
        if schema < LAN_SCHEMA {
            send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse {
                    code: "schema-older",
                },
            )?;
            return Err(LanError::new("schema-older"));
        }
        if catalog.schema() != LAN_SCHEMA {
            let code = if catalog.schema() > LAN_SCHEMA {
                "schema-newer"
            } else {
                "schema-older"
            };
            send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse { code },
            )?;
            return Err(LanError::new(code));
        }
        let include_location = hello
            .get("include_location")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        send_wire(
            &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
            &WireOut::SyncHelloServer {
                schema: LAN_SCHEMA,
                device_id: &self.identity.device_id,
            },
        )?;
        let remote_msg = read_json(&mut DeadlineIo::new(
            &mut tls,
            handshake_deadline,
            Some(&stop),
        ))?;
        if msg_type(&remote_msg) != Some("snapshot") {
            return Err(LanError::new("disconnected"));
        }
        let remote = stripped(
            &parse_library(remote_msg.get("library").unwrap_or(&Value::Null))?,
            include_location,
        );
        let local = stripped(&catalog.library()?, include_location);
        // A connection that has not reached a preview must not hold the
        // listener's only session. The slot is taken here, after the short
        // handshake, so a half-open socket cannot pin the next sync.
        if serving.fetch_add(1, Ordering::SeqCst) > 0 {
            serving.fetch_sub(1, Ordering::SeqCst);
            send_wire(
                &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
                &WireOut::SyncRefuse { code: "sync-busy" },
            )?;
            return Err(LanError::new("sync-busy"));
        }
        let _serving = Serving(serving);
        send_wire(
            &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(&stop)),
            &WireOut::Snapshot {
                library: library_value(&local),
            },
        )?;
        stage("snapshot");
        stage("preview");
        let apply_deadline = Instant::now() + PREVIEW_WAIT;
        let choice_msg = read_json(&mut DeadlineIo::new(&mut tls, apply_deadline, Some(&stop)))?;
        stage("choices");
        if msg_type(&choice_msg) == Some("abort") {
            return Err(LanError::new(msg_code(&choice_msg, "disconnected")));
        }
        let choices = parse_choices(choice_msg.get("choices").unwrap_or(&json!({})))?;
        // Swapped on purpose. `remote` is the initiator's library and `local` is
        // this device, so the call is lan_preview(initiator, responder). That
        // matches open_sync_connected and keeps keep-mine / take-theirs the
        // same choice on both sides.
        let preview = lan_preview(&remote.records, &local.records, &remote.bases, &local.bases);
        let commit = match lan_commit(&preview, &choices) {
            Ok(commit) => commit.for_responder(&preview),
            Err(_) => {
                send_wire(
                    &mut DeadlineIo::new(&mut tls, apply_deadline, Some(&stop)),
                    &WireOut::Abort { code: "unresolved" },
                )?;
                return Err(LanError::new("unresolved"));
            }
        };
        let got = {
            let mut io = DeadlineIo::new(&mut tls, apply_deadline, Some(&stop));
            exchange_blobs(&mut io, catalog, &commit)?
        };
        let go = read_json(&mut DeadlineIo::new(&mut tls, apply_deadline, Some(&stop)))?;
        if msg_type(&go) != Some("commit-now") {
            return Err(LanError::new("disconnected"));
        }
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        if !catalog.is_authorized(&peer) {
            let _ = send_wire(
                &mut DeadlineIo::new(&mut tls, apply_deadline, Some(&stop)),
                &WireOut::Failed {
                    code: "unauthorized",
                },
            );
            return Err(LanError::new("unauthorized"));
        }
        if let Err(err) = catalog.apply(&commit, &got, include_location) {
            let _ = send_wire(
                &mut DeadlineIo::new(&mut tls, apply_deadline, Some(&stop)),
                &WireOut::Failed { code: &err.code },
            );
            return Err(err);
        }
        send_wire(
            &mut DeadlineIo::new(&mut tls, apply_deadline, Some(&stop)),
            &WireOut::Committed,
        )?;
        Ok(())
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
    stop: Arc<AtomicBool>,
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
        self.stop.store(true, Ordering::SeqCst);
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.sock.shutdown(Shutdown::Both);
        }
    }
}

impl ClientSync {
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    pub fn abort_handle(&self) -> StreamAbort {
        let sock = self.stream.as_ref().and_then(|s| s.sock.try_clone().ok());
        StreamAbort::new(sock, self.stop.clone())
    }

    pub fn finish<C: Catalog>(
        mut self,
        catalog: &mut C,
        choices: &BTreeMap<String, LanChoice>,
    ) -> Result<(), LanError> {
        let stop = self.stop.clone();
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        if !catalog.is_authorized(&self.peer.spki) {
            return Err(LanError::new("unauthorized"));
        }
        let mut stream = self
            .stream
            .take()
            .ok_or_else(|| LanError::new("disconnected"))?;
        let deadline = Instant::now() + PREVIEW_WAIT;
        let commit = match lan_commit(&self.preview, choices) {
            Ok(commit) => commit,
            Err(_) => {
                let _ = send_wire(
                    &mut DeadlineIo::new(&mut stream, deadline, Some(&stop)),
                    &WireOut::Abort { code: "unresolved" },
                );
                return Err(LanError::new("unresolved"));
            }
        };
        send_wire(
            &mut DeadlineIo::new(&mut stream, deadline, Some(&stop)),
            &WireOut::Choices {
                choices: choices_value(choices),
            },
        )?;
        let reply = read_json(&mut DeadlineIo::new(&mut stream, deadline, Some(&stop)))?;
        if msg_type(&reply) == Some("abort") {
            return Err(LanError::new(msg_code(&reply, "unresolved")));
        }
        let got = {
            let mut io = DeadlineIo::new(&mut stream, deadline, Some(&stop));
            finish_blobs(&mut io, catalog, &commit, &reply)?
        };
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        if !catalog.is_authorized(&self.peer.spki) {
            let _ = send_wire(
                &mut DeadlineIo::new(&mut stream, deadline, Some(&stop)),
                &WireOut::Abort {
                    code: "unauthorized",
                },
            );
            return Err(LanError::new("unauthorized"));
        }
        send_wire(
            &mut DeadlineIo::new(&mut stream, deadline, Some(&stop)),
            &WireOut::CommitNow,
        )?;
        let done = read_json(&mut DeadlineIo::new(&mut stream, deadline, Some(&stop)))?;
        if msg_type(&done) != Some("committed") {
            return Err(LanError::new(msg_code(&done, "disconnected")));
        }
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        if !catalog.is_authorized(&self.peer.spki) {
            return Err(LanError::new("unauthorized"));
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
    let deadline = Instant::now() + timeout;
    let tcp = dial(address, timeout)?;
    let stop = Arc::new(AtomicBool::new(false));
    open_sync_connected(
        catalog,
        identity,
        tcp,
        address,
        server_pin,
        include_location,
        deadline,
        stop,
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
    open_sync_many_with_stop(
        catalog,
        identity,
        addresses,
        server_pin,
        include_location,
        timeout,
        Arc::new(AtomicBool::new(false)),
    )
}

pub fn open_sync_many_with_stop<C: Catalog>(
    catalog: &mut C,
    identity: &Identity,
    addresses: &[SocketAddr],
    server_pin: [u8; 32],
    include_location: bool,
    timeout: Duration,
    stop: Arc<AtomicBool>,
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
    let poll = Duration::from_millis(250);
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let outcome = if remaining.is_zero() {
            match rx.try_recv() {
                Ok(item) => item,
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(remaining.min(poll)) {
                Ok(item) => item,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };
        match outcome {
            Ok((address, stream)) => {
                pending.retain(|item| *item != address);
                if stop.load(Ordering::SeqCst) {
                    return Err(LanError::new("disconnected"));
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    tried.push((address, "timeout".to_string()));
                    break;
                }
                match open_sync_connected(
                    catalog,
                    identity,
                    stream,
                    address,
                    server_pin,
                    include_location,
                    deadline,
                    stop.clone(),
                ) {
                    Ok(session) => return Ok(session),
                    Err(err) if stop.load(Ordering::SeqCst) => return Err(err),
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

#[allow(clippy::too_many_arguments)]
fn open_sync_connected<C: Catalog>(
    catalog: &mut C,
    identity: &Identity,
    tcp: TcpStream,
    address: SocketAddr,
    server_pin: [u8; 32],
    include_location: bool,
    deadline: Instant,
    stop: Arc<AtomicBool>,
) -> Result<ClientSync, LanError> {
    let mut tls =
        connect_tls_until(tcp, identity, server_pin, deadline, Some(&stop)).map_err(|err| {
            if err.code == "pair-pin" {
                LanError::new("unauthorized")
            } else {
                err
            }
        })?;
    send_wire(
        &mut DeadlineIo::new(&mut tls, deadline, Some(&stop)),
        &WireOut::SyncHelloClient {
            schema: catalog.schema(),
            device_id: catalog.device_id(),
            include_location,
        },
    )?;
    let hello = read_json(&mut DeadlineIo::new(&mut tls, deadline, Some(&stop)))?;
    match msg_type(&hello) {
        Some("sync-refuse") => {
            return Err(LanError::new(msg_code(&hello, "unauthorized")));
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
    send_wire(
        &mut DeadlineIo::new(&mut tls, deadline, Some(&stop)),
        &WireOut::Snapshot {
            library: library_value(&local),
        },
    )?;
    let remote_msg = read_json(&mut DeadlineIo::new(&mut tls, deadline, Some(&stop)))?;
    if msg_type(&remote_msg) == Some("sync-refuse") {
        return Err(LanError::new(msg_code(&remote_msg, "disconnected")));
    }
    if msg_type(&remote_msg) != Some("snapshot") {
        return Err(LanError::new("disconnected"));
    }
    let remote = stripped(
        &parse_library(remote_msg.get("library").unwrap_or(&Value::Null))?,
        include_location,
    );
    // The initiator's copy is "local" in the preview the person resolves.
    let preview = lan_preview(&local.records, &remote.records, &local.bases, &remote.bases);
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
        stop,
    })
}
