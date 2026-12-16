//! SQLite library. Each record stores SI values beside the original text.
//!
//! Settings hold the unit preset. Changing that preset does not update record
//! bodies, so a save/reload after a switch keeps the same normalized values.

mod blobs;
mod quantity;
mod records;
mod schema;
mod settings;
mod transfer;

#[cfg(test)]
mod tests;

pub(crate) use blobs::{
    decode_base64, decode_base64_limit, ensure_private_dir, ensure_private_file, hex_encode,
    secure_temp_dir, write_private_file, write_temp_file,
};
pub use quantity::now_iso;
pub(crate) use quantity::{atmosphere_from_form, stored_atmosphere, text_or};
pub(crate) use records::optional_live;
#[allow(unused_imports)]
pub(crate) use records::stamp;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use holdover_core::{
    card_pages, running_presets, DEFAULT_EJECTA_MPS, EJECTA_CONVENTION, SJF_MOOSE_RING_DIAMETER_CM,
    SJF_ROE_BUCK_RING_DIAMETER_CM,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use uuid::Uuid;

use schema::{default_air, default_effects, SCHEMA};
use settings::decorate_settings;

#[derive(Clone, Debug)]
pub struct UnitSet {
    pub preset: String,
    pub length: String,
    pub small: String,
    pub angle: String,
    pub temperature: String,
    pub pressure: String,
    pub velocity: String,
    pub mass: String,
    pub energy: String,
    pub angular: String,
}

impl UnitSet {
    pub fn metric() -> Self {
        Self {
            preset: "metric".into(),
            length: "m".into(),
            small: "cm".into(),
            angle: "mrad".into(),
            temperature: "C".into(),
            pressure: "hPa".into(),
            velocity: "mps".into(),
            mass: "g".into(),
            energy: "J".into(),
            angular: "mrad".into(),
        }
    }

    pub fn us() -> Self {
        Self {
            preset: "us".into(),
            length: "yd".into(),
            small: "in".into(),
            angle: "MOA".into(),
            temperature: "F".into(),
            pressure: "inHg".into(),
            velocity: "mph".into(),
            mass: "gr".into(),
            energy: "ftlb".into(),
            angular: "MOA".into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "length": self.length,
            "small": self.small,
            "angle": self.angle,
            "temperature": self.temperature,
            "pressure": self.pressure,
            "velocity": self.velocity,
            "mass": self.mass,
            "energy": self.energy,
            "angular": self.angular,
        })
    }

    pub(super) fn resolved(preset: &str, custom: &Value) -> Self {
        let base = if preset == "us" {
            Self::us()
        } else {
            Self::metric()
        };
        if preset != "custom" {
            return Self {
                preset: preset.to_string(),
                ..base
            };
        }
        let pick = |key: &str, fallback: &str| {
            custom
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or(fallback)
                .to_string()
        };
        Self {
            preset: "custom".into(),
            length: pick("length", &base.length),
            small: pick("small", &base.small),
            angle: pick("angle", &base.angle),
            temperature: pick("temperature", &base.temperature),
            pressure: pick("pressure", &base.pressure),
            velocity: pick("velocity", &base.velocity),
            mass: pick("mass", &base.mass),
            energy: pick("energy", &base.energy),
            angular: pick("angular", &base.angular),
        }
    }
}

pub struct WeatherPlace {
    pub name: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub stale_minutes: u64,
}

pub struct Store {
    pub(crate) conn: Connection,
    db_path: PathBuf,
}

pub enum DocumentOpenSource {
    File(PathBuf),
    Link(String),
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if !path.exists() {
                let _ = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path);
            }
        }
        let conn = Connection::open(path).map_err(|err| err.to_string())?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|err| err.to_string())?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|err| err.to_string())?;
        tighten_db_files(path);
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|err| err.to_string())?;
        if version < 1 {
            let tx = conn
                .unchecked_transaction()
                .map_err(|err| err.to_string())?;
            tx.execute_batch(SCHEMA).map_err(|err| err.to_string())?;
            tx.pragma_update(None, "user_version", 1)
                .map_err(|err| err.to_string())?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('device_id', ?1)",
                params![Uuid::new_v4().to_string()],
            )
            .map_err(|err| err.to_string())?;
            let units = UnitSet::metric();
            tx.execute(
                "INSERT INTO settings (
                    id, onboarded, preset, units_json, appearance, large_text, reduced_motion,
                    card_pinned, angular, active_profile_id, current_air_json, effects_json,
                    range_step, wind_step, last_range, last_wind_speed, last_wind_direction, last_inclination
                 ) VALUES (1, 0, 'metric', ?1, 'follow', 0, 0, 0, 'mrad', '', ?2, ?3,
                    '10 m', '1 mps', '300 m', '0 mps', '12oc', '0 deg')",
                params![units.to_json().to_string(), default_air().to_string(), default_effects().to_string()],
            ).map_err(|err| err.to_string())?;
            tx.commit().map_err(|err| err.to_string())?;
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_base (
                id TEXT PRIMARY KEY,
                device_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                deleted INTEGER NOT NULL,
                suppress TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS field_rev (
                record_id TEXT NOT NULL,
                field TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                device_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                PRIMARY KEY (record_id, field)
            );
            CREATE TABLE IF NOT EXISTS lan_peer (
                spki TEXT PRIMARY KEY,
                device_id TEXT NOT NULL,
                name TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL,
                paired_at TEXT NOT NULL
            );",
        )
        .map_err(|err| err.to_string())?;
        Ok(Self {
            conn,
            db_path: path.to_path_buf(),
        })
    }

    pub(super) fn with_tx<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        if self.conn.is_autocommit() {
            let tx = self
                .conn
                .unchecked_transaction()
                .map_err(|err| err.to_string())?;
            let result = f()?;
            tx.commit().map_err(|err| err.to_string())?;
            Ok(result)
        } else {
            self.conn
                .execute_batch("SAVEPOINT sp_nested")
                .map_err(|err| err.to_string())?;
            match f() {
                Ok(value) => {
                    self.conn
                        .execute_batch("RELEASE SAVEPOINT sp_nested")
                        .map_err(|err| err.to_string())?;
                    Ok(value)
                }
                Err(err) => {
                    let _ = self.conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT sp_nested; RELEASE SAVEPOINT sp_nested",
                    );
                    Err(err)
                }
            }
        }
    }

    pub fn device_id(&self) -> Result<String, String> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'device_id'",
                [],
                |row| row.get(0),
            )
            .map_err(|err| err.to_string())
    }

    pub fn bootstrap(&self) -> Result<Value, String> {
        let units = self.units()?;
        let mut settings = self.settings_json()?;
        decorate_settings(&mut settings, &units);
        Ok(json!({
            "onboarded": self.flag("onboarded")?,
            "settings": settings,
            "equipment": self.equipment_json(&units)?,
            "strings": crate::strings::english_strings(),
            "version": env!("CARGO_PKG_VERSION"),
            "licence": include_str!("../../../../LICENSE"),
            "disclaimer": holdover_core::DISCLAIMER,
            "spin_provenance": holdover_core::SPIN_DRIFT_PROVENANCE,
            "targets": {
                "moose_cm": SJF_MOOSE_RING_DIAMETER_CM,
                "roe_cm": SJF_ROE_BUCK_RING_DIAMETER_CM,
                "library": holdover_core::library_value(),
            },
            "reticles": holdover_core::generic_reticles()
                .iter()
                .map(holdover_core::reticle_json)
                .collect::<Vec<_>>(),
            "running": running_presets()
                .iter()
                .map(|preset| {
                    json!({
                        "id": preset.id,
                        "name": preset.name,
                        "range_m": preset.range_m,
                        "speed_mps": preset.speed_mps,
                        "speed_known": preset.speed_known,
                        "note": preset.note,
                    })
                })
                .collect::<Vec<_>>(),
            "card_pages": card_pages()
                .iter()
                .map(|page| {
                    json!({
                        "id": page.id,
                        "name": page.name,
                        "width_mm": page.width_mm,
                        "height_mm": page.height_mm,
                    })
                })
                .collect::<Vec<_>>(),
            "ejecta_mps": DEFAULT_EJECTA_MPS,
            "ejecta_convention": EJECTA_CONVENTION,
            "paper": self.paper_id()?,
        }))
    }

    pub(crate) fn meta_get(&self, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn meta_put(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub(super) fn meta_del(&self, key: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM meta WHERE key = ?1", params![key])
            .map_err(|err| err.to_string())?;
        Ok(())
    }
}

fn tighten_db_files(path: &Path) {
    ensure_private_file(path);
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    ensure_private_file(Path::new(&wal));
    let mut shm = path.as_os_str().to_os_string();
    shm.push("-shm");
    ensure_private_file(Path::new(&shm));
}
