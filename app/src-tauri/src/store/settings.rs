use holdover_core::{card_page, default_card_page, format_number, parse_quantity, Dimension};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use super::quantity::{
    atmosphere_from_form, bool_or, now_iso, parse_humidity, quantity_text, required_qty, shown,
    text_any, text_or,
};
use super::schema::{default_air, default_effects};
use super::{Store, UnitSet, WeatherPlace};

impl Store {
    pub fn appearance(&self) -> Result<String, String> {
        self.conn
            .query_row("SELECT appearance FROM settings WHERE id = 1", [], |row| {
                row.get(0)
            })
            .map_err(|err| err.to_string())
    }

    pub fn units(&self) -> Result<UnitSet, String> {
        let (preset, raw): (String, String) = self
            .conn
            .query_row(
                "SELECT preset, units_json FROM settings WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|err| err.to_string())?;
        let custom: Value = serde_json::from_str(&raw).unwrap_or(json!({}));
        let mut units = UnitSet::resolved(&preset, &custom);
        if let Some(angular) = custom.get("angular").and_then(|v| v.as_str()) {
            if preset == "custom" || !angular.is_empty() {
                units.angular = angular.to_string();
            }
        }
        Ok(units)
    }

    pub fn set_preferences(&self, body: &Value) -> Result<(), String> {
        validate_settings(&self.conn, body)?;
        let current = self.settings_json()?;
        let current_preset = current
            .get("preset")
            .and_then(|v| v.as_str())
            .unwrap_or("metric");
        let preset_given = body.get("preset").and_then(|v| v.as_str());
        let preset = preset_given.unwrap_or(current_preset);
        let mut units = if preset == "custom" {
            let mut merged = current
                .get("units")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            if let Some(incoming) = body.get("units").and_then(|v| v.as_object()) {
                for (key, val) in incoming {
                    merged.insert(key.clone(), val.clone());
                }
            }
            UnitSet::resolved("custom", &Value::Object(merged))
        } else if preset_given.is_some() {
            UnitSet::resolved(preset, &json!({}))
        } else {
            self.units()?
        };
        if let Some(angular) = body.get("angular").and_then(|v| v.as_str()) {
            units.angular = angular.to_string();
        }
        let current_appearance = current
            .get("appearance")
            .and_then(|v| v.as_str())
            .unwrap_or("follow");
        let appearance = body
            .get("appearance")
            .and_then(|v| v.as_str())
            .unwrap_or(current_appearance);
        let large_text = bool_or(body, "large_text", bool_or(&current, "large_text", false));
        let reduced_motion = bool_or(
            body,
            "reduced_motion",
            bool_or(&current, "reduced_motion", false),
        );
        let card_pinned = bool_or(body, "card_pinned", bool_or(&current, "card_pinned", false));
        let paper = body.get("paper").and_then(|value| value.as_str());
        let range_step = body
            .get("range_step")
            .and_then(|value| value.as_str())
            .map(str::trim);
        let wind_step = body
            .get("wind_step")
            .and_then(|value| value.as_str())
            .map(str::trim);
        self.with_tx(|| {
            self.conn
                .execute(
                    "UPDATE settings SET preset = ?1, units_json = ?2, appearance = ?3, large_text = ?4,
                     reduced_motion = ?5, card_pinned = ?6, angular = ?7 WHERE id = 1",
                    params![
                        units.preset,
                        units.to_json().to_string(),
                        appearance,
                        large_text as i64,
                        reduced_motion as i64,
                        card_pinned as i64,
                        units.angular
                    ],
                )
                .map_err(|err| err.to_string())?;
            if let Some(paper) = paper {
                self.remember_paper(paper)?;
            }
            if let Some(step) = range_step {
                self.conn
                    .execute(
                        "UPDATE settings SET range_step = ?1 WHERE id = 1",
                        params![step],
                    )
                    .map_err(|err| err.to_string())?;
            }
            if let Some(step) = wind_step {
                self.conn
                    .execute(
                        "UPDATE settings SET wind_step = ?1 WHERE id = 1",
                        params![step],
                    )
                    .map_err(|err| err.to_string())?;
            }
            if body.get("weather_place").is_some()
                || body.get("weather_latitude").is_some()
                || body.get("weather_longitude").is_some()
                || body.get("weather_stale_minutes").is_some()
            {
                self.save_weather_place(body)?;
            }
            Ok(())
        })
    }

    pub fn save_weather_place(&self, body: &Value) -> Result<(), String> {
        if let Some(name) = body.get("weather_place").and_then(|v| v.as_str()) {
            self.meta_put("weather_place", name.trim())?;
        }
        if body.get("weather_latitude").is_some() {
            match parse_coord(&coord_text(body, "weather_latitude"), -90.0, 90.0) {
                Ok(Some(value)) => self.meta_put("weather_latitude", &value.to_string())?,
                Ok(None) => self.meta_del("weather_latitude")?,
                Err(_) => return Err("place-latitude".into()),
            }
        }
        if body.get("weather_longitude").is_some() {
            match parse_coord(&coord_text(body, "weather_longitude"), -180.0, 180.0) {
                Ok(Some(value)) => self.meta_put("weather_longitude", &value.to_string())?,
                Ok(None) => self.meta_del("weather_longitude")?,
                Err(_) => return Err("place-longitude".into()),
            }
        }
        if body.get("weather_stale_minutes").is_some() {
            let minutes = stale_minutes(body.get("weather_stale_minutes"))?;
            self.meta_put("weather_stale_minutes", &minutes.to_string())?;
        }
        Ok(())
    }

    pub fn weather_place(&self) -> Result<WeatherPlace, String> {
        let name = self.meta_get("weather_place")?.unwrap_or_default();
        let latitude = self
            .meta_get("weather_latitude")?
            .and_then(|text| text.parse().ok());
        let longitude = self
            .meta_get("weather_longitude")?
            .and_then(|text| text.parse().ok());
        let stale_minutes = self
            .meta_get("weather_stale_minutes")?
            .and_then(|text| text.parse().ok())
            .unwrap_or(60);
        Ok(WeatherPlace {
            name,
            latitude,
            longitude,
            stale_minutes,
        })
    }

    /// Remember the range-card paper size. Unknown ids are refused.
    pub fn remember_paper(&self, page_id: &str) -> Result<(), String> {
        if card_page(page_id).is_none() {
            return Err(format!("unknown card size {page_id}"));
        }
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES ('paper', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![page_id],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    /// Saved paper size, or Letter for a US locale or yard unit, otherwise A4.
    pub fn paper_id(&self) -> Result<String, String> {
        let saved: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'paper'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|err| err.to_string())?;
        if let Some(saved) = saved {
            if card_page(&saved).is_some() {
                return Ok(saved);
            }
        }
        let units = self.units()?;
        let locale = std::env::var("LC_PAPER")
            .or_else(|_| std::env::var("LC_ALL"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default();
        Ok(default_card_page(&units.length, &locale).to_string())
    }

    pub fn complete_onboarding(&self, body: &Value) -> Result<(), String> {
        self.with_tx(|| {
            self.set_preferences(body)?;
            if body
                .get("example")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                let id = self.seed_example()?;
                self.set_active(&id)?;
            }
            self.conn
                .execute("UPDATE settings SET onboarded = 1 WHERE id = 1", [])
                .map_err(|err| err.to_string())?;
            Ok(())
        })
    }

    pub fn set_active(&self, id: &str) -> Result<(), String> {
        if !id.is_empty() {
            self.require_live("profile", id)?;
        }
        self.conn
            .execute(
                "UPDATE settings SET active_profile_id = ?1 WHERE id = 1",
                params![id],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub fn remember_solve(&self, body: &Value) -> Result<(), String> {
        let angular = match body.get("angular") {
            Some(Value::Null) | None => Value::String("mrad".into()),
            Some(other) => other.clone(),
        };
        let range_step = {
            let step = text_any(body, "range_step");
            if step.is_empty() {
                "10 m".to_string()
            } else {
                step
            }
        };
        let wind_step = {
            let step = text_any(body, "wind_step");
            if step.is_empty() {
                "1 mps".to_string()
            } else {
                step
            }
        };
        let last_range = text_any(body, "range");
        let last_wind_speed = text_any(body, "wind_speed");
        let last_wind_direction = text_or(body, "wind_direction");
        let last_inclination = text_any(body, "inclination");
        let active_profile_id = text_or(body, "profile_id");
        let units = self.units()?;
        validate_settings(
            &self.conn,
            &json!({
                "units": units.to_json(),
                "angular": angular,
                "active_profile_id": active_profile_id,
                "range_step": range_step,
                "wind_step": wind_step,
                "last_range": last_range,
                "last_wind_speed": last_wind_speed,
                "last_wind_direction": last_wind_direction,
                "last_inclination": last_inclination,
            }),
        )?;
        let angular = angular.as_str().unwrap_or("mrad");
        let air = self.merged_air(body.get("current_air").unwrap_or(&default_air()))?;
        self.conn
            .execute(
                "UPDATE settings SET current_air_json = ?1, effects_json = ?2, last_range = ?3,
             last_wind_speed = ?4, last_wind_direction = ?5, last_inclination = ?6,
             angular = ?7, active_profile_id = ?8, range_step = ?9, wind_step = ?10 WHERE id = 1",
                params![
                    air.to_string(),
                    body.get("effects")
                        .cloned()
                        .unwrap_or(default_effects())
                        .to_string(),
                    last_range,
                    last_wind_speed,
                    last_wind_direction,
                    last_inclination,
                    angular,
                    active_profile_id,
                    range_step,
                    wind_step,
                ],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub(super) fn settings_json(&self) -> Result<Value, String> {
        let mut value = self.conn.query_row(
            "SELECT onboarded, preset, units_json, appearance, large_text, reduced_motion, card_pinned,
                    angular, active_profile_id, current_air_json, effects_json, range_step, wind_step,
                    last_range, last_wind_speed, last_wind_direction, last_inclination
             FROM settings WHERE id = 1",
            [],
            |row| {
                let units_json: String = row.get(2)?;
                let air: String = row.get(9)?;
                let effects: String = row.get(10)?;
                let units: Value = serde_json::from_str(&units_json).unwrap_or(json!({}));
                let mut units = units;
                if let Some(object) = units.as_object_mut() {
                    let angular: String = row.get(7)?;
                    object.insert("angular".into(), json!(angular));
                }
                Ok(json!({
                    "onboarded": row.get::<_, i64>(0)? == 1,
                    "preset": row.get::<_, String>(1)?,
                    "units": units,
                    "appearance": row.get::<_, String>(3)?,
                    "large_text": row.get::<_, i64>(4)? == 1,
                    "reduced_motion": row.get::<_, i64>(5)? == 1,
                    "card_pinned": row.get::<_, i64>(6)? == 1,
                    "angular": row.get::<_, String>(7)?,
                    "active_profile_id": row.get::<_, String>(8)?,
                    "current_air": serde_json::from_str::<Value>(&air).unwrap_or(default_air()),
                    "effects": serde_json::from_str::<Value>(&effects).unwrap_or(default_effects()),
                    "range_step": row.get::<_, String>(11)?,
                    "wind_step": row.get::<_, String>(12)?,
                    "last_range": row.get::<_, String>(13)?,
                    "last_wind_speed": row.get::<_, String>(14)?,
                    "last_wind_direction": row.get::<_, String>(15)?,
                    "last_inclination": row.get::<_, String>(16)?,
                }))
            },
        ).map_err(|err| err.to_string())?;
        let place = self.weather_place()?;
        if let Some(object) = value.as_object_mut() {
            object.insert("weather_place".into(), json!(place.name));
            object.insert(
                "weather_latitude".into(),
                match place.latitude {
                    Some(latitude) => json!(latitude),
                    None => Value::Null,
                },
            );
            object.insert(
                "weather_longitude".into(),
                match place.longitude {
                    Some(longitude) => json!(longitude),
                    None => Value::Null,
                },
            );
            object.insert("weather_stale_minutes".into(), json!(place.stale_minutes));
        }
        if let Some(fetched) = value
            .pointer("/current_air/provenance/fetched_at")
            .and_then(|item| item.as_str())
        {
            if let Ok((age, stale)) = crate::weather::weather_age(
                fetched,
                &now_iso(),
                place.stale_minutes.saturating_mul(60),
            ) {
                if let Some(object) = value.as_object_mut() {
                    object.insert("weather_age_secs".into(), json!(age));
                    object.insert("weather_stale".into(), json!(stale));
                }
            }
        }
        Ok(value)
    }

    pub(super) fn active_id(&self) -> Result<String, String> {
        self.conn
            .query_row(
                "SELECT active_profile_id FROM settings WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|err| err.to_string())
    }

    pub(super) fn flag(&self, _name: &str) -> Result<bool, String> {
        let onboarded: i64 = self
            .conn
            .query_row("SELECT onboarded FROM settings WHERE id = 1", [], |row| {
                row.get(0)
            })
            .map_err(|err| err.to_string())?;
        Ok(onboarded == 1)
    }

    pub fn apply_weather(&self, body: &Value) -> Result<(), String> {
        if bool_or(body, "accept_wind", false) {
            let speed = body
                .get("wind_speed_mps")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .ok_or("wind")?;
            let units = self.units()?;
            let text = quantity_text(speed, &units.velocity);
            self.conn
                .execute(
                    "UPDATE settings SET last_wind_speed = ?1 WHERE id = 1",
                    params![text],
                )
                .map_err(|err| err.to_string())?;
            let mut air = self.current_air_raw()?;
            if let Some(provenance) = air.get_mut("provenance").and_then(|v| v.as_object_mut()) {
                provenance.insert("wind_accepted".into(), json!(true));
                provenance.insert("wind_speed_mps".into(), json!(speed));
            }
            self.write_current_air(&air)?;
            return Ok(());
        }
        let temperature_c = body
            .get("temperature_c")
            .and_then(|v| v.as_f64())
            .ok_or("temperature")?;
        let humidity = body
            .get("humidity")
            .and_then(|v| v.as_f64())
            .ok_or("humidity")?;
        let elevation_m = body
            .get("elevation_m")
            .and_then(|v| v.as_f64())
            .ok_or("elevation")?;
        let surface = body
            .get("surface_pressure_pa")
            .and_then(|v| v.as_f64())
            .ok_or("surface_pressure")?;
        let sea = body
            .get("sea_level_pressure_pa")
            .and_then(|v| v.as_f64())
            .ok_or("pressure_msl")?;
        let use_sea = body.get("pressure_used").and_then(|v| v.as_str()) == Some("sea-level");
        let units = self.units()?;
        let pressure_pa = if use_sea { sea } else { surface };
        let kind = if use_sea { "sea-level" } else { "station" };
        let field = if use_sea {
            "pressure_msl"
        } else {
            "surface_pressure"
        };
        let humidity_text = format!("{}%", format_number(humidity * 100.0));
        let air = json!({
            "temperature": {"text": quantity_text(temperature_c, &units.temperature), "unit": units.temperature},
            "pressure": {"text": quantity_text(pressure_pa, &units.pressure), "unit": units.pressure},
            "pressure_kind": kind,
            "humidity": humidity_text,
            "altitude": {"text": quantity_text(elevation_m, &units.length), "unit": units.length},
            "provenance": {
                "source": "fetched",
                "provider": "open-meteo",
                "fetched_at": text_or(body, "fetched_at"),
                "valid_time": text_or(body, "valid_time"),
                "pressure_used": kind,
                "pressure_field": field,
                "surface_pressure_pa": surface,
                "sea_level_pressure_pa": sea,
                "elevation_m": elevation_m,
                "grid_latitude": body.get("grid_latitude").cloned().unwrap_or(Value::Null),
                "grid_longitude": body.get("grid_longitude").cloned().unwrap_or(Value::Null),
                "place_name": text_or(body, "place_name"),
                "wind_speed_mps": body.get("wind_speed_mps").cloned().unwrap_or(Value::Null),
                "wind_from_deg": body.get("wind_from_deg").cloned().unwrap_or(Value::Null),
                "wind_gust_mps": body.get("wind_gust_mps").cloned().unwrap_or(Value::Null),
                "wind_accepted": false
            }
        });
        atmosphere_from_form(&air)?;
        self.write_current_air(&air)?;
        Ok(())
    }

    fn merged_air(&self, incoming: &Value) -> Result<Value, String> {
        let mut air = incoming.clone();
        if air.get("provenance").is_some() {
            return Ok(air);
        }
        let previous = self.current_air_raw().unwrap_or_else(|_| default_air());
        if same_air(&previous, &air) {
            if let Some(provenance) = previous.get("provenance") {
                air["provenance"] = provenance.clone();
            }
        } else {
            air["provenance"] = json!({ "source": "manual" });
        }
        Ok(air)
    }

    pub(crate) fn current_air_raw(&self) -> Result<Value, String> {
        let raw: String = self
            .conn
            .query_row(
                "SELECT current_air_json FROM settings WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|err| err.to_string())?;
        serde_json::from_str(&raw).map_err(|err| err.to_string())
    }

    fn write_current_air(&self, air: &Value) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE settings SET current_air_json = ?1 WHERE id = 1",
                params![air.to_string()],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }
}

pub(super) struct ParsedAir {
    temperature_c: f64,
    temperature_text: String,
    pressure_pa: f64,
    pressure_text: String,
    pressure_kind: String,
    humidity: f64,
    humidity_text: String,
    altitude_m: f64,
    altitude_text: String,
}

pub(super) fn air_body(air: &ParsedAir) -> Value {
    json!({
        "temperature_c": air.temperature_c,
        "temperature_text": air.temperature_text,
        "pressure_pa": air.pressure_pa,
        "pressure_text": air.pressure_text,
        "pressure_kind": air.pressure_kind,
        "humidity": air.humidity,
        "humidity_text": air.humidity_text,
        "altitude_m": air.altitude_m,
        "altitude_text": air.altitude_text,
        "source": "manual",
    })
}

pub(super) fn parse_air(body: &Value, prefix: &str) -> Result<ParsedAir, String> {
    let (temperature_c, temperature_text) = required_qty(
        body,
        &format!("{prefix}temperature"),
        Dimension::Temperature,
        "C",
    )?;
    let (pressure_pa, pressure_text) = required_qty(
        body,
        &format!("{prefix}pressure"),
        Dimension::Pressure,
        "hPa",
    )?;
    let (altitude_m, altitude_text) =
        required_qty(body, &format!("{prefix}altitude"), Dimension::Length, "m")?;
    let kind = body
        .get(format!("{prefix}pressure_kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("station");
    if !matches!(kind, "station" | "sea-level") {
        return Err("pressure kind must be station or sea-level".into());
    }
    let humidity_text = body
        .get(format!("{prefix}humidity"))
        .and_then(|v| v.as_str())
        .unwrap_or("0%")
        .to_string();
    let (humidity, humidity_text) = parse_humidity(&humidity_text)?;
    Ok(ParsedAir {
        temperature_c,
        temperature_text,
        pressure_pa,
        pressure_text,
        pressure_kind: kind.into(),
        humidity,
        humidity_text,
        altitude_m,
        altitude_text,
    })
}

fn same_air(left: &Value, right: &Value) -> bool {
    let Ok(before) = atmosphere_from_form(left) else {
        return false;
    };
    let Ok(after) = atmosphere_from_form(right) else {
        return false;
    };
    (before.temperature_c - after.temperature_c).abs() < 0.05
        && (before.pressure_pa - after.pressure_pa).abs() < 50.0
        && (before.altitude_m - after.altitude_m).abs() < 0.5
        && (before.humidity - after.humidity).abs() < 0.005
        && before.pressure_kind == after.pressure_kind
}

fn coord_text(body: &Value, key: &str) -> String {
    match body.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn parse_coord(text: &str, min: f64, max: f64) -> Result<Option<f64>, ()> {
    let trimmed = text.trim().replace(',', ".");
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: f64 = trimmed.parse().map_err(|_| ())?;
    if !value.is_finite() || !(min..=max).contains(&value) {
        return Err(());
    }
    Ok(Some(value))
}

fn stale_minutes(value: Option<&Value>) -> Result<u64, String> {
    let Some(value) = value else {
        return Ok(60);
    };
    let minutes = match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().map(|v| v as u64)),
        Value::String(text) => text
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .map(|v| v as u64),
        _ => None,
    };
    match minutes {
        Some(minutes) if (1..=7 * 24 * 60).contains(&minutes) => Ok(minutes),
        _ => Err("place-stale".into()),
    }
}

pub(super) fn decorate_settings(value: &mut Value, units: &UnitSet) {
    decorate_text_setting(value, "last_range", Dimension::Length, &units.length);
    decorate_text_setting(
        value,
        "last_wind_speed",
        Dimension::Velocity,
        &units.velocity,
    );
    decorate_text_setting(value, "last_inclination", Dimension::Angle, "deg");
    if let Some(air) = value.get_mut("current_air") {
        decorate_form_quantity(
            air,
            "temperature",
            Dimension::Temperature,
            &units.temperature,
        );
        decorate_form_quantity(air, "pressure", Dimension::Pressure, &units.pressure);
        decorate_form_quantity(air, "altitude", Dimension::Length, &units.length);
    }
}

fn decorate_text_setting(value: &mut Value, key: &str, dim: Dimension, unit: &str) {
    let Some(text) = value.get(key).and_then(|v| v.as_str()).map(str::to_string) else {
        return;
    };
    if let Ok(si) = parse_quantity(&text, dim, Some(unit)) {
        value[format!("{key}_si")] = json!(si);
        value[format!("{key}_display")] = json!(shown(si, unit));
        value[format!("{key}_unit")] = json!(unit);
    }
}

fn decorate_form_quantity(air: &mut Value, key: &str, dim: Dimension, unit: &str) {
    let Some(node) = air.get_mut(key) else {
        return;
    };
    let (text, fallback) = match &node {
        Value::String(text) => (text.clone(), unit.to_string()),
        Value::Object(map) => (
            map.get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            map.get("unit")
                .and_then(|v| v.as_str())
                .unwrap_or(unit)
                .to_string(),
        ),
        _ => return,
    };
    if text.trim().is_empty() {
        return;
    }
    let Ok(si) = parse_quantity(&text, dim, Some(&fallback)) else {
        return;
    };
    let display = shown(si, unit);
    match node {
        Value::Object(map) => {
            map.insert("si".into(), json!(si));
            map.insert("display".into(), json!(display));
            map.insert("display_unit".into(), json!(unit));
        }
        other => {
            *other = json!({
                "text": text,
                "unit": fallback,
                "si": si,
                "display": display,
                "display_unit": unit,
            });
        }
    }
}

pub(super) fn decorate_air(value: &mut Value, units: &UnitSet) {
    if let Some(si) = value.get("temperature_c").and_then(|v| v.as_f64()) {
        value["temperature_display"] = json!(shown(si, &units.temperature));
        value["temperature_unit"] = json!(units.temperature);
    }
    if let Some(si) = value.get("pressure_pa").and_then(|v| v.as_f64()) {
        value["pressure_display"] = json!(shown(si, &units.pressure));
        value["pressure_unit"] = json!(units.pressure);
    }
    if let Some(si) = value.get("altitude_m").and_then(|v| v.as_f64()) {
        value["altitude_display"] = json!(shown(si, &units.length));
        value["altitude_unit"] = json!(units.length);
    }
    if let Some(humidity) = value.get("humidity").and_then(|v| v.as_f64()) {
        value["humidity_display"] = json!(shown(humidity * 100.0, "%"));
    }
}

pub(super) fn validate_settings(
    conn: &rusqlite::Connection,
    settings: &Value,
) -> Result<(), String> {
    if !settings.is_object() {
        return Err("settings must be an object".into());
    }
    if let Some(value) = settings.get("preset").filter(|v| !v.is_null()) {
        let preset = value
            .as_str()
            .ok_or("preset must be metric, us, or custom")?;
        if !matches!(preset, "metric" | "us" | "custom") {
            return Err("preset must be metric, us, or custom".into());
        }
    }
    if let Some(value) = settings.get("appearance").filter(|v| !v.is_null()) {
        let appearance = value
            .as_str()
            .ok_or("appearance must be follow, light, or dark")?;
        if !matches!(appearance, "follow" | "light" | "dark") {
            return Err("appearance must be follow, light, or dark".into());
        }
    }
    if let Some(value) = settings.get("angular").filter(|v| !v.is_null()) {
        let angular = value.as_str().ok_or("unknown angular unit")?;
        if !is_valid_angular(angular) {
            return Err(format!("unknown angular unit {angular}"));
        }
    }
    if let Some(value) = settings.get("units").filter(|v| !v.is_null()) {
        let map = value.as_object().ok_or("units must be an object")?;
        for (key, unit_val) in map {
            let Some(unit) = unit_val.as_str() else {
                return Err(format!("invalid unit for {key}"));
            };
            let ok = match key.as_str() {
                "length" | "small" => is_valid_length_unit(unit),
                "mass" => is_valid_mass_unit(unit),
                "velocity" => is_valid_velocity_unit(unit),
                "temperature" => is_valid_temperature_unit(unit),
                "pressure" => is_valid_pressure_unit(unit),
                "angle" => is_valid_angle_unit(unit),
                "energy" => is_valid_energy_unit(unit),
                "angular" => is_valid_angular(unit),
                _ => true,
            };
            if !ok {
                return Err(format!("unknown {key} unit {unit}"));
            }
        }
    }
    if let Some(value) = settings.get("paper").filter(|v| !v.is_null()) {
        let paper = value.as_str().ok_or("unknown card size")?;
        if card_page(paper).is_none() {
            return Err(format!("unknown card size {paper}"));
        }
    }
    if let Some(value) = settings.get("weather_latitude").filter(|v| !v.is_null()) {
        if !matches!(value, Value::String(_) | Value::Number(_))
            || parse_coord(&coord_text(settings, "weather_latitude"), -90.0, 90.0).is_err()
        {
            return Err("place-latitude".into());
        }
    }
    if let Some(value) = settings.get("weather_longitude").filter(|v| !v.is_null()) {
        if !matches!(value, Value::String(_) | Value::Number(_))
            || parse_coord(&coord_text(settings, "weather_longitude"), -180.0, 180.0).is_err()
        {
            return Err("place-longitude".into());
        }
    }
    if let Some(value) = settings
        .get("weather_stale_minutes")
        .filter(|v| !v.is_null())
    {
        let _ = stale_minutes(Some(value))?;
    }
    let preset_hint = settings
        .get("preset")
        .and_then(|v| v.as_str())
        .unwrap_or("metric");
    let length_unit = settings
        .pointer("/units/length")
        .and_then(|v| v.as_str())
        .unwrap_or(if preset_hint == "us" { "yd" } else { "m" });
    let velocity_unit = settings
        .pointer("/units/velocity")
        .and_then(|v| v.as_str())
        .unwrap_or(if preset_hint == "us" { "mph" } else { "mps" });
    if let Some(value) = settings.get("range_step").filter(|v| !v.is_null()) {
        let step = value.as_str().ok_or("range step must be a string")?.trim();
        if step.is_empty() {
            return Err("range step is empty".into());
        }
        let parsed = parse_quantity(step, Dimension::Length, Some(length_unit))
            .map_err(|err| format!("range_step: {err}"))?;
        if !parsed.is_finite() || parsed <= 0.0 {
            return Err("range step must be positive".into());
        }
    }
    if let Some(value) = settings.get("wind_step").filter(|v| !v.is_null()) {
        let step = value.as_str().ok_or("wind step must be a string")?.trim();
        if step.is_empty() {
            return Err("wind step is empty".into());
        }
        let parsed = parse_quantity(step, Dimension::Velocity, Some(velocity_unit))
            .map_err(|err| format!("wind_step: {err}"))?;
        if !parsed.is_finite() || parsed <= 0.0 {
            return Err("wind step must be positive".into());
        }
    }
    if let Some(value) = settings.get("last_range").filter(|v| !v.is_null()) {
        let text = value.as_str().ok_or("last_range must be a string")?.trim();
        if !text.is_empty() {
            let parsed = parse_quantity(text, Dimension::Length, Some(length_unit))
                .map_err(|err| format!("last_range: {err}"))?;
            if !parsed.is_finite() || parsed <= 0.0 {
                return Err("last_range must be positive".into());
            }
        }
    }
    if let Some(value) = settings.get("last_wind_speed").filter(|v| !v.is_null()) {
        let text = value
            .as_str()
            .ok_or("last_wind_speed must be a string")?
            .trim();
        if !text.is_empty() {
            let parsed = parse_quantity(text, Dimension::Velocity, Some(velocity_unit))
                .map_err(|err| format!("last_wind_speed: {err}"))?;
            if !parsed.is_finite() || parsed < 0.0 {
                return Err("last_wind_speed must not be negative".into());
            }
        }
    }
    if let Some(value) = settings.get("last_wind_direction").filter(|v| !v.is_null()) {
        let text = value
            .as_str()
            .ok_or("last_wind_direction must be a string")?
            .trim();
        if !text.is_empty() {
            let parsed = holdover_core::parse_wind_direction(text)
                .map_err(|err| format!("last_wind_direction: {err}"))?;
            if !parsed.is_finite() {
                return Err("last_wind_direction is invalid".into());
            }
        }
    }
    if let Some(value) = settings.get("last_inclination").filter(|v| !v.is_null()) {
        let text = value
            .as_str()
            .ok_or("last_inclination must be a string")?
            .trim();
        if !text.is_empty() {
            let parsed = parse_quantity(text, Dimension::Angle, Some("deg"))
                .map_err(|err| format!("last_inclination: {err}"))?;
            if !parsed.is_finite() {
                return Err("last_inclination is invalid".into());
            }
        }
    }
    if let Some(value) = settings.get("active_profile_id").filter(|v| !v.is_null()) {
        let id = value.as_str().ok_or("active_profile_id must be a string")?;
        if !id.is_empty() {
            let found: Option<String> = conn
                .query_row(
                    "SELECT id FROM records WHERE id = ?1 AND kind = 'profile' AND deleted_at IS NULL",
                    params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| err.to_string())?;
            if found.is_none() {
                return Err(format!("profile {id} was not found"));
            }
        }
    }
    Ok(())
}

fn is_valid_angular(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "mrad" | "moa" | "iphy" | "cm@100m" | "cm/100m" | "clicks"
    )
}

fn is_valid_length_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "m" | "yd" | "ft" | "cm" | "mm" | "in"
    )
}

fn is_valid_mass_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "g" | "gr" | "kg" | "lb" | "oz"
    )
}

fn is_valid_velocity_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "mps" | "m/s" | "fps" | "ft/s" | "mph" | "km/h" | "kph" | "kn" | "kt"
    )
}

fn is_valid_temperature_unit(unit: &str) -> bool {
    matches!(unit.to_ascii_lowercase().as_str(), "c" | "f" | "k")
}

fn is_valid_pressure_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "hpa" | "mbar" | "mb" | "inhg" | "mmhg" | "psi" | "pa" | "bar"
    )
}

fn is_valid_angle_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "mrad" | "mil" | "moa" | "iphy" | "cm@100m" | "cm/100m" | "deg" | "rad"
    )
}

fn is_valid_energy_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "j" | "ftlb" | "ft-lbf" | "ftlbf"
    )
}

pub(super) fn apply_weather_meta(
    tx: &rusqlite::Transaction<'_>,
    settings: &Value,
) -> Result<(), String> {
    if let Some(name) = settings.get("weather_place").and_then(|v| v.as_str()) {
        meta_put_tx(tx, "weather_place", name)?;
    }
    if settings.get("weather_latitude").is_some() {
        match parse_coord(&coord_text(settings, "weather_latitude"), -90.0, 90.0) {
            Ok(Some(value)) => meta_put_tx(tx, "weather_latitude", &value.to_string())?,
            Ok(None) => meta_del_tx(tx, "weather_latitude")?,
            Err(_) => return Err("place-latitude".into()),
        }
    }
    if settings.get("weather_longitude").is_some() {
        match parse_coord(&coord_text(settings, "weather_longitude"), -180.0, 180.0) {
            Ok(Some(value)) => meta_put_tx(tx, "weather_longitude", &value.to_string())?,
            Ok(None) => meta_del_tx(tx, "weather_longitude")?,
            Err(_) => return Err("place-longitude".into()),
        }
    }
    if settings
        .get("weather_stale_minutes")
        .is_some_and(|v| !v.is_null())
    {
        let minutes = stale_minutes(settings.get("weather_stale_minutes"))?;
        meta_put_tx(tx, "weather_stale_minutes", &minutes.to_string())?;
    }
    Ok(())
}

fn meta_put_tx(tx: &rusqlite::Transaction<'_>, key: &str, value: &str) -> Result<(), String> {
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}

fn meta_del_tx(tx: &rusqlite::Transaction<'_>, key: &str) -> Result<(), String> {
    tx.execute("DELETE FROM meta WHERE key = ?1", params![key])
        .map_err(|err| err.to_string())?;
    Ok(())
}

pub(super) fn apply_settings(
    tx: &rusqlite::Transaction<'_>,
    settings: &Value,
) -> Result<(), String> {
    tx.execute(
        "UPDATE settings SET preset = ?1, units_json = ?2, appearance = ?3, large_text = ?4,
         reduced_motion = ?5, card_pinned = ?6, angular = ?7, active_profile_id = ?8,
         current_air_json = ?9, effects_json = ?10, range_step = ?11, wind_step = ?12,
         last_range = ?13, last_wind_speed = ?14, last_wind_direction = ?15, last_inclination = ?16,
         onboarded = 1 WHERE id = 1",
        params![
            settings
                .get("preset")
                .and_then(|v| v.as_str())
                .unwrap_or("metric"),
            settings
                .get("units")
                .cloned()
                .unwrap_or(UnitSet::metric().to_json())
                .to_string(),
            settings
                .get("appearance")
                .and_then(|v| v.as_str())
                .unwrap_or("follow"),
            bool_or(settings, "large_text", false) as i64,
            bool_or(settings, "reduced_motion", false) as i64,
            bool_or(settings, "card_pinned", false) as i64,
            settings
                .get("angular")
                .and_then(|v| v.as_str())
                .unwrap_or("mrad"),
            settings
                .get("active_profile_id")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            settings
                .get("current_air")
                .cloned()
                .unwrap_or(default_air())
                .to_string(),
            settings
                .get("effects")
                .cloned()
                .unwrap_or(default_effects())
                .to_string(),
            settings
                .get("range_step")
                .and_then(|v| v.as_str())
                .unwrap_or("10 m"),
            settings
                .get("wind_step")
                .and_then(|v| v.as_str())
                .unwrap_or("1 mps"),
            settings
                .get("last_range")
                .and_then(|v| v.as_str())
                .unwrap_or("300 m"),
            settings
                .get("last_wind_speed")
                .and_then(|v| v.as_str())
                .unwrap_or("0 mps"),
            settings
                .get("last_wind_direction")
                .and_then(|v| v.as_str())
                .unwrap_or("12oc"),
            settings
                .get("last_inclination")
                .and_then(|v| v.as_str())
                .unwrap_or("0 deg")
        ],
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}
