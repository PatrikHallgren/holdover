use std::fs;

use holdover_core::Dimension;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use uuid::Uuid;

use super::blobs::write_temp_file;
use super::quantity::{
    decorate, hand, now_iso, optional_qty, put_qty, put_required, required_qty, required_text,
    text_field, text_or,
};
use super::settings::{air_body, decorate_air, parse_air};
use super::{DocumentOpenSource, Store, UnitSet};

struct PriorRow {
    body: String,
    updated_at: String,
    device_id: String,
    revision: i64,
}

impl Store {
    pub fn save_rifle(&self, body: &Value) -> Result<Value, String> {
        let mut record = json!({
            "label": required_text(body, "label")?,
            "make_model": text_or(body, "make_model"),
            "twist_text": text_field(body, "twist"),
            "twist_hand": hand(body)?,
            "serial": text_or(body, "serial"),
        });
        put_qty(
            &mut record,
            "barrel_length",
            optional_qty(body, "barrel_length", Dimension::Length, "in")?,
        )?;
        put_required(
            &mut record,
            "sight_height",
            required_qty(body, "sight_height", Dimension::Length, "mm")?,
        )?;
        put_qty(
            &mut record,
            "weight",
            optional_qty(body, "weight", Dimension::Mass, "kg")?,
        )?;
        let id = self.write_record("rifle", body, record)?;
        self.record_value("rifle", &id)
    }

    pub fn save_scope(&self, body: &Value) -> Result<Value, String> {
        let focal = body
            .get("focal_plane")
            .and_then(|v| v.as_str())
            .unwrap_or("ffp");
        if !matches!(focal, "ffp" | "sfp") {
            return Err("focal plane must be ffp or sfp".into());
        }
        let (click_rad, click_text) = required_qty(body, "click", Dimension::Angle, "mrad")?;
        if click_rad <= 0.0 {
            return Err("click value must be positive".into());
        }
        let tracking = body
            .get("tracking_factor")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        if !(0.5..=1.5).contains(&tracking) {
            return Err("tracking factor must be between 0.5 and 1.5".into());
        }
        let mut record = json!({
            "label": required_text(body, "label")?,
            "make_model": text_or(body, "make_model"),
            "focal_plane": focal,
            "mag_min": body.get("mag_min").and_then(|v| v.as_f64()),
            "mag_max": body.get("mag_max").and_then(|v| v.as_f64()),
            "calibrated_mag": body.get("calibrated_mag").and_then(|v| v.as_f64()),
            "click_rad": click_rad,
            "click_text": click_text,
            "tracking_factor": tracking,
        });
        put_qty(
            &mut record,
            "travel_up",
            optional_qty(body, "travel_up", Dimension::Angle, "mrad")?,
        )?;
        put_qty(
            &mut record,
            "travel_down",
            optional_qty(body, "travel_down", Dimension::Angle, "mrad")?,
        )?;
        put_qty(
            &mut record,
            "travel_left",
            optional_qty(body, "travel_left", Dimension::Angle, "mrad")?,
        )?;
        put_qty(
            &mut record,
            "travel_right",
            optional_qty(body, "travel_right", Dimension::Angle, "mrad")?,
        )?;
        let id = self.write_record("scope", body, record)?;
        self.record_value("scope", &id)
    }

    pub fn save_bullet(&self, body: &Value) -> Result<Value, String> {
        let model = body
            .get("drag_model")
            .and_then(|v| v.as_str())
            .unwrap_or("G7")
            .to_ascii_uppercase();
        holdover_core::DragModel::parse(&model).map_err(|err| err.to_string())?;
        let reference = body
            .get("bc_reference")
            .and_then(|v| v.as_str())
            .unwrap_or("ICAO");
        if !matches!(reference, "ICAO" | "Army") {
            return Err("BC reference must be ICAO or Army".into());
        }
        let bc = body
            .get("bc")
            .and_then(|v| v.as_f64())
            .ok_or("a BC is required")?;
        if bc <= 0.0 {
            return Err("BC must be positive".into());
        }
        let mut warning = bc_warning(&model, bc);
        let mut bands = vec![json!({"bc": bc, "min_mps": 0.0, "min_text": "0 mps"})];
        if body.get("bc2").and_then(|v| v.as_f64()).is_some() {
            let bc2 = body["bc2"].as_f64().unwrap();
            if bc2 <= 0.0 {
                return Err("the second BC must be positive".into());
            }
            let (min_mps, min_text) = required_qty(body, "bc2_min", Dimension::Velocity, "mps")?;
            bands.push(json!({"bc": bc2, "min_mps": min_mps, "min_text": min_text}));
            if let Some(extra) = bc_warning(&model, bc2) {
                warning = Some(extra);
            }
        }
        let (diameter_m, diameter_text) = required_qty(body, "diameter", Dimension::Length, "in")?;
        let (weight_kg, weight_text) = required_qty(body, "weight", Dimension::Mass, "gr")?;
        let mut record = json!({
            "label": required_text(body, "label")?,
            "make_model": text_or(body, "make_model"),
            "diameter_m": diameter_m,
            "diameter_text": diameter_text,
            "weight_kg": weight_kg,
            "weight_text": weight_text,
            "drag_model": model,
            "bc_reference": reference,
            "source_note": text_or(body, "source_note"),
            "bands": bands,
        });
        put_qty(
            &mut record,
            "length",
            optional_qty(body, "length", Dimension::Length, "in")?,
        )?;
        let id = self.write_record("bullet", body, record)?;
        let mut value = self.record_value("bullet", &id)?;
        if let Some(warning) = warning {
            value["warning"] = json!(warning);
        }
        Ok(value)
    }

    pub fn save_load(&self, body: &Value) -> Result<Value, String> {
        let bullet_id = required_text(body, "bullet_id")?;
        self.require_live("bullet", &bullet_id)?;
        let (mv, mv_text) = required_qty(body, "mv", Dimension::Velocity, "mps")?;
        let mut record = json!({
            "label": required_text(body, "label")?,
            "bullet_id": bullet_id,
            "mv_mps": mv,
            "mv_text": mv_text,
            "source_note": text_or(body, "source_note"),
        });
        put_qty(
            &mut record,
            "mv_temperature",
            optional_qty(body, "mv_temperature", Dimension::Temperature, "C")?,
        )?;
        put_qty(
            &mut record,
            "sensitivity",
            optional_qty(body, "sensitivity", Dimension::Velocity, "mps")?,
        )?;
        let id = self.write_record("load", body, record)?;
        self.record_value("load", &id)
    }

    pub fn save_profile(&self, body: &Value) -> Result<Value, String> {
        let label = required_text(body, "label")?;
        let rifle_id = required_text(body, "rifle_id")?;
        let scope_id = required_text(body, "scope_id")?;
        let load_id = required_text(body, "load_id")?;
        self.require_live("rifle", &rifle_id)?;
        self.require_live("scope", &scope_id)?;
        self.require_live("load", &load_id)?;
        let (range_m, range_text) = required_qty(body, "zero_range", Dimension::Length, "m")?;
        let (offset_m, offset_text) = required_qty(body, "zero_offset", Dimension::Length, "cm")?;
        let air = parse_air(body, "zero_")?;
        let zero_powder = optional_qty(body, "zero_powder", Dimension::Temperature, "C")?;
        let id = self.with_tx(|| {
            let existing =
                self.profile_air_id(body.get("id").and_then(|v| v.as_str()).unwrap_or(""));
            let air_id = if let Some(id) = existing {
                let mut air_body = air_body(&air);
                air_body["label"] = json!("Zero atmosphere");
                self.write_record("atmosphere", &json!({"id": id}), air_body)?;
                id
            } else {
                let mut air_body = air_body(&air);
                air_body["label"] = json!("Zero atmosphere");
                self.write_record("atmosphere", &json!({}), air_body)?
            };
            let mut record = json!({
                "label": label,
                "rifle_id": rifle_id,
                "scope_id": scope_id,
                "load_id": load_id,
                "zero_range_m": range_m,
                "zero_range_text": range_text,
                "zero_offset_m": offset_m,
                "zero_offset_text": offset_text,
                "zero_atmosphere_id": air_id,
            });
            put_qty(&mut record, "zero_powder", zero_powder)?;
            if let Some(id) = body
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                if let Ok(existing) = self.body("profile", id) {
                    if let Some(truing) = existing.get("truing") {
                        record["truing"] = truing.clone();
                    }
                }
            }
            let id = self.write_record("profile", body, record)?;
            if self.active_id()?.is_empty() {
                self.set_active(&id)?;
            }
            Ok(id)
        })?;
        self.profile_value(&id)
    }

    pub fn delete_record(&self, kind: &str, id: &str) -> Result<(), String> {
        self.with_tx(|| {
            self.ensure_unlinked(kind, id)?;
            let now = now_iso();
            let device = self.device_id()?;
            let changed = self
                .conn
                .execute(
                    "UPDATE records SET deleted_at = ?1, updated_at = ?1, revision = revision + 1,
                        device_id = ?4
                 WHERE id = ?2 AND kind = ?3 AND deleted_at IS NULL",
                    params![now, id, kind, device],
                )
                .map_err(|err| err.to_string())?;
            if changed == 0 {
                return Err("record not found".into());
            }
            if kind == "profile" {
                self.conn
                    .execute(
                        "UPDATE settings SET active_profile_id = '' WHERE active_profile_id = ?1",
                        params![id],
                    )
                    .map_err(|err| err.to_string())?;
            }
            Ok(())
        })
    }

    /// Bring back a soft-deleted record. The body is unchanged.
    pub fn restore_record(&self, kind: &str, id: &str) -> Result<Value, String> {
        if kind == "history" {
            return Err("use restore history for an older version".into());
        }
        let now = now_iso();
        let device = self.device_id()?;
        let changed = self
            .conn
            .execute(
                "UPDATE records SET deleted_at = NULL, updated_at = ?1, revision = revision + 1,
                    device_id = ?4
             WHERE id = ?2 AND kind = ?3 AND deleted_at IS NOT NULL",
                params![now, id, kind, device],
            )
            .map_err(|err| err.to_string())?;
        if changed == 0 {
            return Err("archived record not found".into());
        }
        self.record_value(kind, id)
    }

    /// Write the snapshot back onto the live record. The current body is kept as history first.
    pub fn restore_history(&self, id: &str) -> Result<Value, String> {
        let row = self.body("history", id)?;
        let kind = row
            .get("subject_kind")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let subject = row.get("subject_id").and_then(|v| v.as_str()).unwrap_or("");
        let snapshot = row.get("snapshot").cloned().unwrap_or(Value::Null);
        if kind.is_empty() || subject.is_empty() || !snapshot.is_object() {
            return Err("this history row has no snapshot".into());
        }
        if self.require_live(kind, subject).is_err() {
            if self.is_archived(kind, subject)? {
                return Err("restore the archived record before an older version".into());
            }
            return Err(format!("{kind} was not found"));
        }
        self.write_record(kind, &json!({ "id": subject }), snapshot)?;
        self.record_value(kind, subject)
    }

    pub fn save_load_log(&self, body: &Value) -> Result<Value, String> {
        let load_id = required_text(body, "load_id")?;
        self.require_live("load", &load_id)?;
        let mut record = json!({
            "label": required_text(body, "label")?,
            "load_id": load_id,
            "powder": text_or(body, "powder"),
            "powder_lot": text_or(body, "powder_lot"),
            "primer": text_or(body, "primer"),
            "primer_lot": text_or(body, "primer_lot"),
            "case_brand": text_or(body, "case_brand"),
            "case_lot": text_or(body, "case_lot"),
            "bullet_lot": text_or(body, "bullet_lot"),
            "notes": text_or(body, "notes"),
            "chrono_ids": self.live_id_list(body, "chrono_ids", "chrono")?,
            "document_ids": self.live_id_list(body, "document_ids", "document")?,
        });
        put_qty(
            &mut record,
            "charge",
            optional_qty(body, "charge", Dimension::Mass, "gr")?,
        )?;
        put_qty(
            &mut record,
            "coal",
            optional_qty(body, "coal", Dimension::Length, "mm")?,
        )?;
        let id = self.write_record("load_log", body, record)?;
        self.record_value("load_log", &id)
    }

    pub fn save_document(&self, body: &Value) -> Result<Value, String> {
        let title = required_text(body, "title")?;
        if title.chars().count() > 300 {
            return Err("the title is too long".into());
        }
        let link = text_or(body, "link_url");
        if !link.is_empty() && !is_http_url(&link) {
            return Err("a link has to start with http:// or https://".into());
        }
        let notes = text_or(body, "notes");
        if notes.chars().count() > 8000 {
            return Err("the notes are too long".into());
        }
        let existing_id = body
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let previous = if let Some(id) = &existing_id {
            Some(self.body("document", id)?)
        } else {
            None
        };
        let (sha, filename, bytes) = if let Some(file) = body.get("file").filter(|v| !v.is_null()) {
            let stored = self.store_pdf(file)?;
            (stored.0, stored.1, stored.2)
        } else if let Some(previous) = &previous {
            (
                previous
                    .get("sha256")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                previous
                    .get("filename")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                previous.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
            )
        } else {
            (String::new(), String::new(), 0)
        };
        if link.is_empty() && sha.is_empty() {
            return Err("add a link or a PDF".into());
        }
        let load_id = optional_live(self, body, "load_id", "load")?;
        let rifle_id = optional_live(self, body, "rifle_id", "rifle")?;
        let bullet_id = optional_live(self, body, "bullet_id", "bullet")?;
        let record = json!({
            "label": title,
            "title": title,
            "edition": text_or(body, "edition"),
            "edition_date": text_or(body, "edition_date"),
            "notes": notes,
            "link_url": link,
            "sha256": sha,
            "filename": filename,
            "bytes": bytes,
            "load_id": load_id,
            "rifle_id": rifle_id,
            "bullet_id": bullet_id,
        });
        let id = self.write_record("document", body, record)?;
        self.record_value("document", &id)
    }

    /// Locate the stored blob or link for a document without performing file I/O.
    pub(crate) fn document_open_source(&self, id: &str) -> Result<DocumentOpenSource, String> {
        let doc = self.body("document", id)?;
        if let Some(hash) = doc
            .get("sha256")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let path = self.blob_path(hash)?;
            return Ok(DocumentOpenSource::File(path));
        }
        if let Some(url) = doc
            .get("link_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if !is_http_url(url) {
                return Err("a link has to start with http:// or https://".into());
            }
            return Ok(DocumentOpenSource::Link(url.to_string()));
        }
        Err("this document has no file and no link".into())
    }

    /// Path or URL the shell can hand to the system opener. The bytes are never executed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn document_target(&self, id: &str) -> Result<Value, String> {
        match self.document_open_source(id)? {
            DocumentOpenSource::File(path) => {
                let bytes =
                    fs::read(&path).map_err(|_| "the PDF is not on this computer".to_string())?;
                let dest = write_temp_file("holdover-doc", "pdf", &bytes)?;
                Ok(json!({
                    "kind": "file",
                    "path": dest.display().to_string(),
                }))
            }
            DocumentOpenSource::Link(url) => Ok(json!({ "kind": "link", "path": url })),
        }
    }

    pub fn profile_bundle(&self, id: &str) -> Result<Value, String> {
        let profile = self.body("profile", id)?;
        let rifle = self.body("rifle", profile["rifle_id"].as_str().unwrap_or(""))?;
        let scope = self.body("scope", profile["scope_id"].as_str().unwrap_or(""))?;
        let load = self.body("load", profile["load_id"].as_str().unwrap_or(""))?;
        let bullet = self.body("bullet", load["bullet_id"].as_str().unwrap_or(""))?;
        let zero_air = self.body(
            "atmosphere",
            profile["zero_atmosphere_id"].as_str().unwrap_or(""),
        )?;
        Ok(json!({
            "profile": profile,
            "rifle": rifle,
            "scope": scope,
            "load": load,
            "bullet": bullet,
            "zero_air": zero_air,
        }))
    }

    pub(super) fn equipment_json(&self, units: &UnitSet) -> Result<Value, String> {
        Ok(json!({
            "rifles": self.list_kind("rifle", units)?,
            "scopes": self.list_kind("scope", units)?,
            "bullets": self.list_kind("bullet", units)?,
            "loads": self.list_kind("load", units)?,
            "profiles": self.list_profiles(units)?,
            "chronos": self.list_kind("chrono", units)?,
            "reticles": self.list_kind("reticle", units)?,
            "targets": self.list_kind("target", units)?,
            "documents": self.list_kind("document", units)?,
            "load_logs": self.list_kind("load_log", units)?,
            "groups": self.list_kind("group", units)?,
            "archived": self.list_archived()?,
            "history": self.history_json()?,
        }))
    }

    fn list_kind(&self, kind: &str, units: &UnitSet) -> Result<Vec<Value>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, body, revision FROM records WHERE kind = ?1 AND deleted_at IS NULL",
            )
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map(params![kind], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|err| err.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, body, revision) = row.map_err(|err| err.to_string())?;
            let mut value: Value = serde_json::from_str(&body).map_err(|err| err.to_string())?;
            stamp(&mut value, &id, kind, revision);
            decorate(&mut value, units);
            out.push(value);
        }
        out.sort_by(|left, right| {
            left["label"]
                .as_str()
                .unwrap_or("")
                .cmp(right["label"].as_str().unwrap_or(""))
        });
        Ok(out)
    }

    pub(super) fn list_profiles(&self, units: &UnitSet) -> Result<Vec<Value>, String> {
        let mut profiles = self.list_kind("profile", units)?;
        for profile in &mut profiles {
            let id = profile["id"].as_str().unwrap_or("").to_string();
            if let Ok(bundle) = self.profile_bundle(&id) {
                profile["zero_air"] = bundle["zero_air"].clone();
                decorate_air(profile.get_mut("zero_air").unwrap_or(&mut json!({})), units);
                let rifle = bundle["rifle"]["label"].as_str().unwrap_or("");
                let load = bundle["load"]["label"].as_str().unwrap_or("");
                profile["summary"] = json!(format!(
                    "{} · {} {} · {}",
                    profile["label"].as_str().unwrap_or("Profile"),
                    profile["zero_range_display"].as_str().unwrap_or(""),
                    units.length,
                    rifle
                ));
                profile["load_label"] = json!(load);
                profile["rifle_label"] = json!(rifle);
            }
        }
        Ok(profiles)
    }

    fn profile_value(&self, id: &str) -> Result<Value, String> {
        let units = self.units()?;
        let profiles = self.list_profiles(&units)?;
        profiles
            .into_iter()
            .find(|profile| profile["id"] == id)
            .ok_or_else(|| "profile was not found".into())
    }

    pub(crate) fn record_value(&self, kind: &str, id: &str) -> Result<Value, String> {
        let units = self.units()?;
        let rows = self.list_kind(kind, &units)?;
        rows.into_iter()
            .find(|row| row["id"] == id)
            .ok_or_else(|| format!("{kind} was not found"))
    }

    pub(crate) fn body(&self, kind: &str, id: &str) -> Result<Value, String> {
        let (raw, revision): (String, i64) = self.conn.query_row(
            "SELECT body, revision FROM records WHERE id = ?1 AND kind = ?2 AND deleted_at IS NULL",
            params![id, kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(|_| format!("{kind} {id} was not found"))?;
        let mut value: Value = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
        stamp(&mut value, id, kind, revision);
        Ok(value)
    }

    pub(crate) fn write_record(
        &self,
        kind: &str,
        request: &Value,
        body: Value,
    ) -> Result<String, String> {
        self.with_tx(|| {
            let now = now_iso();
            if let Some(id) = request
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                if kind != "history" {
                    self.snapshot_previous(kind, id, &body)?;
                }
                let device = self.device_id()?;
                let prior = self.prior_row(id)?;
                let changed = self
                    .conn
                    .execute(
                        "UPDATE records SET body = ?1, updated_at = ?2, revision = revision + 1,
                        device_id = ?5
                     WHERE id = ?3 AND kind = ?4 AND deleted_at IS NULL",
                        params![body.to_string(), now, id, kind, device],
                    )
                    .map_err(|err| err.to_string())?;
                if changed == 0 {
                    return Err(format!("{kind} was not found"));
                }
                let revision = prior.as_ref().map(|row| row.revision + 1).unwrap_or(1);
                self.restamp(id, prior.as_ref(), &body, &now, &device, revision)?;
                return Ok(id.to_string());
            }
            self.insert_record(kind, &body)
        })
    }

    fn insert_record(&self, kind: &str, body: &Value) -> Result<String, String> {
        let now = now_iso();
        let device = self.device_id()?;
        let id = Uuid::new_v4().to_string();
        self.conn
            .execute(
                "INSERT INTO records (id, kind, created_at, updated_at, revision, deleted_at, device_id, body)
                 VALUES (?1, ?2, ?3, ?3, 1, NULL, ?4, ?5)",
                params![id, kind, now, device, body.to_string()],
            )
            .map_err(|err| err.to_string())?;
        self.restamp(&id, None, body, &now, &device, 1)?;
        Ok(id)
    }

    fn prior_row(&self, id: &str) -> Result<Option<PriorRow>, String> {
        self.conn
            .query_row(
                "SELECT body, updated_at, device_id, revision FROM records WHERE id = ?1",
                params![id],
                |row| {
                    Ok(PriorRow {
                        body: row.get(0)?,
                        updated_at: row.get(1)?,
                        device_id: row.get(2)?,
                        revision: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(|err| err.to_string())
    }

    /// Keep a stamp on each field that did not change, and a new stamp on each
    /// field that did. LAN sync uses that to merge independent edits.
    fn restamp(
        &self,
        id: &str,
        prior: Option<&PriorRow>,
        new_body: &Value,
        now: &str,
        device: &str,
        revision: i64,
    ) -> Result<(), String> {
        use holdover_core::{field_values, FieldStamp};
        let parsed_prior = prior.and_then(|row| serde_json::from_str::<Value>(&row.body).ok());
        let old_values = parsed_prior.as_ref().map(field_values).unwrap_or_default();
        let new_values = field_values(new_body);
        let mut stamps = self.field_stamps(id)?;
        if stamps.is_empty() {
            if let Some(row) = prior {
                let inherited = FieldStamp {
                    updated_at: row.updated_at.clone(),
                    device_id: row.device_id.clone(),
                    revision: row.revision,
                };
                for key in old_values.keys() {
                    stamps.insert(key.clone(), inherited.clone());
                }
            }
        }
        let fresh = FieldStamp {
            updated_at: now.to_string(),
            device_id: device.to_string(),
            revision,
        };
        for key in old_values.keys().chain(new_values.keys()) {
            if old_values.get(key) != new_values.get(key) {
                if new_values.contains_key(key) {
                    stamps.insert(key.clone(), fresh.clone());
                } else {
                    stamps.remove(key);
                }
            } else if new_values.contains_key(key) && !stamps.contains_key(key) {
                stamps.insert(key.clone(), fresh.clone());
            }
        }
        stamps.retain(|key, _| new_values.contains_key(key));
        self.conn
            .execute("DELETE FROM field_rev WHERE record_id = ?1", params![id])
            .map_err(|err| err.to_string())?;
        for (field, stamp) in stamps {
            self.conn
                .execute(
                    "INSERT INTO field_rev (record_id, field, updated_at, device_id, revision)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, field, stamp.updated_at, stamp.device_id, stamp.revision],
                )
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    pub(crate) fn field_stamps(
        &self,
        id: &str,
    ) -> Result<std::collections::BTreeMap<String, holdover_core::FieldStamp>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT field, updated_at, device_id, revision FROM field_rev WHERE record_id = ?1",
            )
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map(params![id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    holdover_core::FieldStamp {
                        updated_at: row.get(1)?,
                        device_id: row.get(2)?,
                        revision: row.get(3)?,
                    },
                ))
            })
            .map_err(|err| err.to_string())?;
        let mut out = std::collections::BTreeMap::new();
        for row in rows {
            let (field, stamp) = row.map_err(|err| err.to_string())?;
            out.insert(field, stamp);
        }
        Ok(out)
    }

    fn snapshot_previous(&self, kind: &str, id: &str, incoming: &Value) -> Result<(), String> {
        let found: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT body, revision FROM records WHERE id = ?1 AND kind = ?2 AND deleted_at IS NULL",
                params![id, kind],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        let Some((raw, revision)) = found else {
            return Ok(());
        };
        let old: Value = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
        if &old == incoming {
            return Ok(());
        }
        let label = old
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let snap = json!({
            "label": format!("{kind} {label}"),
            "subject_kind": kind,
            "subject_id": id,
            "subject_revision": revision,
            "subject_label": label,
            "snapshot": old,
        });
        self.insert_record("history", &snap)?;
        Ok(())
    }

    fn is_archived(&self, kind: &str, id: &str) -> Result<bool, String> {
        let found: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM records WHERE id = ?1 AND kind = ?2 AND deleted_at IS NOT NULL",
                params![id, kind],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        Ok(found.is_some())
    }

    pub(super) fn list_archived(&self) -> Result<Vec<Value>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, body, revision, deleted_at FROM records
             WHERE deleted_at IS NOT NULL AND kind != 'history'
             ORDER BY deleted_at DESC",
            )
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|err| err.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, kind, body, revision, deleted_at) = row.map_err(|err| err.to_string())?;
            let value: Value = serde_json::from_str(&body).unwrap_or(json!({}));
            out.push(json!({
                "id": id,
                "kind": kind,
                "label": value.get("label").and_then(|v| v.as_str()).unwrap_or(""),
                "revision": revision,
                "deleted_at": deleted_at,
            }));
        }
        Ok(out)
    }

    pub(super) fn history_json(&self) -> Result<Value, String> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM records WHERE kind = 'history' AND deleted_at IS NULL",
                [],
                |row| row.get(0),
            )
            .map_err(|err| err.to_string())?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, created_at, body FROM records
             WHERE kind = 'history' AND deleted_at IS NULL
             ORDER BY created_at DESC LIMIT 100",
            )
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|err| err.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, created_at, body) = row.map_err(|err| err.to_string())?;
            let value: Value = serde_json::from_str(&body).unwrap_or(json!({}));
            out.push(json!({
                "id": id,
                "created_at": created_at,
                "subject_kind": value.get("subject_kind").cloned().unwrap_or(Value::Null),
                "subject_id": value.get("subject_id").cloned().unwrap_or(Value::Null),
                "subject_label": value.get("subject_label").cloned().unwrap_or(Value::Null),
                "subject_revision": value.get("subject_revision").cloned().unwrap_or(Value::Null),
            }));
        }
        Ok(json!({ "count": count, "rows": out }))
    }

    fn live_id_list(&self, body: &Value, key: &str, kind: &str) -> Result<Vec<String>, String> {
        let Some(items) = body.get(key).and_then(|v| v.as_array()) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for item in items {
            let id = item.as_str().unwrap_or("").trim();
            if id.is_empty() {
                continue;
            }
            self.require_live(kind, id)?;
            if !out.iter().any(|existing: &String| existing == id) {
                out.push(id.to_string());
            }
        }
        Ok(out)
    }

    pub(crate) fn require_live(&self, kind: &str, id: &str) -> Result<(), String> {
        let found: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM records WHERE id = ?1 AND kind = ?2 AND deleted_at IS NULL",
                params![id, kind],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        if found.is_none() {
            return Err(format!("{kind} was not found"));
        }
        Ok(())
    }

    fn ensure_unlinked(&self, kind: &str, id: &str) -> Result<(), String> {
        let (sql, message): (&str, &str) = match kind {
            "rifle" => ("SELECT COUNT(*) FROM records WHERE kind = 'profile' AND deleted_at IS NULL AND json_extract(body, '$.rifle_id') = ?1", "still used by a profile"),
            "scope" => ("SELECT COUNT(*) FROM records WHERE kind = 'profile' AND deleted_at IS NULL AND json_extract(body, '$.scope_id') = ?1", "still used by a profile"),
            "bullet" => ("SELECT COUNT(*) FROM records WHERE kind = 'load' AND deleted_at IS NULL AND json_extract(body, '$.bullet_id') = ?1", "still used by a load"),
            "load" => ("SELECT COUNT(*) FROM records WHERE kind = 'profile' AND deleted_at IS NULL AND json_extract(body, '$.load_id') = ?1", "still used by a profile"),
            _ => return Ok(()),
        };
        let count: i64 = self
            .conn
            .query_row(sql, params![id], |row| row.get(0))
            .map_err(|err| err.to_string())?;
        if count > 0 {
            return Err(message.into());
        }
        Ok(())
    }

    fn profile_air_id(&self, id: &str) -> Option<String> {
        if id.is_empty() {
            return None;
        }
        self.body("profile", id)
            .ok()
            .and_then(|body| body["zero_atmosphere_id"].as_str().map(|s| s.to_string()))
    }

    pub fn mutate_body(
        &self,
        kind: &str,
        id: &str,
        mutate: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<(), String>,
    ) -> Result<(), String> {
        let raw: String = self
            .conn
            .query_row(
                "SELECT body FROM records WHERE id = ?1 AND kind = ?2 AND deleted_at IS NULL",
                params![id, kind],
                |row| row.get(0),
            )
            .map_err(|_| format!("{kind} {id} was not found"))?;
        let mut value: Value = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
        {
            let object = value.as_object_mut().ok_or("record")?;
            mutate(object)?;
        }
        self.write_record(kind, &json!({ "id": id }), value)?;
        Ok(())
    }

    pub fn save_reticle(&self, body: &Value) -> Result<Value, String> {
        let mut reticle = holdover_core::parse_reticle(body).map_err(|err| err.to_string())?;
        reticle.licence = "user-drawn".into();
        if reticle.source.trim().is_empty() {
            reticle.source = "User drawn in Holdover.".into();
        }
        let mut request = body.clone();
        if holdover_core::generic_by_id(&reticle.id).is_some() {
            if let Some(object) = request.as_object_mut() {
                object.remove("id");
            }
        }
        reticle.id = request
            .get("id")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        let mut stored = holdover_core::reticle_json(&reticle);
        if let Some(object) = stored.as_object_mut() {
            object.remove("id");
        }
        let id = self.write_record("reticle", &request, stored)?;
        self.record_value("reticle", &id)
    }

    pub fn save_target_record(&self, body: &Value) -> Result<Value, String> {
        let doc = holdover_core::apply_target_edit(body).map_err(|err| err.to_string())?;
        let mut request = json!({});
        if let Some(id) = body.get("id").and_then(|value| value.as_str()) {
            if holdover_core::target_by_id(id).is_none() {
                request["id"] = json!(id);
            }
        }
        let mut stored = holdover_core::target_json(&doc);
        if let Some(object) = stored.as_object_mut() {
            object.insert(
                "base_id".into(),
                json!(body.get("base_id").and_then(|v| v.as_str()).unwrap_or("")),
            );
            object.remove("id");
        }
        let id = self.write_record("target", &request, stored)?;
        self.record_value("target", &id)
    }

    pub fn saved_target(&self, id: &str) -> Result<Value, String> {
        self.body("target", id)
    }

    pub fn save_chrono_record(&self, body: &Value) -> Result<String, String> {
        let load_id = body
            .get("load_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        self.require_live("load", load_id)?;
        self.write_record("chrono", &json!({}), body.clone())
    }

    pub fn live_bodies(&self, kind: &str) -> Result<Vec<Value>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, body FROM records WHERE kind = ?1 AND deleted_at IS NULL")
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map(params![kind], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|err| err.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, raw) = row.map_err(|err| err.to_string())?;
            let mut value: Value = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
            if let Some(object) = value.as_object_mut() {
                object.insert("id".into(), json!(id));
            }
            out.push(value);
        }
        Ok(out)
    }

    pub(super) fn record_is_live(&self, id: &str) -> Result<bool, String> {
        let found: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM records WHERE id = ?1 AND deleted_at IS NULL",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        Ok(found.is_some())
    }

    pub(super) fn live_ids(&self) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM records WHERE deleted_at IS NULL")
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get(0))
            .map_err(|err| err.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|err| err.to_string())?);
        }
        Ok(out)
    }
}

pub(crate) fn stamp(value: &mut Value, id: &str, kind: &str, revision: i64) {
    if let Some(object) = value.as_object_mut() {
        object.insert("id".into(), json!(id));
        object.insert("kind".into(), json!(kind));
        object.insert("revision".into(), json!(revision));
    }
}

pub(crate) fn optional_live(
    store: &Store,
    body: &Value,
    key: &str,
    kind: &str,
) -> Result<String, String> {
    let id = text_or(body, key);
    if id.is_empty() {
        return Ok(String::new());
    }
    store.require_live(kind, &id)?;
    Ok(id)
}

fn is_http_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

pub(super) fn pdf_filename(raw: &str) -> Result<String, String> {
    let name = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim()
        .to_string();
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return Err("the PDF needs a file name".into());
    }
    if !name.to_ascii_lowercase().ends_with(".pdf") {
        return Err("Holdover stores a PDF, and this file is not one".into());
    }
    if name.chars().count() > 180 {
        return Err("the file name is too long".into());
    }
    Ok(name)
}

fn bc_warning(model: &str, bc: f64) -> Option<String> {
    if model == "G7" && !(0.1..=0.5).contains(&bc) {
        Some("G7 BC is usually between 0.1 and 0.5. Check it is not a G1 value.".into())
    } else if model == "G1" && !(0.1..=1.0).contains(&bc) {
        Some("G1 BC is usually between 0.1 and 1.0.".into())
    } else {
        None
    }
}
