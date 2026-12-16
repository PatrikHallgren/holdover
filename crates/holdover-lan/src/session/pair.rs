//! One-time QR pairing: offer listener, incoming validation, and client join.

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use holdover_core::LAN_SCHEMA;
use serde_json::Value;

use super::wire::{announced_hosts, msg_code, msg_type, send_wire, PairHelloIn, WireOut};
use super::{accept_one, socket_for, stream_is_tailscale, Peer, PREVIEW_WAIT, PRE_AUTH_MAX_FRAME};
use crate::discover::bind_listener;
use crate::identity::{make_offer, pin_from_hex, Identity, Offer};
use crate::tls::{
    accept_tls_until, connect_tls_until, ct_eq, hex_encode, peer_spki_of, read_json,
    read_json_limit_until, read_json_poll, server_config, token_hash, DeadlineIo, LanError,
    ServerStream,
};

/// Polling slice while awaiting a remote pairing decision so cancel exits promptly.
const PAIR_POLL: Duration = Duration::from_millis(250);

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

pub(super) struct AcceptedPair {
    pub(super) token: String,
    pub(super) expires: u64,
    pub(super) consumed: Arc<AtomicBool>,
    pub(super) busy: Arc<AtomicBool>,
}

pub(super) type PairHandler = Box<dyn FnOnce(Pending) -> Result<(), LanError> + Send>;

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
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut tls = accept_tls_until(stream, self.config.clone(), deadline)?;
        let peer = peer_spki_of(tls.conn.peer_certificates())?;
        let hello = read_json_limit_until(&mut tls, PRE_AUTH_MAX_FRAME, deadline)?;
        if msg_type(&hello) != Some("pair-hello") {
            refuse(&mut tls, "pair-invalid")?;
            return Err(LanError::new("pair-invalid"));
        }
        let gate = AcceptedPair {
            token: self.offer.token.clone(),
            expires: self.offer.expires,
            consumed: self.consumed.clone(),
            busy: Arc::new(AtomicBool::new(false)),
        };
        validate_pair_hello(tls, hello, peer, gate, now)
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
        send_wire(
            &mut self.stream,
            &WireOut::PairAccept {
                device_id: server_device,
                name: server_name,
                schema: LAN_SCHEMA,
            },
        )?;
        let ack = read_json(&mut self.stream)?;
        if msg_type(&ack) != Some("pair-ack") {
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
        send_wire(&mut self.stream, &WireOut::PairDenied)?;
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

/// Shared `pair-hello` validation used by both `PairWait::next` and `AcceptedSync`.
fn validate_pair_hello(
    mut tls: ServerStream,
    hello: Value,
    peer: [u8; 32],
    gate: AcceptedPair,
    now: u64,
) -> Result<Pending, LanError> {
    let parsed: PairHelloIn = serde_json::from_value(hello).unwrap_or(PairHelloIn {
        token: String::new(),
        schema: 0,
        device_id: String::new(),
        name: String::new(),
        hosts: None,
    });
    if parsed.schema > LAN_SCHEMA {
        refuse(&mut tls, "schema-newer")?;
        return Err(LanError::new("schema-newer"));
    }
    if parsed.schema < LAN_SCHEMA {
        refuse(&mut tls, "schema-older")?;
        return Err(LanError::new("schema-older"));
    }
    let hash = token_hash(&parsed.token);
    let expected = token_hash(&gate.token);
    if gate.consumed.load(Ordering::SeqCst) && ct_eq(&hash, &expected) {
        refuse(&mut tls, "pair-replayed")?;
        return Err(LanError::new("pair-replayed"));
    }
    if !ct_eq(&hash, &expected) {
        refuse(&mut tls, "pair-invalid")?;
        return Err(LanError::with_detail("pair-invalid", "token"));
    }
    if now >= gate.expires {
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
    if parsed.device_id.is_empty() || parsed.name.trim().is_empty() {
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
    let hosts = announced_hosts(parsed.hosts.as_ref());
    Ok(Pending {
        stream: tls,
        device_id: parsed.device_id,
        name: parsed.name,
        spki: peer,
        host,
        hosts,
        consumed: gate.consumed,
        busy: gate.busy,
    })
}

pub(super) fn finish_accepted_pair(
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
    let pending = validate_pair_hello(tls, hello, peer, gate, crate::unix_now())?;
    match on_pair {
        Some(handler) => handler(pending),
        None => {
            let _ = pending.reject();
            Err(LanError::with_detail("pair-invalid", "token"))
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
    progress: impl FnMut(&str),
) -> Result<Peer, LanError> {
    let never = AtomicBool::new(false);
    join_pair_with_stop(identity, offer, now, timeout, &never, progress)
}

/// Like `join_pair_with`, but polls `stop` so cancelling a pairing wait exits
/// within ~250 ms instead of blocking for `PREVIEW_WAIT`.
pub fn join_pair_with_stop(
    identity: &Identity,
    offer: &Offer,
    now: u64,
    timeout: Duration,
    stop: &AtomicBool,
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
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let (host, stream) = match rx.recv_timeout(remaining.min(PAIR_POLL)) {
            Ok(item) => item,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if stop.load(Ordering::SeqCst) {
            return Err(LanError::new("disconnected"));
        }
        let handshake_deadline = Instant::now() + remaining.min(Duration::from_secs(4));
        match pair_on_stream(
            stream,
            identity,
            offer,
            pin,
            &host,
            handshake_deadline,
            stop,
            &mut progress,
        ) {
            Ok(peer) => return Ok(peer),
            Err(err) if stop.load(Ordering::SeqCst) => return Err(err),
            Err(err) if matches!(err.code.as_str(), "tls" | "pair-pin" | "disconnected") => {
                last = err;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last)
}

#[allow(clippy::too_many_arguments)]
fn pair_on_stream(
    stream: TcpStream,
    identity: &Identity,
    offer: &Offer,
    pin: [u8; 32],
    host: &str,
    handshake_deadline: Instant,
    stop: &AtomicBool,
    progress: &mut impl FnMut(&str),
) -> Result<Peer, LanError> {
    if stop.load(Ordering::SeqCst) {
        return Err(LanError::new("disconnected"));
    }
    // The handshake is short and bounded by one absolute deadline. The wait
    // after the hello is the other person reading the request and pressing Accept.
    let mut tls = connect_tls_until(stream, identity, pin, handshake_deadline, Some(stop))?;
    if stop.load(Ordering::SeqCst) {
        return Err(LanError::new("disconnected"));
    }
    send_wire(
        &mut DeadlineIo::new(&mut tls, handshake_deadline, Some(stop)),
        &WireOut::PairHello {
            token: &offer.token,
            schema: LAN_SCHEMA,
            device_id: &identity.device_id,
            name: &identity.name,
            hosts: crate::discover::tailscale_hosts(),
        },
    )?;
    let await_deadline = Instant::now() + PREVIEW_WAIT;
    progress("awaiting");
    let reply = read_json_poll(&mut tls, await_deadline, PAIR_POLL, stop)?;
    if stop.load(Ordering::SeqCst) {
        return Err(LanError::new("disconnected"));
    }
    let kind = msg_type(&reply).unwrap_or("");
    if kind == "pair-reject" {
        return Err(LanError::new(msg_code(&reply, "pair-invalid")));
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
    send_wire(
        &mut DeadlineIo::new(&mut tls, await_deadline, Some(stop)),
        &WireOut::PairAck,
    )?;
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

fn refuse(stream: &mut ServerStream, code: &str) -> Result<(), LanError> {
    send_wire(stream, &WireOut::PairReject { code })
}
