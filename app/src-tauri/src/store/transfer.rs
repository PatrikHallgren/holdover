use std::collections::{BTreeSet, HashSet};

use holdover_core::field_values;
use rusqlite::params;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::blobs::{decode_base64, hex_encode};
use super::quantity::now_iso;
use super::settings::{apply_settings, apply_weather_meta, validate_settings};
use super::Store;

impl Store {
    pub fn export_library(&self) -> Result<Value, String> {
        self.export_library_with(false)
    }

    /// Library JSON. Rifle serials are cleared. Precise coordinates are omitted
    /// unless `include_location` is set. Sync fields on each record stay.
    pub fn export_library_with(&self, include_location: bool) -> Result<Value, String> {
        let mut settings = self.settings_json()?;
        if let Some(object) = settings.as_object_mut() {
            object.remove("onboarded");
            // Age is computed when settings are read. A backup must not freeze it.
            object.remove("weather_age_secs");
            object.remove("weather_stale");
            if !include_location {
                object.remove("weather_latitude");
                object.remove("weather_longitude");
            }
        }
        if !include_location {
            if let Some(air) = settings.get_mut("current_air") {
                strip_coordinates(air);
            }
        }
        let mut rifles = self.kind_export("rifle")?;
        for rifle in &mut rifles {
            if let Some(object) = rifle.as_object_mut() {
                object.insert("serial".into(), json!(""));
            }
        }
        let mut doc = json!({
            "schema_version": crate::library::SCHEMA_VERSION,
            "exported_at": now_iso(),
            "device_id": self.device_id()?,
            "settings": settings,
            "rifles": rifles,
        });
        for (key, kind) in crate::library::RECORD_SECTIONS.iter().skip(1) {
            let mut rows = self.kind_export(kind)?;
            if *kind == "group" && !include_location {
                for group in &mut rows {
                    strip_coordinates(group);
                    if let Some(atm) = group.get_mut("atmosphere") {
                        strip_coordinates(atm);
                    }
                }
            } else if *kind == "history" {
                for entry in &mut rows {
                    let subject = entry
                        .get("subject_kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if subject == "rifle" {
                        if let Some(snap) = entry.get_mut("snapshot").and_then(Value::as_object_mut)
                        {
                            snap.insert("serial".into(), json!(""));
                        }
                    } else if subject == "group" && !include_location {
                        if let Some(snap) = entry.get_mut("snapshot") {
                            strip_coordinates(snap);
                            if let Some(atm) = snap.get_mut("atmosphere") {
                                strip_coordinates(atm);
                            }
                        }
                    }
                }
            }
            doc[*key] = json!(rows);
        }
        let mut hashes = BTreeSet::new();
        for (key, _) in crate::library::RECORD_SECTIONS {
            if let Some(section) = doc.get(*key) {
                collect_blob_hashes(section, &mut hashes);
            }
        }
        let mut blobs = Map::new();
        for hash in hashes {
            if let Ok(bytes) = self.read_blob(&hash) {
                if bytes.len() <= 32 * 1024 * 1024 && attachment_ok(&bytes) {
                    blobs.insert(hash, json!(crate::base64_encode(&bytes)));
                }
            }
        }
        doc["blobs"] = Value::Object(blobs);
        Ok(doc)
    }

    pub fn export_library_csv(&self, include_location: bool) -> Result<String, String> {
        crate::library::document_to_csv(&self.export_library_with(include_location)?)
    }

    pub fn import_library(&self, doc: &Value, commit: bool) -> Result<Value, String> {
        self.import_prepared(doc, commit, "replace", None)
    }

    pub fn import_prepared(
        &self,
        doc: &Value,
        commit: bool,
        policy: &str,
        abort_after: Option<usize>,
    ) -> Result<Value, String> {
        if policy != "replace" && policy != "merge" {
            return Err("policy".into());
        }
        crate::library::validate_document(doc)?;
        let preview = self.import_preview(doc, policy)?;
        if !commit {
            return Ok(preview);
        }
        self.apply_import(doc, policy, abort_after)?;
        let mut written = preview;
        if let Some(object) = written.as_object_mut() {
            object.insert("written".into(), json!(true));
        }
        Ok(written)
    }

    /// Read a Holdover CSV or JSON document. Nothing is written when `commit` is false.
    pub fn import_text(&self, text: &str, commit: bool, policy: &str) -> Result<Value, String> {
        let trimmed = text.trim_start();
        let doc = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed).map_err(|_| "not-holdover".to_string())?
        } else {
            crate::library::csv_to_document(trimmed)?
        };
        self.import_prepared(&doc, commit, policy, None)
    }

    fn kind_export(&self, kind: &str) -> Result<Vec<Value>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, created_at, updated_at, revision, deleted_at, device_id, body
             FROM records WHERE kind = ?1 ORDER BY id",
            )
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map(params![kind], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(|err| err.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, created, updated, revision, deleted, device, body) =
                row.map_err(|err| err.to_string())?;
            let mut value: Value = serde_json::from_str(&body).map_err(|err| err.to_string())?;
            if let Some(object) = value.as_object_mut() {
                object.insert("id".into(), json!(id));
                object.insert("created_at".into(), json!(created));
                object.insert("updated_at".into(), json!(updated));
                object.insert("revision".into(), json!(revision));
                object.insert(
                    "deleted_at".into(),
                    match deleted {
                        Some(text) => json!(text),
                        None => Value::Null,
                    },
                );
                object.insert("device_id".into(), json!(device));
            }
            out.push(value);
        }
        Ok(out)
    }

    fn import_preview(&self, doc: &Value, policy: &str) -> Result<Value, String> {
        let live_ids: HashSet<String> = self.live_ids()?.into_iter().collect();
        let mut counts = crate::library::empty_counts();
        let mut duplicates = Vec::new();
        let mut incoming = HashSet::new();
        for (key, kind) in crate::library::RECORD_SECTIONS {
            let items = doc
                .get(*key)
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if let Some(count) = counts.get_mut(*key) {
                *count = json!(items.len());
            }
            for item in items {
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let live = live_ids.contains(&id);
                incoming.insert(id.clone());
                if live && item.get("deleted_at").and_then(|v| v.as_str()).is_none() {
                    duplicates.push(json!({
                        "kind": kind,
                        "id": id,
                        "label": item.get("label").and_then(|v| v.as_str()).unwrap_or(""),
                    }));
                }
            }
        }
        let local_only = live_ids
            .iter()
            .filter(|id| !incoming.contains(id.as_str()))
            .count();
        Ok(json!({
            "written": false,
            "schema_version": doc.get("schema_version").and_then(|v| v.as_i64()).unwrap_or(0),
            "policy": policy,
            "counts": counts,
            "duplicates": duplicates,
            "local_only": local_only,
            "coordinates_omitted": doc
                .pointer("/settings/weather_latitude")
                .and_then(|v| v.as_f64())
                .is_none(),
        }))
    }

    fn apply_import(
        &self,
        doc: &Value,
        policy: &str,
        abort_after: Option<usize>,
    ) -> Result<(), String> {
        let local_device = self.device_id()?;
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|err| err.to_string())?;
        if policy == "replace" {
            tx.execute("DELETE FROM records", [])
                .map_err(|err| err.to_string())?;
            tx.execute("DELETE FROM field_rev", [])
                .map_err(|err| err.to_string())?;
            tx.execute("DELETE FROM sync_base", [])
                .map_err(|err| err.to_string())?;
        }
        let mut written = 0usize;
        for (key, kind) in crate::library::RECORD_SECTIONS {
            let Some(items) = doc.get(*key).and_then(|v| v.as_array()) else {
                continue;
            };
            for item in items {
                if abort_after == Some(written) {
                    return Err("aborted".into());
                }
                if policy == "merge" {
                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    tx.execute("DELETE FROM records WHERE id = ?1", params![id])
                        .map_err(|err| err.to_string())?;
                    tx.execute("DELETE FROM field_rev WHERE record_id = ?1", params![id])
                        .map_err(|err| err.to_string())?;
                    tx.execute("DELETE FROM sync_base WHERE id = ?1", params![id])
                        .map_err(|err| err.to_string())?;
                }
                insert_raw(&tx, kind, item, &local_device)?;
                written += 1;
            }
        }
        if let Some(settings) = doc.get("settings").filter(|v| !v.is_null()) {
            if abort_after == Some(written) {
                return Err("aborted".into());
            }
            validate_settings(&tx, settings)?;
            apply_settings(&tx, settings)?;
            apply_weather_meta(&tx, settings)?;
        }
        let mut decoded_blobs = Vec::new();
        if let Some(blobs) = doc.get("blobs").and_then(Value::as_object) {
            let mut total_bytes = 0usize;
            for (hash, encoded) in blobs {
                let text = encoded.as_str().ok_or("bad-row")?;
                let bytes = decode_base64(text)?;
                if bytes.len() > 32 * 1024 * 1024 || !attachment_ok(&bytes) {
                    return Err("bad-row".into());
                }
                total_bytes = total_bytes.saturating_add(bytes.len());
                if total_bytes > 256 * 1024 * 1024 {
                    return Err("bad-row".into());
                }
                let actual = hex_encode(&Sha256::digest(&bytes));
                if actual != hash.to_ascii_lowercase() {
                    return Err("bad-row".into());
                }
                decoded_blobs.push((actual, bytes));
            }
        }
        for (hash, bytes) in decoded_blobs {
            let stored = self.put_blob(&bytes)?;
            if stored != hash {
                return Err("bad-row".into());
            }
        }
        tx.commit().map_err(|err| err.to_string())?;
        Ok(())
    }
}

fn collect_blob_hashes(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(hash) = map.get("sha256").and_then(Value::as_str) {
                if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    found.insert(hash.to_ascii_lowercase());
                }
            }
            for nested in map.values() {
                collect_blob_hashes(nested, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_blob_hashes(item, found);
            }
        }
        _ => {}
    }
}

fn attachment_ok(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF")
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}

fn strip_coordinates(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for key in ["grid_latitude", "grid_longitude", "latitude", "longitude"] {
        object.remove(key);
    }
    if let Some(provenance) = object.get_mut("provenance") {
        if let Some(nested) = provenance.as_object_mut() {
            for key in ["grid_latitude", "grid_longitude", "latitude", "longitude"] {
                nested.remove(key);
            }
        }
    }
}

fn insert_raw(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    item: &Value,
    device: &str,
) -> Result<(), String> {
    let id = item
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if id.is_empty() {
        return Err(format!("missing:{kind}-id"));
    }
    let created = item
        .get("created_at")
        .and_then(|v| v.as_str())
        .filter(|text| !text.is_empty())
        .ok_or("bad-row")?
        .to_string();
    let updated = item
        .get("updated_at")
        .and_then(|v| v.as_str())
        .filter(|text| !text.is_empty())
        .unwrap_or(&created)
        .to_string();
    let revision = item
        .get("revision")
        .and_then(|v| v.as_i64())
        .ok_or("bad-row")?;
    let record_device = item
        .get("device_id")
        .and_then(|v| v.as_str())
        .filter(|text| !text.is_empty())
        .unwrap_or(device)
        .to_string();
    let deleted_at = item
        .get("deleted_at")
        .and_then(|v| v.as_str())
        .filter(|text| !text.is_empty())
        .map(|text| text.to_string());
    let mut body = item.clone();
    if let Some(object) = body.as_object_mut() {
        for key in [
            "id",
            "created_at",
            "updated_at",
            "revision",
            "deleted_at",
            "device_id",
            "kind",
        ] {
            object.remove(key);
        }
        if kind == "rifle" {
            object.insert("serial".into(), json!(""));
        }
    }
    tx.execute(
        "INSERT INTO records (id, kind, created_at, updated_at, revision, deleted_at, device_id, body)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, kind, created, updated, revision, deleted_at, record_device, body.to_string()],
    )
    .map_err(|err| err.to_string())?;
    for field in field_values(&body).keys() {
        tx.execute(
            "INSERT INTO field_rev (record_id, field, updated_at, device_id, revision)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, field, updated, record_device, revision],
        )
        .map_err(|err| err.to_string())?;
    }
    Ok(())
}
