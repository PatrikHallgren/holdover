use std::time::{SystemTime, UNIX_EPOCH};

use holdover_core::{format_number, format_quantity, parse_quantity, Dimension};
use serde_json::{json, Value};

use super::settings::{air_body, decorate_air, parse_air};
use super::UnitSet;

pub(super) fn quantity_text(si: f64, unit: &str) -> String {
    match format_quantity(si, unit) {
        Ok(number) => format!("{number} {unit}"),
        Err(_) => format!("{} {unit}", format_number(si)),
    }
}

pub(super) fn put_required(
    record: &mut Value,
    name: &str,
    qty: (f64, String),
) -> Result<(), String> {
    put_qty(record, name, Some(qty))
}

pub(super) fn put_qty(
    record: &mut Value,
    name: &str,
    qty: Option<(f64, String)>,
) -> Result<(), String> {
    let object = record.as_object_mut().ok_or("record")?;
    match qty {
        Some((si, text)) => {
            if matches!(name, "sight_height" | "barrel_length" | "length") {
                object.insert(format!("{name}_m"), json!(si));
            }
            object.insert(format!("{name}_si"), json!(si));
            object.insert(format!("{name}_text"), json!(text));
        }
        None => {
            object.insert(format!("{name}_si"), Value::Null);
            object.insert(format!("{name}_text"), json!(""));
        }
    }
    Ok(())
}

pub(super) fn decorate(value: &mut Value, units: &UnitSet) {
    copy_si(value, "mv_mps", "mv_si");
    copy_si(value, "click_rad", "click_si");
    copy_si(value, "zero_range_m", "zero_range_si");
    copy_si(value, "zero_offset_m", "zero_offset_si");
    copy_si(value, "diameter_m", "diameter_si");
    copy_si(value, "weight_kg", "weight_si");
    copy_si(value, "length_m", "length_si");
    copy_si(value, "barrel_length_m", "barrel_length_si");
    copy_si(value, "sight_height_m", "sight_height_si");
    let pairs = [
        ("sight_height", &units.small),
        ("barrel_length", &units.small),
        ("weight", &units.mass),
        ("diameter", &units.small),
        ("length", &units.small),
        ("mv", &units.velocity),
        ("mv_temperature", &units.temperature),
        ("sensitivity", &units.velocity),
        ("zero_range", &units.length),
        ("zero_offset", &units.small),
        ("zero_powder", &units.temperature),
        ("click", &units.angle),
        ("travel_up", &units.angle),
        ("travel_down", &units.angle),
        ("travel_left", &units.angle),
        ("travel_right", &units.angle),
        ("temperature", &units.temperature),
        ("pressure", &units.pressure),
        ("altitude", &units.length),
        ("charge", &units.mass),
        ("coal", &units.small),
    ];
    for (name, unit) in pairs {
        let si = value.get(format!("{name}_si")).and_then(|v| v.as_f64());
        if let Some(si) = si {
            value[format!("{name}_display")] = json!(shown(si, unit));
            value[format!("{name}_unit")] = json!(unit);
        }
    }
    decorate_air(value, units);
}

fn copy_si(value: &mut Value, from: &str, to: &str) {
    if value.get(to).and_then(|v| v.as_f64()).is_none() {
        if let Some(si) = value.get(from).and_then(|v| v.as_f64()) {
            value[to] = json!(si);
        }
    }
}

pub(crate) fn atmosphere_from_form(value: &Value) -> Result<holdover_core::Atmosphere, String> {
    let wrapped = json!({
        "zero_temperature": value.get("temperature").cloned().unwrap_or(Value::Null),
        "zero_pressure": value.get("pressure").cloned().unwrap_or(Value::Null),
        "zero_pressure_kind": value.get("pressure_kind").cloned().unwrap_or(json!("station")),
        "zero_humidity": value.get("humidity").cloned().unwrap_or(json!("0%")),
        "zero_altitude": value.get("altitude").cloned().unwrap_or(Value::Null),
    });
    let air = parse_air(&wrapped, "zero_")?;
    stored_atmosphere(&air_body(&air))
}

pub(crate) fn stored_atmosphere(value: &Value) -> Result<holdover_core::Atmosphere, String> {
    let kind = value
        .get("pressure_kind")
        .and_then(|v| v.as_str())
        .unwrap_or("station");
    Ok(holdover_core::Atmosphere {
        temperature_c: value
            .get("temperature_c")
            .and_then(|v| v.as_f64())
            .ok_or("temperature is missing")?,
        pressure_pa: value
            .get("pressure_pa")
            .and_then(|v| v.as_f64())
            .ok_or("pressure is missing")?,
        pressure_kind: if kind == "sea-level" {
            holdover_core::PressureKind::SeaLevel
        } else {
            holdover_core::PressureKind::Station
        },
        humidity: value
            .get("humidity")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        altitude_m: value
            .get("altitude_m")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
    })
}

pub(super) fn shown(si: f64, unit: &str) -> String {
    if unit == "%" {
        return format_number(si);
    }
    holdover_core::format_quantity(si, unit).unwrap_or_else(|_| format_number(si))
}

pub(super) fn required_text(body: &Value, key: &str) -> Result<String, String> {
    let text = text_or(body, key);
    if text.is_empty() {
        return Err(format!("{key} is required"));
    }
    Ok(text)
}

pub(crate) fn text_or(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

pub(super) fn text_any(body: &Value, key: &str) -> String {
    match body.get(key) {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Object(map)) => {
            let text = map
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let unit = map
                .get("unit")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if text.is_empty() {
                String::new()
            } else if unit.is_empty() || text_ends_with_unit(text) {
                text.to_string()
            } else {
                format!("{text} {unit}")
            }
        }
        _ => String::new(),
    }
}

fn text_ends_with_unit(text: &str) -> bool {
    text.chars()
        .last()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '%')
}

pub(super) fn text_field(body: &Value, key: &str) -> String {
    match body.get(key) {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Object(map)) => map
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

pub(super) fn hand(body: &Value) -> Result<String, String> {
    let hand = body
        .get("twist_hand")
        .and_then(|v| v.as_str())
        .unwrap_or("right");
    if matches!(hand, "right" | "left") {
        Ok(hand.into())
    } else {
        Err("twist hand must be right or left".into())
    }
}

pub(super) fn bool_or(body: &Value, key: &str, default: bool) -> bool {
    body.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub(super) fn required_qty(
    body: &Value,
    key: &str,
    dim: Dimension,
    fallback: &str,
) -> Result<(f64, String), String> {
    optional_qty(body, key, dim, fallback)?.ok_or_else(|| format!("{key} is required"))
}

pub(super) fn optional_qty(
    body: &Value,
    key: &str,
    dim: Dimension,
    fallback: &str,
) -> Result<Option<(f64, String)>, String> {
    let Some(value) = body.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let (text, unit) = match value {
        Value::String(text) => (text.clone(), fallback.to_string()),
        Value::Object(map) => (
            map.get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            map.get("unit")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback)
                .to_string(),
        ),
        _ => return Err(format!("{key} must be a quantity")),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    store_text(&text, dim, &unit)
        .map(Some)
        .map_err(|err| format!("{key}: {err}"))
}

fn store_text(text: &str, dim: Dimension, unit: &str) -> Result<(f64, String), String> {
    match parse_quantity(text, dim, None) {
        Ok(si) => Ok((si, text.trim().to_string())),
        Err(holdover_core::Error::Parse { reason, .. }) if reason.starts_with("a unit suffix") => {
            let si = parse_quantity(text, dim, Some(unit)).map_err(|err| err.to_string())?;
            Ok((si, format!("{} {unit}", text.trim())))
        }
        Err(err) => Err(err.to_string()),
    }
}

pub(super) fn parse_humidity(text: &str) -> Result<(f64, String), String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok((0.0, "0%".into()));
    }
    let percent = trimmed.ends_with('%');
    let number = trimmed.trim_end_matches('%').trim().replace(',', ".");
    let value: f64 = number
        .parse()
        .map_err(|_| "humidity must be a number".to_string())?;
    let fraction = if percent || value > 1.0 {
        value / 100.0
    } else {
        value
    };
    if !(0.0..=1.0).contains(&fraction) {
        return Err("humidity must be from 0 to 100%".into());
    }
    Ok((fraction, trimmed.to_string()))
}

pub fn now_iso() -> String {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = elapsed.as_secs();
    let millis = elapsed.subsec_millis();
    let (year, month, day) = civil_from_days(secs as i64 / 86_400);
    let tod = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}.{millis:03}Z",
        hh = tod / 3600,
        mm = (tod / 60) % 60,
        ss = tod % 60
    )
}

pub(super) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month as u32, day as u32)
}
