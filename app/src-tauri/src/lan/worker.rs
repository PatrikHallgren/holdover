//! `LanHub` lifecycle, startup listener keeper, inbound dispatcher, and pairing/sync workers.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use holdover_core::LanChoice;
use holdover_lan::{
    decode_qr_image, is_tailscale, join_pair_with_stop, offer_qr, open_sync_many_with_stop,
    parse_offer, preview_value, sort_hosts, tailscale_hosts, tailscale_ipv6_only, unix_now,
    ClientSync, Identity, LanError, ListenerDoor, StreamAbort, SyncListener, DEFAULT_PORT,
    PREVIEW_WAIT, SYNC_HANDSHAKE,
};
use serde_json::Value;

use super::net::{
    lan_log, lan_log_detail, missing_tailscale, pair_detail, panic_text, report_panic_text,
    spki_pin, sync_addresses,
};
use super::state::{show_sync_error, LanMode, LanView};
use super::store::ArcCatalog;
use crate::store::Store;

/// How often startup retries the listener while Tailscale has no 100.x address.
const LISTEN_RETRY: Duration = Duration::from_secs(2);

/// How long the keeper sleeps while the listener worker is already healthy.
const LISTEN_HEALTHY_POLL: Duration = Duration::from_secs(15);

/// Minimum interval between repeated `not-tailscale` log lines.
const NOT_TAILSCALE_LOG_COOLDOWN: Duration = Duration::from_secs(60);

pub(super) const MAX_INBOUND_CONNS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    Inbound,
    Outbound,
}

struct ActiveStream {
    id: u64,
    kind: StreamKind,
    spki: Option<String>,
    handle: StreamAbort,
}

#[derive(Clone, Default)]
struct ActiveStreams {
    next_id: Arc<AtomicU64>,
    items: Arc<Mutex<Vec<ActiveStream>>>,
}

struct StreamGuard {
    id: u64,
    items: Arc<Mutex<Vec<ActiveStream>>>,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = self.items.lock() {
            list.retain(|entry| entry.id != self.id);
        }
    }
}

impl ActiveStreams {
    fn register(&self, kind: StreamKind, spki: Option<String>, handle: StreamAbort) -> StreamGuard {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut list) = self.items.lock() {
            list.push(ActiveStream {
                id,
                kind,
                spki,
                handle,
            });
        }
        StreamGuard {
            id,
            items: self.items.clone(),
        }
    }

    fn abort_all(&self) {
        let handles: Vec<StreamAbort> = self
            .items
            .lock()
            .map(|list| list.iter().map(|entry| entry.handle.clone()).collect())
            .unwrap_or_default();
        for handle in handles {
            handle.abort();
        }
    }

    fn abort_kind(&self, kind: StreamKind) {
        let handles: Vec<StreamAbort> = self
            .items
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|entry| entry.kind == kind)
                    .map(|entry| entry.handle.clone())
                    .collect()
            })
            .unwrap_or_default();
        for handle in handles {
            handle.abort();
        }
    }

    fn abort_peer(&self, spki: &str) {
        let handles: Vec<StreamAbort> = self
            .items
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|entry| entry.spki.is_none() || entry.spki.as_deref() == Some(spki))
                    .map(|entry| entry.handle.clone())
                    .collect()
            })
            .unwrap_or_default();
        for handle in handles {
            handle.abort();
        }
    }
}

pub struct LanHub {
    stop: Arc<AtomicBool>,
    pub(super) shared: Arc<Mutex<LanView>>,
    session: Arc<Mutex<Option<ClientSync>>>,
    sync_gen: Arc<AtomicU64>,
    dialing: Arc<AtomicU64>,
    pub(super) applying: Arc<AtomicU64>,
    serving: Arc<AtomicUsize>,
    decision: Arc<Mutex<Option<bool>>>,
    worker: Option<thread::JoinHandle<()>>,
    /// Accept-thread binds. A second listen while one is alive does not increment this.
    pub(super) binds: Arc<AtomicU64>,
    /// Times the startup socket was torn down. Pairing must leave this at zero.
    pub(super) replaced: Arc<AtomicU64>,
    door: Option<Arc<ListenerDoor>>,
    bound_port: u16,
    /// Bumped to cancel a pairing wait without closing the listener.
    pair_gen: Arc<AtomicU64>,
    keeper_stop: Arc<AtomicBool>,
    keeper: Option<thread::JoinHandle<()>>,
    active_streams: ActiveStreams,
}

impl Default for LanHub {
    fn default() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(Mutex::new(LanView::default())),
            session: Arc::new(Mutex::new(None)),
            sync_gen: Arc::new(AtomicU64::new(0)),
            dialing: Arc::new(AtomicU64::new(0)),
            applying: Arc::new(AtomicU64::new(0)),
            serving: Arc::new(AtomicUsize::new(0)),
            decision: Arc::new(Mutex::new(None)),
            worker: None,
            binds: Arc::new(AtomicU64::new(0)),
            replaced: Arc::new(AtomicU64::new(0)),
            door: None,
            bound_port: 0,
            pair_gen: Arc::new(AtomicU64::new(0)),
            keeper_stop: Arc::new(AtomicBool::new(false)),
            keeper: None,
            active_streams: ActiveStreams::default(),
        }
    }
}

/// Listen on 43720 for the life of the process. The Phone tab is not involved.
/// If Tailscale is not up yet, the same thread keeps trying until a 100.x
/// address appears. A later `ensure_listener` does not open a second socket.
pub fn arm_listener(hub: Arc<Mutex<LanHub>>, store: Arc<Mutex<Store>>) {
    let mut guard = hub.lock().unwrap_or_else(|err| err.into_inner());
    if guard
        .keeper
        .as_ref()
        .is_some_and(|handle| !handle.is_finished())
    {
        return;
    }
    guard.keeper_stop.store(false, Ordering::SeqCst);
    let thread_hub = hub.clone();
    let thread_store = store.clone();
    guard.keeper = Some(thread::spawn(move || {
        keep_listener(thread_hub, thread_store)
    }));
}

fn keep_listener(hub: Arc<Mutex<LanHub>>, store: Arc<Mutex<Store>>) {
    let keeper_stop = hub
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .keeper_stop
        .clone();
    let mut saw_tailscale = false;
    loop {
        if keeper_stop.load(Ordering::SeqCst) {
            break;
        }
        let alive = {
            let mut guard = hub.lock().unwrap_or_else(|err| err.into_inner());
            if keeper_stop.load(Ordering::SeqCst) {
                break;
            }
            if !guard.worker_alive() {
                let _ = guard.ensure_listener(store.clone());
            }
            guard.listener_up()
        };
        if alive {
            if !saw_tailscale {
                if let Some(host) = tailscale_hosts().first() {
                    lan_log("listen", "ok", host, DEFAULT_PORT);
                    saw_tailscale = true;
                }
            }
            if !sleep_or_stop(&keeper_stop, LISTEN_HEALTHY_POLL) {
                break;
            }
        } else {
            saw_tailscale = false;
            if !sleep_or_stop(&keeper_stop, LISTEN_RETRY) {
                break;
            }
        }
    }
}

/// Sleep in short slices so a test can stop the retry without waiting the
/// whole period. Returns false when the keeper was asked to stop.
fn sleep_or_stop(keeper_stop: &AtomicBool, total: Duration) -> bool {
    let slice = total / 20;
    for _ in 0..20 {
        if keeper_stop.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(slice);
    }
    true
}

struct SyncStart {
    store: Arc<Mutex<Store>>,
    addresses: Vec<SocketAddr>,
    identity: Identity,
    pin: [u8; 32],
    spki: String,
    include_location: bool,
    bound: Duration,
}

impl LanHub {
    pub fn status(&self, store: &Store) -> Result<Value, String> {
        let view = self
            .shared
            .lock()
            .map_err(|_| "the sync state is busy".to_string())?
            .clone();
        let peers = store.lan_peers()?;
        let name = store.lan_name()?;
        // Interface enumeration stays outside the sync lock. A phone sync
        // publishes its preview on another thread, and this call must not
        // hold that lock across a scan.
        let tails = tailscale_hosts();
        let ipv6 = tails.is_empty() && tailscale_ipv6_only();
        Ok(view.to_status_json(&name, &peers, &tails, ipv6))
    }

    fn remember_port(&self, store: &Store, port: u16) {
        if port != 0 {
            let _ = store.set_meta("lan_port", &port.to_string());
        }
    }

    fn shutdown_worker(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.active_streams.abort_kind(StreamKind::Inbound);
        // The accept loop notices the flag within a second and drops the
        // socket. Joining here is what frees 43720 for the next bind.
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished() {
                self.replaced.fetch_add(1, Ordering::SeqCst);
            }
            let _ = worker.join();
        }
        self.door = None;
        crate::phone::mdns_stop();
    }

    pub(super) fn take_session(&self) -> Option<ClientSync> {
        self.session.lock().ok().and_then(|mut slot| slot.take())
    }

    pub(super) fn abandon_sync(&self) {
        self.sync_gen.fetch_add(1, Ordering::SeqCst);
        self.dialing.store(0, Ordering::SeqCst);
        self.active_streams.abort_kind(StreamKind::Outbound);
        let _ = self.take_session();
    }

    pub fn stop(&mut self) {
        self.shutdown_worker();
        self.abandon_sync();
        self.active_streams.abort_all();
        if let Ok(mut view) = self.shared.lock() {
            *view = LanView::default();
        }
    }

    /// Revoke a forgotten peer immediately: reload listener pins and shut down
    /// any active inbound or outbound session involving that peer.
    pub fn revoke_peer(&mut self, store: Arc<Mutex<Store>>, spki: &str) {
        if let Some(door) = &self.door {
            if let Ok(guard) = store.lock() {
                if let (Ok(identity), Ok(pins)) = (guard.lan_identity(), guard.lan_pins()) {
                    let _ = door.reload(identity, pins);
                }
            }
        }
        self.active_streams.abort_peer(spki);
        let drop_preview = self
            .session
            .lock()
            .ok()
            .map(|mut slot| {
                let matches = slot
                    .as_ref()
                    .is_some_and(|session| session.peer().spki_hex == spki);
                if matches {
                    let _ = slot.take();
                }
                matches
            })
            .unwrap_or(false);
        if drop_preview {
            self.sync_gen.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut view) = self.shared.lock() {
                view.preview = None;
                if view.mode == LanMode::Preview {
                    view.mode = LanMode::Idle;
                }
            }
        }
    }

    /// Keep the startup listener on 43720. Pairing uses that same socket.
    pub fn ensure_listener(&mut self, store: Arc<Mutex<Store>>) -> Result<(), String> {
        let mode = self
            .shared
            .lock()
            .map(|view| view.mode)
            .unwrap_or(LanMode::Idle);
        if mode == LanMode::Joining || (mode == LanMode::Pair && self.worker_alive()) {
            return Ok(());
        }
        if mode == LanMode::Paired && self.worker_alive() {
            if let Ok(mut view) = self.shared.lock() {
                view.mode = LanMode::Listen;
                view.port = DEFAULT_PORT;
            }
            return Ok(());
        }
        if self.worker_alive() {
            return Ok(());
        }
        match self.listen(store) {
            Ok(()) => Ok(()),
            Err(err) if err == "port-busy" || err == "no-tailscale" => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub(super) fn sync_in_progress(&self) -> bool {
        if self.dialing.load(Ordering::SeqCst) != 0
            || self.applying.load(Ordering::SeqCst) != 0
            || self.serving.load(Ordering::SeqCst) != 0
        {
            return true;
        }
        if self
            .session
            .lock()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
        {
            return true;
        }
        self.shared
            .lock()
            .map(|view| view.is_sync_active())
            .unwrap_or(false)
    }

    fn note_busy(&self) {
        if let Ok(mut view) = self.shared.lock() {
            view.code = "sync-busy".into();
            view.detail = "already in progress".into();
        }
        lan_log_detail("sync-begin", "sync-busy", "already in progress");
    }

    pub fn cancel(&mut self, store: Arc<Mutex<Store>>) -> Result<(), String> {
        self.abandon_sync();
        self.active_streams.abort_all();
        let mode = self
            .shared
            .lock()
            .map(|view| view.mode)
            .unwrap_or(LanMode::Idle);
        if mode == LanMode::Pair {
            self.pair_gen.fetch_add(1, Ordering::SeqCst);
            if let Some(door) = &self.door {
                door.clear_pairing();
            }
            if let Ok(mut slot) = self.decision.lock() {
                *slot = None;
            }
            if let Ok(mut view) = self.shared.lock() {
                view.mode = LanMode::Listen;
                view.port = DEFAULT_PORT;
                view.clear_pair_fields();
            }
        } else if mode == LanMode::Joining {
            self.shutdown_worker();
            if let Ok(mut view) = self.shared.lock() {
                view.mode = LanMode::Idle;
                view.clear_pair_fields();
            }
        } else if let Ok(mut view) = self.shared.lock() {
            if view.mode == LanMode::Preview {
                view.mode = LanMode::Idle;
            }
            view.preview = None;
            if matches!(
                view.message.as_str(),
                "sync-reaching" | "sync-serving" | "sync-applying"
            ) {
                view.message.clear();
            }
            if view.code.starts_with("sync-") {
                view.code.clear();
                view.detail.clear();
            }
        }
        self.ensure_listener(store)
    }

    fn worker_alive(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }

    pub fn set_name(&mut self, store: &Store, name: &str) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 40 {
            return Err("lan-name".into());
        }
        store.set_meta("lan_name", trimmed)
    }

    pub fn pair_start(&mut self, store: Arc<Mutex<Store>>) -> Result<(), String> {
        let hosts = tailscale_hosts();
        if hosts.is_empty() {
            let code = if tailscale_ipv6_only() {
                "tailscale-ipv6"
            } else {
                "no-tailscale"
            };
            let detail = if code == "tailscale-ipv6" {
                "ipv6-only tailscale"
            } else {
                "no tailscale"
            };
            self.fail_visible(code, detail);
            lan_log_detail("pair-start", code, "host=none port=43720");
            return Err(code.into());
        }
        self.begin_pair(store, hosts, true)
    }

    /// Install a pairing token on the listener that is already running.
    /// The certificate is reloaded from the saved identity first, so the pin
    /// in the code is the key the socket presents. `tailscale_only` stays on
    /// for a real pair. Tests pass false so 127.0.0.1 can complete the handshake.
    pub(super) fn begin_pair(
        &mut self,
        store: Arc<Mutex<Store>>,
        hosts: Vec<String>,
        tailscale_only: bool,
    ) -> Result<(), String> {
        self.abandon_sync();
        self.pair_gen.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut slot) = self.decision.lock() {
            *slot = None;
        }
        if !self.worker_alive() {
            self.ensure_listener(store.clone())?;
        }
        let door = match self.door.clone() {
            Some(door) if self.worker_alive() && self.bound_port == DEFAULT_PORT => door,
            _ => {
                self.fail_visible("port-busy", "43720");
                lan_log_detail("pair-start", "port-busy", "port=43720");
                return Err("port-busy".into());
            }
        };
        let (identity, pins) = {
            let guard = store
                .lock()
                .map_err(|_| "the library is busy".to_string())?;
            (guard.lan_identity()?, guard.lan_pins()?)
        };
        door.reload(identity, pins).map_err(|err| err.code)?;
        door.set_tailscale_only(tailscale_only);
        let offer = door
            .arm_pairing(hosts.clone(), DEFAULT_PORT, unix_now())
            .map_err(|err| err.code)?;
        let svg = offer_qr(&offer).map_err(|err| err.code)?;
        {
            let mut view = self
                .shared
                .lock()
                .map_err(|_| "the sync state is busy".to_string())?;
            view.mode = LanMode::Pair;
            view.offer_url = offer.url();
            view.offer_svg = svg;
            view.expires = offer.expires;
            view.port = offer.port;
            view.pending_name.clear();
            view.pending_fp.clear();
            view.message = String::new();
            view.code = String::new();
            view.detail.clear();
        }
        if let Ok(guard) = store.lock() {
            self.remember_port(&guard, offer.port);
        }
        lan_log(
            "pair-start",
            "ok",
            hosts.first().map(String::as_str).unwrap_or(""),
            offer.port,
        );
        Ok(())
    }

    pub fn pair_join(&mut self, store: Arc<Mutex<Store>>, code: &str) -> Result<(), String> {
        let mut offer = match parse_offer(code.trim()) {
            Ok(offer) => offer,
            Err(err) => {
                self.note(&err.code, "");
                return Err(err.code);
            }
        };
        if unix_now() >= offer.expires {
            self.note("pair-expired", "");
            return Err("pair-expired".into());
        }
        offer.port = DEFAULT_PORT;
        offer.hosts.retain(|host| is_tailscale(host));
        if offer.hosts.is_empty() {
            self.fail_visible("need-tailscale", "no tailscale");
            lan_log_detail("pair-join", "need-tailscale", "host=none port=43720");
            return Err("need-tailscale".into());
        }
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let identity = {
            let guard = store
                .lock()
                .map_err(|_| "the library is busy".to_string())?;
            guard.lan_identity()?
        };
        self.note("", "reaching");
        if let Ok(mut view) = self.shared.lock() {
            view.mode = LanMode::Joining;
        }
        let shared = self.shared.clone();
        let stop_flag = stop.clone();
        thread::spawn(move || {
            let result = join_pair_with_stop(
                &identity,
                &offer,
                unix_now(),
                Duration::from_secs(8),
                &stop_flag,
                |phase| {
                    if stop_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Ok(mut view) = shared.lock() {
                        if view.mode == LanMode::Joining {
                            view.message = phase.to_string();
                            view.code.clear();
                        }
                    }
                },
            );
            if stop_flag.load(Ordering::SeqCst) {
                return;
            }
            match result {
                Ok(mut peer) => {
                    let mut hosts = offer.hosts.clone();
                    if is_tailscale(&peer.host) && !hosts.iter().any(|host| host == &peer.host) {
                        hosts.push(peer.host.clone());
                    }
                    hosts.retain(|host| is_tailscale(host));
                    sort_hosts(&mut hosts);
                    peer.host = hosts.join(",");
                    peer.port = DEFAULT_PORT;
                    if let Ok(guard) = store.lock() {
                        let _ = guard.save_peer(&peer);
                    }
                    if stop_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Ok(mut view) = shared.lock() {
                        view.mode = LanMode::Paired;
                        view.message = peer.name;
                        view.code.clear();
                        view.detail.clear();
                    }
                    lan_log("pair-join", "ok", &peer.host, DEFAULT_PORT);
                }
                Err(err) => {
                    let detail = pair_detail(&offer.hosts, &err.code);
                    if let Ok(mut view) = shared.lock() {
                        view.mode = LanMode::Idle;
                        view.message.clear();
                        view.code = err.code.clone();
                        view.detail = detail.clone();
                    }
                    lan_log_detail("pair-join", &err.code, &detail);
                }
            }
        });
        Ok(())
    }

    fn note(&self, code: &str, message: &str) {
        if let Ok(mut view) = self.shared.lock() {
            view.mode = if message == "reaching" {
                LanMode::Joining
            } else {
                LanMode::Idle
            };
            view.code = code.to_string();
            view.message = message.to_string();
        }
    }

    pub fn pair_decide(&mut self, accept: bool) -> Result<(), String> {
        let mut slot = self
            .decision
            .lock()
            .map_err(|_| "the sync state is busy".to_string())?;
        let view = self
            .shared
            .lock()
            .map_err(|_| "the sync state is busy".to_string())?;
        if view.pending_name.is_empty() || view.pending_fp.is_empty() {
            return Err("lan-no-pending".into());
        }
        drop(view);
        *slot = Some(accept);
        Ok(())
    }

    pub fn listen(&mut self, store: Arc<Mutex<Store>>) -> Result<(), String> {
        if self.listener_up() {
            return Ok(());
        }
        self.shutdown_worker();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let (identity, pins) = {
            let guard = store
                .lock()
                .map_err(|_| "the library is busy".to_string())?;
            (guard.lan_identity()?, guard.lan_pins()?)
        };
        #[cfg(not(test))]
        let mut listener = SyncListener::bind_tailscale_on(identity, pins, DEFAULT_PORT)
            .map_err(|err| err.code)?;
        #[cfg(test)]
        let mut listener =
            SyncListener::bind_on(identity, pins, DEFAULT_PORT).map_err(|err| err.code)?;
        if listener.port != DEFAULT_PORT {
            drop(listener);
            let already = self
                .shared
                .lock()
                .map(|view| view.code == "port-busy")
                .unwrap_or(false);
            self.fail_visible("port-busy", "43720");
            if !already {
                lan_log_detail("listen", "port-busy", "port=43720");
            }
            return Err("port-busy".into());
        }
        listener.accept_tailscale_only();
        self.door = Some(listener.share());
        self.bound_port = listener.port;
        let tails = tailscale_hosts();
        {
            let mut view = self
                .shared
                .lock()
                .map_err(|_| "the sync state is busy".to_string())?;
            view.mode = LanMode::Listen;
            view.port = DEFAULT_PORT;
            if view.code == "port-busy" {
                view.code.clear();
                view.detail.clear();
            }
        }
        if let Ok(guard) = store.lock() {
            self.remember_port(&guard, DEFAULT_PORT);
        }
        if let Some(host) = tails.first() {
            lan_log("listen", "ok", host, DEFAULT_PORT);
        } else if tailscale_ipv6_only() {
            lan_log_detail("listen", "tailscale-ipv6", "host=none port=43720");
        } else {
            lan_log_detail("listen", "no-tailscale", "host=none port=43720");
        }
        let ctx = self.listen_ctx(store);
        self.binds.fetch_add(1, Ordering::SeqCst);
        self.worker = Some(thread::spawn(move || listen_loop(listener, stop, ctx)));
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn disarm_keeper(&mut self) -> Option<thread::JoinHandle<()>> {
        self.keeper_stop.store(true, Ordering::SeqCst);
        self.shutdown_worker();
        self.keeper.take()
    }

    fn listener_up(&self) -> bool {
        if !self.worker_alive() {
            return false;
        }
        self.shared
            .lock()
            .map(|view| view.is_listening())
            .unwrap_or(false)
    }

    pub fn sync_begin(
        &mut self,
        store: Arc<Mutex<Store>>,
        host: &str,
        _port: u16,
        spki: &str,
        include_location: bool,
    ) -> Result<(), String> {
        if self.sync_in_progress() {
            self.note_busy();
            return Err("sync-busy".into());
        }
        let (identity, peers) = {
            let guard = store
                .lock()
                .map_err(|_| "the library is busy".to_string())?;
            (guard.lan_identity()?, guard.lan_peers()?)
        };
        let saved = peers
            .as_array()
            .and_then(|items| items.iter().find(|peer| peer["spki"] == spki));
        let addresses = sync_addresses(host, saved);
        if addresses.is_empty() || spki_pin(spki).is_err() {
            let (code, detail) = missing_tailscale(host.trim());
            self.fail_visible(code, &detail);
            lan_log_detail("sync-begin", code, &detail);
            return Err(code.into());
        }
        let pin = spki_pin(spki)?;
        self.begin_sync(SyncStart {
            store,
            addresses,
            identity,
            pin,
            spki: spki.to_string(),
            include_location,
            bound: SYNC_HANDSHAKE,
        });
        Ok(())
    }

    fn begin_sync(&mut self, start: SyncStart) {
        let SyncStart {
            store,
            addresses,
            identity,
            pin,
            spki,
            include_location,
            bound,
        } = start;
        if self.sync_in_progress() {
            self.note_busy();
            return;
        }
        self.abandon_sync();
        let generation = self.sync_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.dialing.store(generation, Ordering::SeqCst);
        if let Ok(mut view) = self.shared.lock() {
            view.message = "sync-reaching".into();
            view.code.clear();
            view.detail.clear();
            view.preview = None;
        }
        let shared = self.shared.clone();
        let session_slot = self.session.clone();
        let sync_gen = self.sync_gen.clone();
        let dialing = self.dialing.clone();
        let active_streams = self.active_streams.clone();
        let dial_stop = Arc::new(AtomicBool::new(false));
        let dial_guard = active_streams.register(
            StreamKind::Outbound,
            Some(spki.clone()),
            StreamAbort::from_stop(dial_stop.clone()),
        );
        thread::spawn(move || {
            let _dial_guard = dial_guard;
            let store_for_peer = store.clone();
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                let mut catalog =
                    ArcCatalog::new(store.clone()).map_err(|_| LanError::new("busy"))?;
                open_sync_many_with_stop(
                    &mut catalog,
                    &identity,
                    &addresses,
                    pin,
                    include_location,
                    bound,
                    dial_stop.clone(),
                )
            }));
            if dialing
                .compare_exchange(generation, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            if sync_gen.load(Ordering::SeqCst) != generation {
                return;
            }
            match outcome {
                Ok(Ok(session)) => {
                    if sync_gen.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    let used_host = session.peer().host.clone();
                    let used_port = session.peer().port;
                    let preview = preview_value(&session.preview);
                    if let Ok(mut slot) = session_slot.lock() {
                        *slot = Some(session);
                    }
                    if let Ok(mut view) = shared.lock() {
                        view.mode = LanMode::Preview;
                        view.preview = Some(preview);
                        view.message.clear();
                        view.code.clear();
                        view.detail.clear();
                    }
                    if let Ok(guard) = store_for_peer.lock() {
                        let _ = guard.remember_peer_addr(&spki, &used_host, used_port);
                    }
                    lan_log("sync-begin", "ok", &used_host, used_port);
                }
                Ok(Err(err)) if err.code == "sync-yield" => {
                    if let Ok(mut view) = shared.lock() {
                        if view.message == "sync-reaching" && view.mode != LanMode::Preview {
                            view.message.clear();
                        }
                    }
                    lan_log_detail("sync-begin", "sync-yield", "");
                }
                Ok(Err(err)) => {
                    let code = if matches!(
                        err.code.as_str(),
                        "sync-unreachable" | "disconnected" | "tls"
                    ) {
                        "sync-unreachable"
                    } else {
                        err.code.as_str()
                    };
                    let detail = err.detail.replace("unauthorized", "auth failed");
                    show_sync_error(&shared, code, &detail);
                    lan_log_detail("sync-begin", code, &detail);
                }
                Err(payload) => {
                    let text = panic_text(&payload);
                    report_panic_text(&text);
                    show_sync_error(&shared, "sync-failed", &text);
                    lan_log_detail("sync-begin", "sync-failed", &text);
                }
            }
        });
    }

    #[cfg(test)]
    pub(super) fn begin_sync_for_test(
        &mut self,
        store: Arc<Mutex<Store>>,
        address: SocketAddr,
        pin: [u8; 32],
        spki: &str,
        bound: Duration,
    ) {
        let identity = store
            .lock()
            .expect("library")
            .lan_identity()
            .expect("identity");
        self.begin_sync(SyncStart {
            store,
            addresses: vec![address],
            identity,
            pin,
            spki: spki.to_string(),
            include_location: false,
            bound,
        });
    }

    /// Listen on an ephemeral port without the Tailscale filter, for tests.
    #[cfg(test)]
    pub(super) fn listen_for_test(&mut self, store: Arc<Mutex<Store>>) -> Result<u16, String> {
        self.shutdown_worker();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let (identity, pins) = {
            let guard = store
                .lock()
                .map_err(|_| "the library is busy".to_string())?;
            (guard.lan_identity()?, guard.lan_pins()?)
        };
        let listener = SyncListener::bind(identity, pins).map_err(|err| err.code)?;
        let port = listener.port;
        self.door = Some(listener.share());
        self.bound_port = port;
        {
            let mut view = self
                .shared
                .lock()
                .map_err(|_| "the sync state is busy".to_string())?;
            view.mode = LanMode::Listen;
            view.port = port;
            view.message.clear();
            view.code.clear();
        }
        let ctx = self.listen_ctx(store);
        self.worker = Some(thread::spawn(move || listen_loop(listener, stop, ctx)));
        Ok(port)
    }

    #[cfg(test)]
    pub(super) fn allow_local_for_test(&self) {
        if let Some(door) = &self.door {
            door.set_tailscale_only(false);
        }
    }

    fn fail_visible(&self, code: &str, detail: &str) {
        if let Ok(mut view) = self.shared.lock() {
            view.fail_visible(code, detail);
        }
    }

    pub fn sync_apply(&mut self, store: Arc<Mutex<Store>>, choices: &Value) -> Result<(), String> {
        let session = self.take_session().ok_or("lan-no-preview")?;
        let parsed = parse_choice_map(choices)?;
        let abort_handle = session.abort_handle();
        let peer_spki = session.peer().spki_hex.clone();
        let stream_guard =
            self.active_streams
                .register(StreamKind::Outbound, Some(peer_spki), abort_handle);
        let generation = self.sync_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.applying.store(generation, Ordering::SeqCst);
        if let Ok(mut view) = self.shared.lock() {
            view.message = "sync-applying".into();
            view.code.clear();
        }
        let shared = self.shared.clone();
        let sync_gen = self.sync_gen.clone();
        let applying = self.applying.clone();
        thread::spawn(move || {
            let _stream_guard = stream_guard;
            let _guard = ApplyGuard {
                applying,
                generation,
            };
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                let mut catalog = ArcCatalog::new(store)?;
                session
                    .finish(&mut catalog, &parsed)
                    .map_err(|err| err.code)
            }));
            if sync_gen.load(Ordering::SeqCst) != generation {
                return;
            }
            match outcome {
                Ok(Ok(())) => {
                    if let Ok(mut view) = shared.lock() {
                        view.mode = LanMode::Done;
                        view.preview = None;
                        view.code.clear();
                        view.detail.clear();
                        view.message = "applied".into();
                    }
                    lan_log_detail("sync-apply", "ok", "host=none port=0");
                }
                Ok(Err(code)) => {
                    show_sync_error(&shared, &code, "");
                    lan_log_detail("sync-apply", &code, "host=none port=0");
                }
                Err(payload) => {
                    let text = panic_text(&payload);
                    report_panic_text(&text);
                    show_sync_error(&shared, "sync-failed", &text);
                    lan_log_detail("sync-apply", "sync-failed", &text);
                }
            }
        });
        Ok(())
    }

    pub fn session_cancel(&mut self) {
        self.abandon_sync();
        if let Ok(mut view) = self.shared.lock() {
            view.preview = None;
            if view.mode == LanMode::Preview {
                view.mode = LanMode::Idle;
            }
        }
    }

    pub fn decode(&self, bytes: &[u8]) -> Result<String, String> {
        decode_qr_image(bytes).map_err(|err| err.code)
    }

    fn listen_ctx(&self, store: Arc<Mutex<Store>>) -> ListenCtx {
        ListenCtx {
            store,
            shared: self.shared.clone(),
            dialing: self.dialing.clone(),
            serving: self.serving.clone(),
            decision: self.decision.clone(),
            pair_gen: self.pair_gen.clone(),
            active_streams: self.active_streams.clone(),
        }
    }
}

struct PairFinish<'a> {
    name: &'a str,
    device: &'a str,
    shared: &'a Mutex<LanView>,
    store: &'a Mutex<Store>,
    decision: &'a Mutex<Option<bool>>,
    pair_gen: &'a AtomicU64,
    expected: u64,
    door: &'a ListenerDoor,
}

fn disarm_pair_view(shared: &Mutex<LanView>, door: &ListenerDoor, code: Option<&str>) {
    door.clear_pairing();
    if let Ok(mut view) = shared.lock() {
        if view.mode == LanMode::Pair {
            view.mode = LanMode::Listen;
        }
        view.clear_pair_fields();
        if let Some(code) = code {
            view.code = code.to_string();
        }
    }
}

fn finish_desktop_pair(
    pending: holdover_lan::Pending,
    desk: PairFinish<'_>,
) -> Result<(), LanError> {
    if let Ok(mut view) = desk.shared.lock() {
        view.pending_name = pending.name().to_string();
        view.pending_fp = pending.fingerprint();
        view.code.clear();
    }
    let answer = wait_decision(desk.decision, desk.pair_gen, desk.expected);
    if let Ok(mut view) = desk.shared.lock() {
        view.pending_name.clear();
        view.pending_fp.clear();
    }
    match answer {
        Some(true) => {
            let mut hosts = pending.client_hosts().to_vec();
            match pending.accept_with(desk.name, desk.device) {
                Ok(mut peer) => {
                    desk.door.clear_pairing();
                    if is_tailscale(&peer.host) && !hosts.iter().any(|item| item == &peer.host) {
                        hosts.push(peer.host.clone());
                    }
                    hosts.retain(|item| is_tailscale(item));
                    sort_hosts(&mut hosts);
                    peer.host = hosts.join(",");
                    peer.port = DEFAULT_PORT;
                    if let Ok(guard) = desk.store.lock() {
                        let _ = guard.save_peer(&peer);
                    }
                    if let Ok(mut view) = desk.shared.lock() {
                        view.mode = LanMode::Paired;
                        view.message = peer.name;
                        view.offer_svg.clear();
                        view.offer_url.clear();
                        view.code.clear();
                    }
                    Ok(())
                }
                Err(err) => {
                    disarm_pair_view(desk.shared, desk.door, Some(&err.code));
                    lan_log_detail("pair-accept", &err.code, "");
                    Err(err)
                }
            }
        }
        Some(false) => {
            let _ = pending.reject();
            disarm_pair_view(desk.shared, desk.door, None);
            lan_log_detail("pair-decide", "rejected", "");
            Ok(())
        }
        None => {
            let _ = pending.reject();
            if desk.pair_gen.load(Ordering::SeqCst) == desk.expected {
                disarm_pair_view(desk.shared, desk.door, Some("pair-expired"));
                lan_log_detail("pair-decide", "timeout", "");
            }
            Err(LanError::new("disconnected"))
        }
    }
}

fn wait_decision(
    decision: &Mutex<Option<bool>>,
    pair_gen: &AtomicU64,
    expected: u64,
) -> Option<bool> {
    let start = std::time::Instant::now();
    while start.elapsed() < PREVIEW_WAIT {
        if pair_gen.load(Ordering::SeqCst) != expected {
            return None;
        }
        if let Ok(mut slot) = decision.lock() {
            if let Some(answer) = slot.take() {
                return Some(answer);
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    None
}

pub(super) fn handshake_result(code: &str, detail: &str) -> Option<&'static str> {
    if detail == "pin" {
        Some("pin-mismatch")
    } else if detail == "token" {
        Some("unknown-token")
    } else if code == "tls" {
        Some("tls")
    } else {
        None
    }
}

#[derive(Clone)]
struct ListenCtx {
    store: Arc<Mutex<Store>>,
    shared: Arc<Mutex<LanView>>,
    dialing: Arc<AtomicU64>,
    serving: Arc<AtomicUsize>,
    decision: Arc<Mutex<Option<bool>>>,
    pair_gen: Arc<AtomicU64>,
    active_streams: ActiveStreams,
}

pub(super) struct InboundSlot(Arc<AtomicUsize>);

impl Drop for InboundSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) fn try_acquire_inbound(active: &Arc<AtomicUsize>) -> Option<InboundSlot> {
    loop {
        let current = active.load(Ordering::SeqCst);
        if current >= MAX_INBOUND_CONNS {
            return None;
        }
        if active
            .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return Some(InboundSlot(active.clone()));
        }
    }
}

struct ApplyGuard {
    applying: Arc<AtomicU64>,
    generation: u64,
}

impl Drop for ApplyGuard {
    fn drop(&mut self) {
        let _ =
            self.applying
                .compare_exchange(self.generation, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

fn listen_loop(mut listener: SyncListener, stop: Arc<AtomicBool>, ctx: ListenCtx) {
    let active_conns = Arc::new(AtomicUsize::new(0));
    let door = listener.share();
    let mut last_not_tailscale_log: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        match listener.accept_sync(Duration::from_secs(1)) {
            Ok(mut accepted) => {
                if let Some(slot) = try_acquire_inbound(&active_conns) {
                    let conn_stop = Arc::new(AtomicBool::new(false));
                    accepted.set_stop(conn_stop);
                    let stream_guard = ctx.active_streams.register(
                        StreamKind::Inbound,
                        None,
                        accepted.abort_handle(),
                    );
                    let ctx = ctx.clone();
                    let door = door.clone();
                    thread::spawn(move || {
                        let _slot = slot;
                        let _stream_guard = stream_guard;
                        serve_inbound(ctx, door, accepted);
                    });
                } else {
                    drop(accepted);
                }
            }
            Err(err) if err.code == "disconnected" => {}
            Err(err) => {
                if err.code == "not-tailscale" {
                    let should_log = last_not_tailscale_log
                        .is_none_or(|prev| prev.elapsed() >= NOT_TAILSCALE_LOG_COOLDOWN);
                    if should_log {
                        last_not_tailscale_log = Some(Instant::now());
                        lan_log_detail("listen", "not-tailscale", "host=other port=43720");
                    }
                }
            }
        }
    }
    ctx.active_streams.abort_kind(StreamKind::Inbound);
    if let Ok(mut view) = ctx.shared.lock() {
        if view.mode == LanMode::Listen {
            view.mode = LanMode::Idle;
        }
    }
}

fn serve_inbound(
    ctx: ListenCtx,
    door: Arc<ListenerDoor>,
    mut accepted: holdover_lan::AcceptedSync,
) {
    let ListenCtx {
        store,
        shared,
        dialing,
        serving,
        decision,
        pair_gen,
        active_streams: _,
    } = ctx;
    let was_pair = Arc::new(AtomicBool::new(false));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        let pins = {
            let guard = store.lock().map_err(|_| LanError::new("busy"))?;
            guard.lan_pins().map_err(LanError::new)?
        };
        accepted.set_pins(pins);
        let server_name = accepted.local_name().to_string();
        let server_device = accepted.local_device().to_string();
        let shared_pair = shared.clone();
        let store_pair = store.clone();
        let decision_pair = decision.clone();
        let pair_gen_pair = pair_gen.clone();
        let door_pair = door.clone();
        let was_pair_cb = was_pair.clone();
        let expected_gen = pair_gen.load(Ordering::SeqCst);
        accepted.on_pair(move |pending| {
            was_pair_cb.store(true, Ordering::SeqCst);
            finish_desktop_pair(
                pending,
                PairFinish {
                    name: &server_name,
                    device: &server_device,
                    shared: shared_pair.as_ref(),
                    store: store_pair.as_ref(),
                    decision: decision_pair.as_ref(),
                    pair_gen: pair_gen_pair.as_ref(),
                    expected: expected_gen,
                    door: door_pair.as_ref(),
                },
            )
        });
        let mut catalog = ArcCatalog::new(store).map_err(LanError::new)?;
        let shared_stage = shared.clone();
        accepted.serve(&mut catalog, &dialing, &serving, |stage| {
            lan_log_detail("sync-serve", "ok", &format!("stage={stage}"));
            if stage == "hello" && dialing.load(Ordering::SeqCst) == 0 {
                if let Ok(mut view) = shared_stage.lock() {
                    if view.mode != LanMode::Preview
                        && view.mode != LanMode::Pair
                        && view.message != "sync-reaching"
                    {
                        view.message = "sync-serving".into();
                        view.code.clear();
                    }
                }
            }
        })
    }));
    match outcome {
        Ok(Ok(())) => {
            if was_pair.load(Ordering::SeqCst) {
                return;
            }
            if let Ok(mut view) = shared.lock() {
                if view.mode == LanMode::Pair || view.mode == LanMode::Paired {
                    return;
                }
                if view.mode != LanMode::Preview && view.message != "sync-reaching" {
                    view.message = "applied".into();
                    view.code.clear();
                    view.detail.clear();
                }
            }
        }
        Ok(Err(err))
            if matches!(
                err.code.as_str(),
                "disconnected" | "not-tailscale" | "sync-yield" | "sync-busy"
            ) =>
        {
            if let Ok(mut view) = shared.lock() {
                if view.message == "sync-serving" && view.mode != LanMode::Preview {
                    view.message.clear();
                }
            }
            if err.code == "not-tailscale" {
                lan_log_detail("listen", "not-tailscale", "host=other port=43720");
            }
            if let Some(why) = handshake_result(&err.code, &err.detail) {
                lan_log_detail("handshake", why, "host=none port=43720");
            }
        }
        Ok(Err(err)) => {
            if let Some(why) = handshake_result(&err.code, &err.detail) {
                lan_log_detail("handshake", why, "host=none port=43720");
            }
            if let Ok(mut view) = shared.lock() {
                if view.mode != LanMode::Preview && view.message != "sync-reaching" {
                    view.code = err.code;
                }
            }
        }
        Err(payload) => {
            let text = panic_text(&payload);
            report_panic_text(&text);
            show_sync_error(&shared, "sync-failed", &text);
        }
    }
}

fn parse_choice_map(value: &Value) -> Result<BTreeMap<String, LanChoice>, String> {
    let mut out = BTreeMap::new();
    let Some(map) = value.as_object() else {
        return Ok(out);
    };
    for (id, choice) in map {
        let parsed = LanChoice::parse(choice).ok_or("unresolved")?;
        out.insert(id.clone(), parsed);
    }
    Ok(out)
}
