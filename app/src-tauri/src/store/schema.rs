use serde_json::{json, Value};

use super::Store;

pub(super) const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE records (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  revision INTEGER NOT NULL,
  deleted_at TEXT,
  device_id TEXT NOT NULL,
  body TEXT NOT NULL
);
CREATE INDEX records_kind ON records(kind);
CREATE TABLE settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  onboarded INTEGER NOT NULL,
  preset TEXT NOT NULL,
  units_json TEXT NOT NULL,
  appearance TEXT NOT NULL,
  large_text INTEGER NOT NULL,
  reduced_motion INTEGER NOT NULL,
  card_pinned INTEGER NOT NULL,
  angular TEXT NOT NULL,
  active_profile_id TEXT NOT NULL,
  current_air_json TEXT NOT NULL,
  effects_json TEXT NOT NULL,
  range_step TEXT NOT NULL,
  wind_step TEXT NOT NULL,
  last_range TEXT NOT NULL,
  last_wind_speed TEXT NOT NULL,
  last_wind_direction TEXT NOT NULL,
  last_inclination TEXT NOT NULL
);
";

impl Store {
    pub fn seed_example(&self) -> Result<String, String> {
        let rifle = self.save_rifle(&json!({
            "label": "Example .308 rifle",
            "make_model": "Example",
            "twist": "1:10in",
            "twist_hand": "right",
            "sight_height": {"text": "45 mm", "unit": "mm"}
        }))?;
        let scope = self.save_scope(&json!({
            "label": "Example scope",
            "focal_plane": "ffp",
            "click": {"text": "0.1 mrad", "unit": "mrad"},
            "tracking_factor": 1.0
        }))?;
        let bullet = self.save_bullet(&json!({
            "label": "175 gr .308 example",
            "diameter": {"text": "0.308 in", "unit": "in"},
            "weight": {"text": "175 gr", "unit": "gr"},
            "length": {"text": "1.24 in", "unit": "in"},
            "drag_model": "G7",
            "bc": 0.243,
            "bc_reference": "ICAO",
            "source_note": "examples/308-g7.json in this repository. Not a manufacturer catalogue."
        }))?;
        let load = self.save_load(&json!({
            "label": "Example 800 m/s",
            "bullet_id": bullet["id"].as_str().unwrap_or(""),
            "mv": {"text": "800 mps", "unit": "mps"},
            "source_note": "examples/308-g7.json"
        }))?;
        let profile = self.save_profile(&json!({
            "label": "Example .308",
            "rifle_id": rifle["id"].as_str().unwrap_or(""),
            "scope_id": scope["id"].as_str().unwrap_or(""),
            "load_id": load["id"].as_str().unwrap_or(""),
            "zero_range": {"text": "100 m", "unit": "m"},
            "zero_offset": {"text": "0 cm", "unit": "cm"},
            "zero_temperature": {"text": "15 C", "unit": "C"},
            "zero_pressure": {"text": "1013.25 hPa", "unit": "hPa"},
            "zero_pressure_kind": "station",
            "zero_humidity": "0%",
            "zero_altitude": {"text": "0 m", "unit": "m"}
        }))?;
        Ok(profile["id"].as_str().unwrap_or("").to_string())
    }
}

pub(super) fn default_air() -> Value {
    json!({
        "temperature": {"text": "15 C", "unit": "C"},
        "pressure": {"text": "1013.25 hPa", "unit": "hPa"},
        "pressure_kind": "station",
        "humidity": "0%",
        "altitude": {"text": "0 m", "unit": "m"}
    })
}

pub(super) fn default_effects() -> Value {
    json!({
        "incline": true,
        "spin_drift": true,
        "coriolis": false,
        "cant": false,
        "aerodynamic_jump": false
    })
}
