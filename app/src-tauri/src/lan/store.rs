//! SQLite LAN persistence (`impl Store`) and `ArcCatalog` adapter for `holdover-lan`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use holdover_core::{
    field_values, merge_private, FieldStamp, LanCommit, RecordStamp, Stamped, LAN_SCHEMA,
};
use holdover_lan::{
    is_tailscale, new_identity, sort_hosts, Catalog, Identity, Library, Peer, DEFAULT_PORT,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use super::net::{peer_hosts, spki_pin};
use crate::bundle::{self, load_bases, load_records};
use crate::store::Store;

pub(super) struct ArcCatalog {
    store: Arc<Mutex<Store>>,
    schema: i64,
    device_id: String,
}

impl ArcCatalog {
    pub(super) fn new(store: Arc<Mutex<Store>>) -> Result<Self, String> {
        let device_id = store
            .lock()
            .map_err(|_| "the library is busy".to_string())?
            .device_id()?;
        Ok(Self {
            store,
            schema: LAN_SCHEMA,
            device_id,
        })
    }
}

impl Catalog for ArcCatalog {
    fn schema(&self) -> i64 {
        self.schema
    }

    fn device_id(&self) -> &str {
        &self.device_id
    }

    fn library(&self) -> Result<Library, holdover_lan::LanError> {
        let guard = self
            .store
            .lock()
            .map_err(|_| holdover_lan::LanError::new("busy"))?;
        guard.lan_library().map_err(holdover_lan::LanError::new)
    }

    fn blob(&self, hash: &str) -> Result<Option<Vec<u8>>, holdover_lan::LanError> {
        let guard = self
            .store
            .lock()
            .map_err(|_| holdover_lan::LanError::new("busy"))?;
        match guard.read_blob(hash) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(_) => Ok(None),
        }
    }

    fn is_authorized(&self, peer_spki: &[u8; 32]) -> bool {
        let Ok(guard) = self.store.lock() else {
            return false;
        };
        guard
            .lan_pins()
            .is_ok_and(|pins| pins.iter().any(|pin| pin == peer_spki))
    }

    fn apply(
        &mut self,
        commit: &LanCommit,
        blobs: &[(String, Vec<u8>)],
        include_location: bool,
    ) -> Result<(), holdover_lan::LanError> {
        let guard = self
            .store
            .lock()
            .map_err(|_| holdover_lan::LanError::new("busy"))?;
        guard
            .lan_apply(commit, blobs, include_location)
            .map_err(holdover_lan::LanError::new)
    }
}

impl Store {
    pub fn lan_name(&self) -> Result<String, String> {
        if let Some(name) = self.meta_get("lan_name")? {
            if !name.trim().is_empty() {
                return Ok(name);
            }
        }
        Ok(if cfg!(target_os = "android") {
            "This phone".into()
        } else {
            "This computer".into()
        })
    }

    pub fn lan_identity(&self) -> Result<Identity, String> {
        let name = self.lan_name()?;
        if let (Some(cert), Some(key)) = (self.meta_get("lan_cert")?, self.meta_get("lan_key")?) {
            return holdover_lan::identity_from_parts(&self.device_id()?, &name, &cert, &key)
                .map_err(|err| err.code);
        }
        let identity = new_identity(&self.device_id()?, &name).map_err(|err| err.code)?;
        self.set_meta("lan_cert", &identity.cert_b64())?;
        self.set_meta("lan_key", &identity.key_b64())?;
        Ok(identity)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        self.meta_put(key, value)
    }

    pub fn lan_peers(&self) -> Result<Value, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT spki, device_id, name, host, port FROM lan_peer ORDER BY name, spki")
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(json!({
                    "spki": row.get::<_, String>(0)?,
                    "device_id": row.get::<_, String>(1)?,
                    "name": row.get::<_, String>(2)?,
                    "host": row.get::<_, String>(3)?,
                    "port": row.get::<_, u16>(4)?,
                }))
            })
            .map_err(|err| err.to_string())?;
        let mut peers = Vec::new();
        for row in rows {
            peers.push(row.map_err(|err| err.to_string())?);
        }
        Ok(json!(peers))
    }

    pub fn lan_pins(&self) -> Result<Vec<[u8; 32]>, String> {
        let peers = self.lan_peers()?;
        let mut pins = Vec::new();
        for peer in peers.as_array().into_iter().flatten() {
            let spki = peer["spki"].as_str().unwrap_or("");
            if let Ok(pin) = spki_pin(spki) {
                pins.push(pin);
            }
        }
        Ok(pins)
    }

    pub fn save_peer(&self, peer: &Peer) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO lan_peer (spki, device_id, name, host, port, paired_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(spki) DO UPDATE SET
                    device_id = excluded.device_id,
                    name = excluded.name,
                    host = excluded.host,
                    port = CASE WHEN excluded.port = 0 THEN lan_peer.port ELSE excluded.port END,
                    paired_at = excluded.paired_at",
                params![
                    peer.spki_hex,
                    peer.device_id,
                    peer.name,
                    peer.host,
                    peer.port,
                    crate::store::now_iso()
                ],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub(super) fn remember_peer_addr(
        &self,
        spki: &str,
        host: &str,
        port: u16,
    ) -> Result<(), String> {
        let current = self.lan_peers()?;
        let existing = current
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|peer| peer["spki"] == spki)
                    .and_then(|peer| peer["host"].as_str())
                    .map(|text| text.to_string())
            })
            .unwrap_or_default();
        let mut hosts = peer_hosts(&existing);
        hosts.retain(|item| is_tailscale(item));
        if is_tailscale(host) && !hosts.iter().any(|item| item == host) {
            hosts.push(host.to_string());
        }
        sort_hosts(&mut hosts);
        let joined = if hosts.is_empty() {
            existing
        } else {
            hosts.join(",")
        };
        let stored_port = if port == 0 { DEFAULT_PORT } else { port };
        self.conn
            .execute(
                "UPDATE lan_peer SET host = ?1, port = ?2 WHERE spki = ?3",
                params![joined, stored_port, spki],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub fn forget_peer(&self, spki: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM lan_peer WHERE spki = ?1", params![spki])
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub fn lan_library(&self) -> Result<Library, String> {
        let records = load_records(&self.conn)?;
        let mut stamped = Vec::new();
        for record in records {
            let mut fields = self.field_stamps_public(&record.id)?;
            let fallback = FieldStamp {
                updated_at: record.updated_at.clone(),
                device_id: record.device_id.clone(),
                revision: record.revision,
            };
            for key in field_values(&record.body).keys() {
                fields
                    .entry(key.clone())
                    .or_insert_with(|| fallback.clone());
            }
            stamped.push(Stamped { record, fields });
        }
        Ok(Library {
            records: stamped,
            bases: load_bases(&self.conn)?,
        })
    }

    fn field_stamps_public(&self, id: &str) -> Result<BTreeMap<String, FieldStamp>, String> {
        self.field_stamps(id)
    }

    pub fn lan_apply(
        &self,
        commit: &LanCommit,
        blobs: &[(String, Vec<u8>)],
        include_location: bool,
    ) -> Result<(), String> {
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|err| err.to_string())?;
        // Optimistic concurrency check: abort if any record touched by this
        // commit changed locally since the preview was computed.
        for (id, expected) in &commit.expected_local {
            let current: Option<RecordStamp> = tx
                .query_row(
                    "SELECT device_id, revision, updated_at, deleted_at FROM records WHERE id = ?1",
                    params![id],
                    |row| {
                        Ok(RecordStamp {
                            device_id: row.get(0)?,
                            revision: row.get(1)?,
                            updated_at: row.get(2)?,
                            deleted_at: row.get(3)?,
                        })
                    },
                )
                .optional()
                .map_err(|err| err.to_string())?;
            if &current != expected {
                return Err("changed since preview".into());
            }
        }
        for write in &commit.writes {
            let local: Option<String> = tx
                .query_row(
                    "SELECT body FROM records WHERE id = ?1",
                    params![write.record.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| err.to_string())?;
            let local_body = local.and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let mut record = write.record.clone();
            record.body = merge_private(
                &record.kind,
                local_body.as_ref(),
                &record.body,
                include_location,
            );
            let mut existing_coord_stamps = BTreeMap::new();
            if !include_location {
                let mut stmt = tx
                    .prepare(
                        "SELECT field, updated_at, device_id, revision FROM field_rev WHERE record_id = ?1",
                    )
                    .map_err(|err| err.to_string())?;
                let rows = stmt
                    .query_map(params![record.id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            FieldStamp {
                                updated_at: row.get(1)?,
                                device_id: row.get(2)?,
                                revision: row.get(3)?,
                            },
                        ))
                    })
                    .map_err(|err| err.to_string())?;
                for row in rows {
                    let (field, stamp) = row.map_err(|err| err.to_string())?;
                    if holdover_core::COORD_KEYS.contains(&field.as_str()) {
                        existing_coord_stamps.insert(field, stamp);
                    }
                }
            }
            bundle::upsert_record(&tx, &record)?;
            tx.execute(
                "DELETE FROM field_rev WHERE record_id = ?1",
                params![record.id],
            )
            .map_err(|err| err.to_string())?;
            let mut merged_fields = write.fields.clone();
            if !include_location {
                let body_keys = field_values(&record.body);
                for (field, stamp) in existing_coord_stamps {
                    if body_keys.contains_key(&field) {
                        merged_fields.entry(field).or_insert(stamp);
                    }
                }
            }
            for (field, stamp) in &merged_fields {
                tx.execute(
                    "INSERT INTO field_rev (record_id, field, updated_at, device_id, revision)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        record.id,
                        field,
                        stamp.updated_at,
                        stamp.device_id,
                        stamp.revision
                    ],
                )
                .map_err(|err| err.to_string())?;
            }
        }
        for (id, base) in &commit.bases {
            let mut stored = base.clone();
            if stored.fields.is_empty() {
                if let Some(write) = commit.writes.iter().find(|row| row.record.id == *id) {
                    stored.fields = write.fields.clone();
                }
            }
            bundle::write_base(&tx, id, &stored)?;
        }
        // Write content-addressed blobs after all SQL checks succeed, but
        // before committing the transaction so a blob write failure rolls back
        // the DB instead of leaving dangling blob hashes.
        for (hash, bytes) in blobs {
            let written = self.put_blob(bytes)?;
            if written != *hash {
                return Err("blob".into());
            }
        }
        tx.commit().map_err(|err| err.to_string())?;
        Ok(())
    }
}
