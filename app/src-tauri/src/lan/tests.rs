//! Unit and integration tests for the desktop/phone LAN sync layer.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use holdover_core::{LanCommit, MergeStatus, Stamped, SyncBase};
use holdover_lan::{
    is_tailscale_ipv6, join_pair_with, open_sync, parse_offer, tailscale_hosts,
    tailscale_ipv6_only, unix_now, Peer, SyncListener, DEFAULT_PORT,
};
use rusqlite::params;
use serde_json::{json, Value};

use super::net::{missing_tailscale, panic_text, report_panic_text, sync_addresses};
use super::state::{show_sync_error, LanMode, LanView};
use super::store::ArcCatalog;
use super::worker::{
    arm_listener, handshake_result, try_acquire_inbound, LanHub, MAX_INBOUND_CONNS,
};
use crate::store::Store;

/// Tests that bind 43720 take this so they do not steal the port from each other.
fn listen_port_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

#[test]
fn lan_mode_wire_strings_match_frontend_protocol() {
    assert_eq!(LanMode::Idle.as_str(), "idle");
    assert_eq!(LanMode::Listen.as_str(), "listen");
    assert_eq!(LanMode::Pair.as_str(), "pair");
    assert_eq!(LanMode::Paired.as_str(), "paired");
    assert_eq!(LanMode::Joining.as_str(), "joining");
    assert_eq!(LanMode::Preview.as_str(), "preview");
    assert_eq!(LanMode::Done.as_str(), "done");
}

#[test]
fn sync_dials_only_the_tailscale_address_on_the_fixed_port() {
    let saved = json!({
        "host": "192.168.1.9,100.64.0.2",
        "port": 0,
        "spki": "abc",
    });
    let addrs = sync_addresses("", Some(&saved));
    assert_eq!(addrs.len(), 1);
    assert_eq!(addrs[0].to_string(), "100.64.0.2:43720");
    assert!(sync_addresses("192.168.1.9", Some(&saved)).is_empty());
    assert_eq!(
        sync_addresses("100.127.1.4", Some(&saved))[0].to_string(),
        "100.127.1.4:43720"
    );
    assert!(sync_addresses("localhost", None).is_empty());
    assert!(sync_addresses("", None).is_empty());
    assert!(sync_addresses("fd7a:115c:a1e0::1", None).is_empty());
    let (code, detail) = missing_tailscale("fd7a:115c:a1e0::1");
    assert_eq!(code, "tailscale-ipv6");
    assert!(detail.contains("ipv6-only tailscale"));
    assert!(!detail.contains("no tailscale"));
    assert_eq!(missing_tailscale("192.168.1.9").0, "no-tailscale");
    assert_eq!(missing_tailscale("").0, "need-tailscale");
    assert!(is_tailscale_ipv6("[fd7a:115c:a1e0:abcd::1]"));
    assert!(!is_tailscale_ipv6("fd7a:115c:a1df::1"));
    assert!(!is_tailscale_ipv6("100.64.0.2"));
}

#[test]
fn a_rolled_back_apply_leaves_no_new_blob() {
    use sha2::{Digest, Sha256};

    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-blob-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("desk.db")).unwrap();
    {
        let extra = rusqlite::Connection::open(dir.join("desk.db")).unwrap();
        extra
            .execute_batch(
                "CREATE TRIGGER fail_apply BEFORE INSERT ON records
                 BEGIN SELECT RAISE(ABORT, 'forced'); END;",
            )
            .unwrap();
    }
    let bytes = b"%PDF-1.4 rollback";
    let hash = {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let digest = Sha256::digest(bytes);
        let mut text = String::with_capacity(64);
        for byte in digest {
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 0x0f) as usize] as char);
        }
        text
    };
    let broken = LanCommit {
        writes: vec![Stamped {
            record: holdover_core::SyncRecord {
                id: "would-roll-back".into(),
                kind: "rifle".into(),
                created_at: "2026-11-12T00:00:00.000Z".into(),
                updated_at: "2026-11-12T00:00:00.000Z".into(),
                revision: 1,
                deleted_at: None,
                device_id: "desk".into(),
                body: json!({}),
            },
            fields: BTreeMap::new(),
        }],
        bases: Vec::new(),
        expected_local: BTreeMap::new(),
    };
    assert!(store
        .lan_apply(&broken, &[(hash.clone(), bytes.to_vec())], false)
        .is_err());
    let blob = dir.join("desk.blobs").join(&hash);
    assert!(!blob.exists(), "a rolled-back apply left a blob file");
    {
        let extra = rusqlite::Connection::open(dir.join("desk.db")).unwrap();
        extra.execute_batch("DROP TRIGGER fail_apply;").unwrap();
    }
    let kept = LanCommit {
        writes: vec![Stamped {
            record: holdover_core::SyncRecord {
                id: "ok".into(),
                kind: "rifle".into(),
                created_at: "2026-11-12T00:00:00.000Z".into(),
                updated_at: "2026-11-12T00:00:00.000Z".into(),
                revision: 1,
                deleted_at: None,
                device_id: "desk".into(),
                body: json!({"label": "Kept"}),
            },
            fields: BTreeMap::new(),
        }],
        bases: Vec::new(),
        expected_local: BTreeMap::new(),
    };
    store
        .lan_apply(&kept, &[(hash.clone(), bytes.to_vec())], false)
        .unwrap();
    assert!(blob.is_file(), "a committed apply did not store the blob");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ready_reuses_the_listener_and_a_new_pair_uses_that_port() {
    let _port = listen_port_lock();
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-port-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("desk.db")).unwrap();
    let other = holdover_lan::new_identity("phone", "Pocket").unwrap();
    store
        .save_peer(&holdover_lan::Peer {
            device_id: other.device_id.clone(),
            name: other.name.clone(),
            spki_hex: other.spki_hex.clone(),
            spki: other.spki,
            host: "192.168.1.9,100.64.0.2".into(),
            port: 0,
        })
        .unwrap();
    store.set_meta("lan_port", "41189").unwrap();
    let probe = std::net::TcpListener::bind("0.0.0.0:43720");
    let stable_free = probe.is_ok();
    drop(probe);
    if !stable_free {
        return;
    }
    let store = Arc::new(Mutex::new(store));
    let mut hub = LanHub::default();
    hub.listen(store.clone()).unwrap();
    let first = hub.status(&store.lock().unwrap()).unwrap()["port"]
        .as_u64()
        .unwrap();
    if stable_free {
        assert_eq!(
            first, 43720,
            "a remembered random port must not win over 43720"
        );
    }
    assert_ne!(first, 0);
    let still_held = std::net::TcpListener::bind(("0.0.0.0", first as u16)).is_err();
    assert!(still_held, "the first Ready is not accepting");
    hub.listen(store.clone()).unwrap();
    let second = hub.status(&store.lock().unwrap()).unwrap()["port"]
        .as_u64()
        .unwrap();
    assert_eq!(second, first, "the second listen opened a new port");
    if tailscale_hosts().is_empty() {
        let err = hub.pair_start(store.clone()).unwrap_err();
        let expected = if tailscale_ipv6_only() {
            "tailscale-ipv6"
        } else {
            "no-tailscale"
        };
        assert_eq!(err, expected);
        assert!(hub.status(&store.lock().unwrap()).unwrap()["listening"]
            .as_bool()
            .unwrap());
    } else {
        hub.pair_start(store.clone()).unwrap();
        let paired = hub.status(&store.lock().unwrap()).unwrap()["port"]
            .as_u64()
            .unwrap();
        assert_eq!(paired, 43720);
    }
    hub.stop();
    if stable_free {
        let closed = std::net::TcpListener::bind("0.0.0.0:43720");
        assert!(closed.is_ok(), "Cancel left 43720 open");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_sqlite_libraries_merge_independent_fields_over_tls() {
    let dir = std::env::temp_dir().join(format!("holdover-lan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let body = json!({
        "label": "Alpha",
        "sight_height": "38 mm",
        "twist": "1:8",
        "serial": "SECRET-DESK",
    });
    let saved = desk.save_rifle(&body).unwrap();
    let id = saved["id"].as_str().unwrap().to_string();
    copy_record(&desk, &phone, &id);
    anchor(&desk, &id);
    anchor(&phone, &id);
    desk.save_rifle(&json!({
        "id": id,
        "label": "Desk name",
        "sight_height": "38 mm",
        "twist": "1:8",
        "notes": "old",
        "serial": "SECRET-DESK",
    }))
    .unwrap();
    phone
        .save_rifle(&json!({
            "id": id,
            "label": "Alpha",
            "sight_height": "40 mm",
            "twist": "1:8",
            "serial": "SECRET-PHONE",
        }))
        .unwrap();
    // The copy shared the first stamp. Each later save moves only its own field.
    let desk_key = desk.lan_identity().unwrap();
    let phone_key = phone.lan_identity().unwrap();
    desk.save_peer(&Peer {
        device_id: phone_key.device_id.clone(),
        name: "Phone".into(),
        spki_hex: phone_key.spki_hex.clone(),
        spki: phone_key.spki,
        host: "100.64.0.2".into(),
        port: DEFAULT_PORT,
    })
    .unwrap();
    phone
        .save_peer(&Peer {
            device_id: desk_key.device_id.clone(),
            name: "Desk".into(),
            spki_hex: desk_key.spki_hex.clone(),
            spki: desk_key.spki,
            host: "100.64.0.1".into(),
            port: DEFAULT_PORT,
        })
        .unwrap();
    let desk_store = Arc::new(Mutex::new(desk));
    let phone_store = Arc::new(Mutex::new(phone));
    let listener = SyncListener::bind(desk_key.clone(), vec![phone_key.spki]).unwrap();
    let port = listener.port;
    let desk_thread = desk_store.clone();
    let server = thread::spawn(move || {
        let mut listener = listener;
        let mut catalog = ArcCatalog::new(desk_thread).unwrap();
        listener
            .serve_one(&mut catalog, Duration::from_secs(5))
            .map_err(|err| err.code)
    });
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut catalog = ArcCatalog::new(phone_store.clone()).unwrap();
    let session = open_sync(
        &mut catalog,
        &phone_key,
        addr,
        desk_key.spki,
        false,
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(session
        .preview
        .rows
        .iter()
        .any(|row| row.id == id && row.status == MergeStatus::Updated));
    assert!(session
        .preview
        .rows
        .iter()
        .all(|row| row.status != MergeStatus::Conflict));
    session.finish(&mut catalog, &BTreeMap::new()).unwrap();
    server.join().unwrap().unwrap();
    let desk = desk_store.lock().unwrap();
    let phone = phone_store.lock().unwrap();
    let desk_body = body_of(&desk, &id);
    let phone_body = body_of(&phone, &id);
    assert_eq!(desk_body["label"], "Desk name");
    assert_eq!(phone_body["label"], "Desk name");
    assert_eq!(
        desk_body["sight_height"]["si"],
        phone_body["sight_height"]["si"]
    );
    assert_eq!(desk_body["serial"], "SECRET-DESK");
    assert_eq!(phone_body["serial"], "SECRET-PHONE");
    let desk_id = desk.lan_identity().unwrap();
    let phone_id = phone.lan_identity().unwrap();
    drop(desk);
    drop(phone);
    let mut again = ArcCatalog::new(phone_store.clone()).unwrap();
    let listener = SyncListener::bind(desk_id.clone(), vec![phone_id.spki]).unwrap();
    let port = listener.port;
    let desk_thread = desk_store.clone();
    let server = thread::spawn(move || {
        let mut listener = listener;
        let mut catalog = ArcCatalog::new(desk_thread).unwrap();
        listener
            .serve_one(&mut catalog, Duration::from_secs(5))
            .map_err(|err| err.code)
    });
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    let session = open_sync(
        &mut again,
        &phone_id,
        addr,
        desk_id.spki,
        false,
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(session
        .preview
        .rows
        .iter()
        .all(|row| row.status == MergeStatus::Unchanged));
    session.finish(&mut again, &BTreeMap::new()).unwrap();
    server.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn anchor(store: &Store, id: &str) {
    let library = store.lan_library().unwrap();
    let row = library
        .records
        .iter()
        .find(|row| row.record.id == id)
        .unwrap();
    let mut base = SyncBase::from_record(&row.record);
    base.fields = row.fields.clone();
    let mut fields = serde_json::Map::new();
    for (key, stamp) in &base.fields {
        fields.insert(
            key.clone(),
            json!({
                "updated_at": stamp.updated_at,
                "device_id": stamp.device_id,
                "revision": stamp.revision,
            }),
        );
    }
    let suppress = json!({"devices": [], "seen": [], "fields": fields}).to_string();
    store
        .conn
        .execute(
            "INSERT INTO sync_base (id, device_id, revision, updated_at, deleted, suppress)
             VALUES (?1, ?2, ?3, ?4, 0, ?5)",
            params![id, base.device_id, base.revision, base.updated_at, suppress],
        )
        .unwrap();
}

fn copy_record(from: &Store, to: &Store, id: &str) {
    let (kind, created, updated, revision, device, body): (
        String,
        String,
        String,
        i64,
        String,
        String,
    ) = from
        .conn
        .query_row(
            "SELECT kind, created_at, updated_at, revision, device_id, body FROM records WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    to.conn
        .execute(
            "INSERT INTO records (id, kind, created_at, updated_at, revision, deleted_at, device_id, body)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7)",
            params![id, kind, created, updated, revision, device, body],
        )
        .unwrap();
    let stamps = from.field_stamps(id).unwrap();
    for (field, stamp) in stamps {
        to.conn
            .execute(
                "INSERT INTO field_rev (record_id, field, updated_at, device_id, revision) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, field, stamp.updated_at, stamp.device_id, stamp.revision],
            )
            .unwrap();
    }
}

fn wait_view(hub: &LanHub, store: &Arc<Mutex<Store>>, ready: impl Fn(&Value) -> bool) -> Value {
    let start = std::time::Instant::now();
    loop {
        let view = {
            let guard = store.lock().unwrap();
            hub.status(&guard).unwrap()
        };
        if ready(&view) || start.elapsed() > Duration::from_secs(6) {
            return view;
        }
        thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn sync_begin_returns_before_the_peer_answers_and_then_shows_a_preview() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-now-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let desk_key = desk.lan_identity().unwrap();
    let phone_key = phone.lan_identity().unwrap();
    let phone_store = Arc::new(Mutex::new(phone));
    let listener = SyncListener::bind(desk_key.clone(), vec![phone_key.spki]).unwrap();
    let port = listener.port;
    let server = thread::spawn(move || {
        let mut listener = listener;
        let mut catalog = ArcCatalog::new(Arc::new(Mutex::new(desk))).unwrap();
        listener
            .serve_one(&mut catalog, Duration::from_secs(5))
            .map_err(|err| err.code)
    });
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut hub = LanHub::default();
    let started = std::time::Instant::now();
    hub.begin_sync_for_test(
        phone_store.clone(),
        addr,
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(4),
    );
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "sync begin waited for the peer"
    );
    let reaching = hub.status(&phone_store.lock().unwrap()).unwrap();
    assert_eq!(reaching["message"], "sync-reaching");
    let view = wait_view(&hub, &phone_store, |view| {
        view["mode"] == "preview" || !view["code"].as_str().unwrap_or("").is_empty()
    });
    assert_eq!(view["mode"], "preview", "{view}");
    let _ = hub.take_session();
    let _ = server.join();
    hub.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_phone_sync_shows_a_preview_while_the_desktop_keeps_accepting() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-phone-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    phone
        .save_rifle(&json!({
            "label": "Pocket rifle",
            "sight_height": "38 mm",
            "twist": "1:8",
        }))
        .unwrap();
    let phone_key = phone.lan_identity().unwrap();
    let desk_key = desk.lan_identity().unwrap();
    desk.save_peer(&holdover_lan::Peer {
        device_id: phone_key.device_id.clone(),
        name: phone_key.name.clone(),
        spki_hex: phone_key.spki_hex.clone(),
        spki: phone_key.spki,
        host: "100.64.0.8".into(),
        port: DEFAULT_PORT,
    })
    .unwrap();
    let phone_store = Arc::new(Mutex::new(phone));
    let desk_store = Arc::new(Mutex::new(desk));
    let mut desk_hub = LanHub::default();
    let port = desk_hub.listen_for_test(desk_store.clone()).unwrap();
    let mut phone_hub = LanHub::default();
    let started = std::time::Instant::now();
    phone_hub.begin_sync_for_test(
        phone_store.clone(),
        format!("127.0.0.1:{port}").parse().unwrap(),
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(4),
    );
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "the phone sync waited on the window thread"
    );
    let phone_view = wait_view(&phone_hub, &phone_store, |view| {
        view["mode"] == "preview" || !view["code"].as_str().unwrap_or("").is_empty()
    });
    assert_eq!(phone_view["mode"], "preview", "{phone_view}");
    assert!(
        !phone_view["preview"]["rows"].as_array().unwrap().is_empty(),
        "the phone preview was empty: {phone_view}"
    );
    let again = phone_hub.sync_begin(
        phone_store.clone(),
        "100.64.0.9",
        DEFAULT_PORT,
        &desk_key.spki_hex,
        false,
    );
    assert_eq!(again, Err("sync-busy".into()));
    let kept = phone_hub.status(&phone_store.lock().unwrap()).unwrap();
    assert_eq!(kept["mode"], "preview", "{kept}");
    let desk_started = std::time::Instant::now();
    let desk_view = desk_hub.status(&desk_store.lock().unwrap()).unwrap();
    assert!(
        desk_started.elapsed() < Duration::from_millis(200),
        "desktop status blocked while a phone sync was open"
    );
    assert_eq!(desk_view["message"], "sync-serving", "{desk_view}");
    let second_store = phone_store.clone();
    let second_key = phone_key;
    let desk_pin = desk_key.spki;
    let second = thread::spawn(move || {
        let mut catalog = ArcCatalog::new(second_store).unwrap();
        open_sync(
            &mut catalog,
            &second_key,
            format!("127.0.0.1:{port}").parse().unwrap(),
            desk_pin,
            false,
            Duration::from_secs(2),
        )
        .map(|_| "preview".to_string())
        .map_err(|err| err.code)
    });
    let second_started = std::time::Instant::now();
    let mut second_result = None;
    while second_started.elapsed() < Duration::from_secs(3) {
        if second.is_finished() {
            second_result = Some(second.join().unwrap());
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let second_result = second_result.expect("a second sync hung while the phone preview was open");
    assert_eq!(second_result, Err("sync-busy".to_string()));
    phone_hub.session_cancel();
    phone_hub.stop();
    desk_hub.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_half_open_incoming_session_does_not_block_a_phone_sync() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-half-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    phone
        .save_rifle(&json!({
            "label": "Pocket rifle",
            "sight_height": "38 mm",
            "twist": "1:8",
        }))
        .unwrap();
    let phone_key = phone.lan_identity().unwrap();
    let desk_key = desk.lan_identity().unwrap();
    desk.save_peer(&holdover_lan::Peer {
        device_id: phone_key.device_id.clone(),
        name: phone_key.name.clone(),
        spki_hex: phone_key.spki_hex.clone(),
        spki: phone_key.spki,
        host: "100.64.0.8".into(),
        port: DEFAULT_PORT,
    })
    .unwrap();
    let phone_store = Arc::new(Mutex::new(phone));
    let desk_store = Arc::new(Mutex::new(desk));
    let mut desk_hub = LanHub::default();
    let port = desk_hub.listen_for_test(desk_store.clone()).unwrap();
    let stale = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    thread::sleep(Duration::from_millis(150));
    let mut phone_hub = LanHub::default();
    let started = std::time::Instant::now();
    phone_hub.begin_sync_for_test(
        phone_store.clone(),
        format!("127.0.0.1:{port}").parse().unwrap(),
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(4),
    );
    let view = wait_view(&phone_hub, &phone_store, |view| {
        view["mode"] == "preview" || !view["code"].as_str().unwrap_or("").is_empty()
    });
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "a half-open incoming session pinned the listener for {:?}",
        started.elapsed()
    );
    assert_eq!(view["mode"], "preview", "{view}");
    drop(stale);
    phone_hub.session_cancel();
    phone_hub.stop();
    desk_hub.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_listener_is_up_after_launch_without_a_status_poll() {
    let _port = listen_port_lock();
    let probe = std::net::TcpListener::bind("0.0.0.0:43720");
    if probe.is_err() {
        return;
    }
    drop(probe);
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-launch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Arc::new(Mutex::new(Store::open(&dir.join("desk.db")).unwrap()));
    let hub = Arc::new(Mutex::new(LanHub::default()));
    arm_listener(hub.clone(), store.clone());
    let mut up = false;
    for _ in 0..50 {
        let guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        let view = guard.status(&store.lock().unwrap()).unwrap();
        if view["listening"] == true && view["port"] == 43720 {
            assert_eq!(
                guard.binds.load(Ordering::SeqCst),
                1,
                "launch bound 43720 more than once"
            );
            up = true;
            break;
        }
        drop(guard);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(up, "the listener was not up without a status poll");
    let keeper = {
        let mut guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        guard.ensure_listener(store.clone()).unwrap();
        let view = guard.status(&store.lock().unwrap()).unwrap();
        assert_eq!(view["listening"], true);
        assert_eq!(view["port"], 43720);
        assert_eq!(
            guard.binds.load(Ordering::SeqCst),
            1,
            "a status poll opened a second listener"
        );
        guard.disarm_keeper()
    };
    if let Some(keeper) = keeper {
        keeper.join().unwrap();
    }
    let closed = std::net::TcpListener::bind("0.0.0.0:43720");
    assert!(closed.is_ok(), "launch left 43720 open");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pairing_on_the_startup_listener_survives_forget_and_then_syncs() {
    let _port = listen_port_lock();
    let probe = std::net::TcpListener::bind("0.0.0.0:43720");
    if probe.is_err() {
        return;
    }
    drop(probe);
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-repair-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    let ghost = holdover_lan::new_identity("ghost", "Ghost").unwrap();
    desk.save_peer(&holdover_lan::Peer {
        device_id: ghost.device_id.clone(),
        name: ghost.name.clone(),
        spki_hex: ghost.spki_hex.clone(),
        spki: ghost.spki,
        host: "100.64.0.9".into(),
        port: DEFAULT_PORT,
    })
    .unwrap();
    let desk_store = Arc::new(Mutex::new(desk));
    let hub = Arc::new(Mutex::new(LanHub::default()));
    arm_listener(hub.clone(), desk_store.clone());
    let mut up = false;
    for _ in 0..50 {
        let guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        let view = guard.status(&desk_store.lock().unwrap()).unwrap();
        if view["listening"] == true && view["port"] == 43720 {
            up = true;
            break;
        }
        drop(guard);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(up, "the startup listener was not on 43720");
    desk_store
        .lock()
        .unwrap()
        .forget_peer(&ghost.spki_hex)
        .unwrap();
    assert!(desk_store
        .lock()
        .unwrap()
        .lan_peers()
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    {
        let guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        guard.allow_local_for_test();
    }
    let desk_key = desk_store.lock().unwrap().lan_identity().unwrap();
    let mut ghost_hub = LanHub::default();
    let ghost_db = Store::open(&dir.join("ghost.db")).unwrap();
    ghost_db.set_meta("lan_cert", &ghost.cert_b64()).unwrap();
    ghost_db.set_meta("lan_key", &ghost.key_b64()).unwrap();
    let ghost_store = Arc::new(Mutex::new(ghost_db));
    ghost_hub.begin_sync_for_test(
        ghost_store.clone(),
        "127.0.0.1:43720".parse().unwrap(),
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(3),
    );
    let ghost_view = wait_view(&ghost_hub, &ghost_store, |view| {
        view["mode"] == "preview" || !view["code"].as_str().unwrap_or("").is_empty()
    });
    assert_ne!(
        ghost_view["mode"], "preview",
        "a forgotten peer still synced: {ghost_view}"
    );
    let ghost_note = format!(
        "{} {}",
        ghost_view["code"].as_str().unwrap_or(""),
        ghost_view["detail"].as_str().unwrap_or("")
    );
    assert!(
        ghost_note.contains("unauthorized") || ghost_note.contains("auth failed"),
        "a forgotten peer was not refused: {ghost_view}"
    );
    ghost_hub.stop();
    let offer_url = {
        let mut guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        let before = guard.binds.load(Ordering::SeqCst);
        guard
            .begin_pair(desk_store.clone(), vec!["127.0.0.1".into()], false)
            .unwrap();
        assert_eq!(
            guard.binds.load(Ordering::SeqCst),
            before,
            "pair-start opened another listener"
        );
        assert_eq!(
            guard.replaced.load(Ordering::SeqCst),
            0,
            "pair-start tore down the startup listener"
        );
        let view = guard.status(&desk_store.lock().unwrap()).unwrap();
        assert_eq!(view["port"], 43720);
        view["offer_url"].as_str().unwrap().to_string()
    };
    let offer = parse_offer(&offer_url).unwrap();
    assert_eq!(offer.spki_hex, desk_key.spki_hex);
    assert_eq!(offer.port, 43720);
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    phone
        .save_rifle(&json!({
            "label": "Pocket rifle",
            "sight_height": "38 mm",
            "twist": "1:8",
        }))
        .unwrap();
    let phone_key = phone.lan_identity().unwrap();
    let phone_store = Arc::new(Mutex::new(phone));
    let phone_for_join = phone_key.clone();
    let offer_for_join = offer.clone();
    let joined = thread::spawn(move || {
        join_pair_with(
            &phone_for_join,
            &offer_for_join,
            unix_now(),
            Duration::from_secs(8),
            |_| {},
        )
        .map(|peer| peer.spki_hex)
        .map_err(|err| err.code)
    });
    let pending = {
        let guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        wait_view(&guard, &desk_store, |view| {
            !view["pending_name"].as_str().unwrap_or("").is_empty()
                || !view["code"].as_str().unwrap_or("").is_empty()
        })
    };
    assert!(
        !pending["pending_name"].as_str().unwrap_or("").is_empty(),
        "the startup listener did not accept the pairing code: {pending}"
    );
    hub.lock()
        .unwrap_or_else(|err| err.into_inner())
        .pair_decide(true)
        .unwrap();
    let paired = joined.join().unwrap();
    assert_eq!(
        paired.as_deref(),
        Ok(desk_key.spki_hex.as_str()),
        "{paired:?}"
    );
    let mut peers = json!([]);
    let mut saved = false;
    for _ in 0..50 {
        peers = desk_store.lock().unwrap().lan_peers().unwrap();
        saved = peers
            .as_array()
            .unwrap()
            .iter()
            .any(|peer| peer["spki"] == phone_key.spki_hex);
        if saved {
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    assert!(saved, "the phone was not saved after pairing: {peers}");
    let mut phone_hub = LanHub::default();
    phone_hub.begin_sync_for_test(
        phone_store.clone(),
        "127.0.0.1:43720".parse().unwrap(),
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(4),
    );
    let synced = wait_view(&phone_hub, &phone_store, |view| {
        view["mode"] == "preview" || !view["code"].as_str().unwrap_or("").is_empty()
    });
    assert_eq!(synced["mode"], "preview", "{synced}");
    phone_hub.stop();
    let keeper = {
        let mut guard = hub.lock().unwrap_or_else(|err| err.into_inner());
        guard.disarm_keeper()
    };
    if let Some(keeper) = keeper {
        keeper.join().unwrap();
    }
    let closed = std::net::TcpListener::bind("0.0.0.0:43720");
    assert!(closed.is_ok(), "the startup listener stayed bound");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_handshake_log_names_pin_mismatch_or_an_unknown_token() {
    assert_eq!(
        handshake_result("unauthorized", "pin"),
        Some("pin-mismatch")
    );
    assert_eq!(
        handshake_result("pair-invalid", "token"),
        Some("unknown-token")
    );
    assert_eq!(handshake_result("tls", ""), Some("tls"));
    assert_eq!(handshake_result("disconnected", ""), None);
    assert_eq!(handshake_result("unauthorized", ""), None);
}

#[test]
fn cancel_during_a_handshake_returns_immediately() {
    let _port = listen_port_lock();
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let desk_key = holdover_lan::new_identity("desk", "Bench").unwrap();
    let phone_store = Arc::new(Mutex::new(phone));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = thread::spawn(move || {
        let _socket = listener.accept();
        thread::sleep(Duration::from_secs(3));
    });
    let mut hub = LanHub::default();
    hub.begin_sync_for_test(
        phone_store.clone(),
        format!("127.0.0.1:{port}").parse().unwrap(),
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(2),
    );
    let reaching = hub.status(&phone_store.lock().unwrap()).unwrap();
    assert_eq!(reaching["message"], "sync-reaching");
    let started = std::time::Instant::now();
    hub.cancel(phone_store.clone()).unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "cancel waited on the handshake"
    );
    let view = hub.status(&phone_store.lock().unwrap()).unwrap();
    assert_ne!(view["message"], "sync-reaching", "{view}");
    thread::sleep(Duration::from_millis(500));
    let later = hub.status(&phone_store.lock().unwrap()).unwrap();
    assert_ne!(later["mode"], "preview", "{later}");
    hub.stop();
    let _ = held.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stalled_peer_becomes_a_visible_error_inside_the_handshake_bound() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-stall-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let desk_key = holdover_lan::new_identity("desk", "Bench").unwrap();
    let phone_store = Arc::new(Mutex::new(phone));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = thread::spawn(move || {
        let _socket = listener.accept();
        thread::sleep(Duration::from_secs(3));
    });
    let mut hub = LanHub::default();
    let started = std::time::Instant::now();
    hub.begin_sync_for_test(
        phone_store.clone(),
        format!("127.0.0.1:{port}").parse().unwrap(),
        desk_key.spki,
        &desk_key.spki_hex,
        Duration::from_secs(1),
    );
    assert!(started.elapsed() < Duration::from_millis(300));
    let view = wait_view(&hub, &phone_store, |view| {
        !view["code"].as_str().unwrap_or("").is_empty()
    });
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the stalled sync was still open after {:?}",
        started.elapsed()
    );
    assert_eq!(view["code"], "sync-unreachable", "{view}");
    assert_ne!(view["mode"], "preview");
    hub.stop();
    let _ = held.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_sync_panic_becomes_an_on_screen_error() {
    let shared = Arc::new(Mutex::new(LanView::default()));
    let payload = std::panic::catch_unwind(|| panic!("sync boom\nline")).unwrap_err();
    let text = panic_text(payload.as_ref());
    report_panic_text(&text);
    show_sync_error(&shared, "sync-failed", &text);
    let view = shared.lock().unwrap();
    assert_eq!(view.code, "sync-failed");
    assert!(view.detail.contains("sync boom"));
    assert!(!view.detail.contains('\n'));
}

fn body_of(store: &Store, id: &str) -> Value {
    let text: String = store
        .conn
        .query_row(
            "SELECT body FROM records WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn inbound_connection_cap_enforces_limit_and_releases_on_drop() {
    let active = Arc::new(AtomicUsize::new(0));
    let mut slots = Vec::new();
    for _ in 0..MAX_INBOUND_CONNS {
        slots.push(try_acquire_inbound(&active).expect("slot"));
    }
    assert!(try_acquire_inbound(&active).is_none());
    assert_eq!(active.load(Ordering::SeqCst), MAX_INBOUND_CONNS);
    slots.pop();
    assert_eq!(active.load(Ordering::SeqCst), MAX_INBOUND_CONNS - 1);
    assert!(try_acquire_inbound(&active).is_some());
    drop(slots);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[test]
fn pair_decide_requires_both_pending_name_and_fingerprint() {
    let mut hub = LanHub::default();
    {
        let mut view = hub.shared.lock().unwrap();
        view.pending_name = "Pocket".into();
        view.pending_fp.clear();
    }
    assert_eq!(hub.pair_decide(true), Err("lan-no-pending".into()));
    {
        let mut view = hub.shared.lock().unwrap();
        view.pending_fp = "a".repeat(64);
    }
    assert!(hub.pair_decide(true).is_ok());
}

#[test]
fn sync_in_progress_tracks_in_flight_apply_across_cancel() {
    let hub = LanHub::default();
    hub.applying.store(1, Ordering::SeqCst);
    assert!(hub.sync_in_progress());
    hub.abandon_sync();
    // Even after abandon_sync(), an active apply still blocks a concurrent sync_begin.
    assert!(hub.sync_in_progress());
    hub.applying.store(0, Ordering::SeqCst);
    assert!(!hub.sync_in_progress());
}

#[test]
fn rejecting_pairing_disarms_offer_and_returns_to_listen() {
    let _port = listen_port_lock();
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-reject-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let desk_store = Arc::new(Mutex::new(Store::open(&dir.join("desk.db")).unwrap()));
    let mut hub = LanHub::default();
    hub.begin_pair(desk_store.clone(), vec!["127.0.0.1".into()], false)
        .unwrap();
    let offer_url = hub.status(&desk_store.lock().unwrap()).unwrap()["offer_url"]
        .as_str()
        .unwrap()
        .to_string();
    let offer = parse_offer(&offer_url).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let phone_key = phone.lan_identity().unwrap();
    let offer_clone = offer.clone();
    let joined = thread::spawn(move || {
        join_pair_with(
            &phone_key,
            &offer_clone,
            unix_now(),
            Duration::from_secs(5),
            |_| {},
        )
        .map_err(|err| err.code)
    });
    let pending = wait_view(&hub, &desk_store, |view| {
        !view["pending_name"].as_str().unwrap_or("").is_empty()
    });
    assert!(!pending["pending_fingerprint"].as_str().unwrap().is_empty());
    hub.pair_decide(false).unwrap();
    let join_err = joined.join().unwrap().unwrap_err();
    assert_eq!(join_err, "pair-denied");
    let after = wait_view(&hub, &desk_store, |view| view["mode"] == "listen");
    assert_eq!(after["offer_svg"], "");
    assert_eq!(after["offer_url"], "");
    assert_eq!(after["message"], "");
    hub.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_preview_aborts_when_local_record_changed_before_apply() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-stale-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    let saved = desk
        .save_rifle(&json!({
            "label": "Original",
            "sight_height": "45 mm",
            "twist": "1:10",
        }))
        .unwrap();
    let rifle_id = saved["id"].as_str().unwrap().to_string();
    let desk_lib = desk.lan_library().unwrap();

    // Remote edits the same rifle cleanly against desk_lib.
    let mut remote_rec = desk_lib
        .records
        .iter()
        .find(|r| r.record.id == rifle_id)
        .unwrap()
        .clone();
    remote_rec.record.device_id = "phone".into();
    remote_rec.record.revision += 1;
    remote_rec.record.updated_at = "2099-01-01T00:00:00.000Z".into();
    remote_rec.record.body["label"] = json!("Phone Edit");
    remote_rec.fields.insert(
        "label".into(),
        holdover_core::FieldStamp {
            updated_at: "2099-01-01T00:00:00.000Z".into(),
            device_id: "phone".into(),
            revision: remote_rec.record.revision,
        },
    );
    let base = holdover_core::SyncBase::from_record(
        &desk_lib
            .records
            .iter()
            .find(|r| r.record.id == rifle_id)
            .unwrap()
            .record,
    );
    let bases = BTreeMap::from([(rifle_id.clone(), base)]);
    let preview = holdover_core::lan_preview(&desk_lib.records, &[remote_rec], &bases, &bases);
    let commit = holdover_core::lan_commit(&preview, &BTreeMap::new()).unwrap();

    // Before Apply, the user edits the rifle locally.
    desk.save_rifle(&json!({
        "id": rifle_id,
        "label": "Newer Local Edit",
        "sight_height": "45 mm",
        "twist": "1:10",
    }))
    .unwrap();

    // Applying the stale commit must abort and preserve the newer local edit.
    let err = desk.lan_apply(&commit, &[], false).unwrap_err();
    assert_eq!(err, "changed since preview");
    let body = body_of(&desk, &rifle_id);
    assert_eq!(body["label"], json!("Newer Local Edit"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arc_catalog_uses_core_lan_schema() {
    use holdover_lan::Catalog;

    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-schema-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Arc::new(Mutex::new(Store::open(&dir.join("lib.db")).unwrap()));
    let catalog = super::store::ArcCatalog::new(store).unwrap();
    assert_eq!(catalog.schema(), holdover_core::LAN_SCHEMA);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sync_yield_clears_reaching_without_fatal_error() {
    use std::sync::atomic::AtomicU64;

    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-yield-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Remote has a smaller device_id ("000-remote") and is also dialing, so it
    // will reply with `sync-yield` to our outbound dial.
    let local_store = Arc::new(Mutex::new(Store::open(&dir.join("local.db")).unwrap()));
    local_store
        .lock()
        .unwrap()
        .set_meta("device_id", "zzz-local")
        .unwrap();
    let local_id = local_store.lock().unwrap().lan_identity().unwrap();

    let remote_store = Arc::new(Mutex::new(Store::open(&dir.join("remote.db")).unwrap()));
    remote_store
        .lock()
        .unwrap()
        .set_meta("device_id", "000-remote")
        .unwrap();
    let remote_id = remote_store.lock().unwrap().lan_identity().unwrap();

    let mut listener = SyncListener::bind(remote_id.clone(), vec![local_id.spki]).unwrap();
    let port = listener.port;
    let remote_store_srv = remote_store.clone();
    let server = thread::spawn(move || {
        let accepted = listener.accept_sync(Duration::from_secs(5)).unwrap();
        let mut catalog = super::store::ArcCatalog::new(remote_store_srv).unwrap();
        let dialing = AtomicU64::new(1);
        let serving = AtomicUsize::new(0);
        accepted.serve(&mut catalog, &dialing, &serving, |_| {})
    });

    let mut hub = LanHub::default();
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    hub.begin_sync_for_test(
        local_store.clone(),
        addr,
        remote_id.spki,
        &remote_id.spki_hex,
        Duration::from_secs(5),
    );

    let srv_err = server.join().unwrap().unwrap_err();
    assert_eq!(srv_err.code, "sync-yield");

    let view = wait_view(&hub, &local_store, |v| v["message"] != "sync-reaching");
    assert_eq!(view["code"], "");
    assert_eq!(view["message"], "");
    hub.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forgetting_a_peer_revokes_active_sync_and_blocks_apply() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-revoke-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    desk.save_rifle(&json!({"label": "Desk Rifle", "sight_height": "38 mm", "twist": "1:8"}))
        .unwrap();
    let desk_key = desk.lan_identity().unwrap();
    let phone_key = phone.lan_identity().unwrap();
    desk.save_peer(&Peer {
        device_id: phone_key.device_id.clone(),
        name: "Phone".into(),
        spki_hex: phone_key.spki_hex.clone(),
        spki: phone_key.spki,
        host: "100.64.0.2".into(),
        port: DEFAULT_PORT,
    })
    .unwrap();
    phone
        .save_peer(&Peer {
            device_id: desk_key.device_id.clone(),
            name: "Desk".into(),
            spki_hex: desk_key.spki_hex.clone(),
            spki: desk_key.spki,
            host: "100.64.0.1".into(),
            port: DEFAULT_PORT,
        })
        .unwrap();
    let desk_store = Arc::new(Mutex::new(desk));
    let phone_store = Arc::new(Mutex::new(phone));

    let mut listener = SyncListener::bind(desk_key.clone(), vec![phone_key.spki]).unwrap();
    let port = listener.port;
    let desk_thread = desk_store.clone();
    let server = thread::spawn(move || {
        let mut catalog = ArcCatalog::new(desk_thread).unwrap();
        listener
            .serve_one(&mut catalog, Duration::from_secs(5))
            .map_err(|err| err.code)
    });

    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut catalog = ArcCatalog::new(phone_store.clone()).unwrap();
    let session = open_sync(
        &mut catalog,
        &phone_key,
        addr,
        desk_key.spki,
        false,
        Duration::from_secs(5),
    )
    .unwrap();
    // Forget phone on the desk side while the preview is open!
    desk_store
        .lock()
        .unwrap()
        .forget_peer(&phone_key.spki_hex)
        .unwrap();
    // Applying now must fail with unauthorized and must not write desk's rifle to phone.
    let client_err = session.finish(&mut catalog, &BTreeMap::new()).unwrap_err();
    assert_eq!(client_err.code, "unauthorized");
    let srv_err = server.join().unwrap().unwrap_err();
    assert_eq!(srv_err, "unauthorized");
    assert!(
        phone_store.lock().unwrap().export_library().unwrap()["rifles"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rifle_history_snapshot_serial_never_leaks_over_lan_sync() {
    let dir = std::env::temp_dir().join(format!(
        "holdover-lan-hist-serial-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Store::open(&dir.join("desk.db")).unwrap();
    let phone = Store::open(&dir.join("phone.db")).unwrap();
    let saved = desk
        .save_rifle(&json!({
            "label": "Sako",
            "sight_height": "38 mm",
            "twist": "1:8",
            "serial": "TOP-SECRET-SERIAL",
        }))
        .unwrap();
    let id = saved["id"].as_str().unwrap().to_string();
    // Editing the rifle creates a `history` snapshot containing the previous body.
    desk.save_rifle(&json!({
        "id": id,
        "label": "Sako Updated",
        "sight_height": "40 mm",
        "twist": "1:8",
        "serial": "TOP-SECRET-SERIAL",
    }))
    .unwrap();

    let desk_key = desk.lan_identity().unwrap();
    let phone_key = phone.lan_identity().unwrap();
    desk.save_peer(&Peer {
        device_id: phone_key.device_id.clone(),
        name: "Phone".into(),
        spki_hex: phone_key.spki_hex.clone(),
        spki: phone_key.spki,
        host: "100.64.0.2".into(),
        port: DEFAULT_PORT,
    })
    .unwrap();
    phone
        .save_peer(&Peer {
            device_id: desk_key.device_id.clone(),
            name: "Desk".into(),
            spki_hex: desk_key.spki_hex.clone(),
            spki: desk_key.spki,
            host: "100.64.0.1".into(),
            port: DEFAULT_PORT,
        })
        .unwrap();
    let desk_store = Arc::new(Mutex::new(desk));
    let phone_store = Arc::new(Mutex::new(phone));

    let mut listener = SyncListener::bind(desk_key.clone(), vec![phone_key.spki]).unwrap();
    let port = listener.port;
    let desk_thread = desk_store.clone();
    let server = thread::spawn(move || {
        let mut catalog = ArcCatalog::new(desk_thread).unwrap();
        listener
            .serve_one(&mut catalog, Duration::from_secs(5))
            .map_err(|err| err.code)
    });

    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut catalog = ArcCatalog::new(phone_store.clone()).unwrap();
    let session = open_sync(
        &mut catalog,
        &phone_key,
        addr,
        desk_key.spki,
        true,
        Duration::from_secs(5),
    )
    .unwrap();
    session.finish(&mut catalog, &BTreeMap::new()).unwrap();
    server.join().unwrap().unwrap();

    let phone_guard = phone_store.lock().unwrap();
    let phone_lib = phone_guard.lan_library().unwrap();
    let history_rows: Vec<_> = phone_lib
        .records
        .iter()
        .filter(|row| row.record.kind == "history")
        .collect();
    assert!(!history_rows.is_empty(), "history row should have synced");
    for hist in history_rows {
        assert_eq!(
            hist.record.body["snapshot"]["serial"], "",
            "rifle serial must never leak through history snapshots over LAN sync"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
