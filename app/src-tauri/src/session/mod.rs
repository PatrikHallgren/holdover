//! Turn a stored profile and the current form into a solver shot.
//!
//! The zero atmosphere comes from the profile. Current air is whatever the
//! Solve screen sent. They are not the same record.

mod card;
mod chart;
mod pbr;
mod reticle;
mod shot;
mod truing;

#[cfg(test)]
mod tests;

pub use card::{card_pdf_bytes, range_card};
pub use chart::{chart, impact};
pub use pbr::{apply_zero, point_blank};
pub use reticle::{reticle_scene, target_pdf_bytes};
pub use shot::{compare, solve};
pub use truing::{chrono_session, recoil_calc, truing};

use holdover_core::{
    convert_from_si, format_number, parse_quantity, Atmosphere, Dimension, Warning,
};
use serde_json::{json, Value};

pub(super) fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub(super) fn qty_line(value: &Value, name: &str, unit: &str) -> String {
    if name == "click" {
        if let Some(text) = value.get("click_text").and_then(|v| v.as_str()) {
            let text = text.trim();
            if !text.is_empty() {
                return pretty_phrase(text);
            }
        }
    }
    let si = value
        .get(format!("{name}_si"))
        .and_then(|v| v.as_f64())
        .or_else(|| value.get(format!("{name}_m")).and_then(|v| v.as_f64()))
        .or_else(|| value.get(format!("{name}_mps")).and_then(|v| v.as_f64()))
        .or_else(|| value.get(format!("{name}_kg")).and_then(|v| v.as_f64()))
        .or_else(|| {
            value
                .get("click_rad")
                .filter(|_| name == "click")
                .and_then(|v| v.as_f64())
        });
    if let Some(si) = si {
        let label = pretty_unit(unit);
        if mass_unit(unit) {
            return format!("{:.2} {label}", shown_value(si, unit));
        }
        return format!("{} {label}", shown(si, unit));
    }
    value
        .get(format!("{name}_text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub(super) fn hold_scale(angular: &str) -> (String, String, bool) {
    match angular.to_ascii_lowercase().as_str() {
        "moa" => ("MOA".into(), "MOA".into(), false),
        "iphy" => ("IPHY".into(), "IPHY".into(), false),
        "cm@100m" | "cm/100m" => ("cm@100m".into(), "cm/100 m".into(), false),
        "clicks" => ("mrad".into(), "mrad".into(), true),
        _ => ("mrad".into(), "mrad".into(), false),
    }
}

pub(super) fn shown_value(si: f64, unit: &str) -> f64 {
    convert_from_si(si, unit).unwrap_or(si)
}

pub(super) fn qty(body: &Value, key: &str, dim: Dimension, fallback: &str) -> Result<f64, String> {
    let value = body.get(key).ok_or_else(|| format!("{key} is required"))?;
    let (text, unit) = match value {
        Value::String(text) => (text.as_str(), fallback),
        Value::Object(map) => (
            map.get("text").and_then(|v| v.as_str()).unwrap_or(""),
            map.get("unit").and_then(|v| v.as_str()).unwrap_or(fallback),
        ),
        Value::Number(number) => {
            return number
                .as_f64()
                .ok_or_else(|| format!("{key} is not a number"))
        }
        _ => return Err(format!("{key} is required")),
    };
    if text.trim().is_empty() {
        return Err(format!("{key} is required"));
    }
    parse_quantity(text, dim, Some(unit)).map_err(|err| format!("{key}: {err}"))
}

pub(super) fn field_text(body: &Value, key: &str) -> String {
    match body.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(map)) => map
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

pub(super) fn hold_json(hold: &holdover_core::AngularHold, angular: &str) -> Value {
    let magnitude = match angular.to_ascii_lowercase().as_str() {
        "moa" => format!("{} MOA", format_number(hold.moa.abs())),
        "iphy" => format!("{} IPHY", format_number(hold.iphy.abs())),
        "cm@100m" | "cm/100m" => format!("{} cm/100 m", format_number(hold.cm_per_100m.abs())),
        "clicks" => match hold.clicks {
            Some(clicks) => format!("{clicks}"),
            None => "—".into(),
        },
        _ => format!("{} mrad", format_number(hold.mrad.abs())),
    };
    json!({
        "direction": direction_name(hold.direction),
        "mrad": hold.mrad,
        "moa": hold.moa,
        "iphy": hold.iphy,
        "cm_per_100m": hold.cm_per_100m,
        "clicks": hold.clicks,
        "residual_mrad": hold.residual_mrad,
        "primary": magnitude,
    })
}

pub(super) fn direction_name(direction: holdover_core::Direction) -> &'static str {
    match direction {
        holdover_core::Direction::Up => "UP",
        holdover_core::Direction::Down => "DOWN",
        holdover_core::Direction::Left => "LEFT",
        holdover_core::Direction::Right => "RIGHT",
        holdover_core::Direction::None => "—",
    }
}

pub(super) fn warning_text(warning: &Warning) -> String {
    match warning {
        Warning::DragClamped => "Drag was clamped to the end of the table.".into(),
        Warning::DefaultZeroAtmosphere => {
            "This zero has no atmosphere of its own, so ICAO was used.".into()
        }
        Warning::PressureKindSuspicious => {
            "This looks like sea-level pressure entered as station pressure above 500 m.".into()
        }
        Warning::AerodynamicJumpNotApplied => {
            "Aerodynamic jump was requested and not applied.".into()
        }
        Warning::SpinDriftMissingLength => "Spin drift needs a bullet length.".into(),
        Warning::ExceedsTravel { axis } => {
            format!("The {axis} hold is past the scope travel entered for this scope.")
        }
    }
}

pub(super) fn atmospheres_differ(zero: &Atmosphere, current: &Atmosphere) -> bool {
    (zero.temperature_c - current.temperature_c).abs() > 0.05
        || (zero.pressure_pa - current.pressure_pa).abs() > 1.0
        || zero.pressure_kind != current.pressure_kind
        || (zero.humidity - current.humidity).abs() > 0.001
        || (zero.altitude_m - current.altitude_m).abs() > 0.5
}

pub(super) fn pressure_kind_label(kind: holdover_core::PressureKind) -> &'static str {
    match kind {
        holdover_core::PressureKind::Station => "station",
        holdover_core::PressureKind::SeaLevel => "sea level",
    }
}

pub(super) fn shown(si: f64, unit: &str) -> String {
    holdover_core::format_quantity(si, unit).unwrap_or_else(|_| format_number(si))
}

pub(super) fn pretty_unit(unit: &str) -> String {
    match unit {
        "mps" => "m/s".into(),
        "C" => "°C".into(),
        "F" => "°F".into(),
        other => other.to_string(),
    }
}

pub(super) fn mass_unit(unit: &str) -> bool {
    matches!(unit, "g" | "gr" | "kg" | "lb" | "oz")
}

pub(super) fn pretty_phrase(text: &str) -> String {
    text.split_whitespace()
        .map(pretty_token)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn pretty_token(word: &str) -> String {
    let end = word.trim_end_matches([',', ';', '.']);
    let punct = &word[end.len()..];
    let body = match end {
        "mps" => "m/s",
        "C" => "°C",
        "F" => "°F",
        "ffp" => "FFP",
        "sfp" => "SFP",
        other => other,
    };
    format!("{body}{punct}")
}

pub(super) fn edition_label(body: &Value) -> String {
    if let Some(text) = body
        .get("edition_date")
        .and_then(|v| v.as_str())
        .map(str::trim)
    {
        if !text.is_empty() && text.len() <= 40 && !text.chars().any(|ch| ch == '\n' || ch == '\r')
        {
            return text.to_string();
        }
    }
    crate::store::now_iso().chars().take(10).collect()
}

pub(super) fn card_number(hold: &Value, angular: &str) -> String {
    let key = match angular.to_ascii_lowercase().as_str() {
        "moa" => "moa",
        "iphy" => "iphy",
        "cm@100m" | "cm/100m" => "cm_per_100m",
        "clicks" => "clicks",
        _ => "mrad",
    };
    if key == "clicks" {
        return hold
            .get("clicks")
            .and_then(|value| value.as_i64())
            .map(|count| count.abs().to_string())
            .unwrap_or_else(|| "—".into());
    }
    let digits = if key == "cm_per_100m" { 1 } else { 2 };
    match hold.get(key).and_then(|value| value.as_f64()) {
        Some(number) => format!("{:.*}", digits, number.abs()),
        None => "—".into(),
    }
}
