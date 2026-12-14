use holdover_core::{chart_axis, pbr, pbr_fixed, Dimension};
use serde_json::{json, Value};

use crate::store::Store;

use super::chart::{axis_json, sample_extent};
use super::shot::build_shot;
use super::{qty, shown, shown_value};

pub fn point_blank(store: &Store, body: &Value) -> Result<Value, String> {
    let (shot, meta) = build_shot(store, body)?;
    let diameter = qty(body, "zone", Dimension::Length, "m")?;
    let mode = body
        .get("mode")
        .and_then(|value| value.as_str())
        .unwrap_or("optimal");
    let mut shot = shot;
    if mode == "fixed" && body.get("zero").is_some() {
        shot.zero_range_m = Some(qty(body, "zero", Dimension::Length, "m")?);
        shot.bore_angle_rad = None;
    }
    let solved = if mode == "fixed" {
        pbr_fixed(&shot, diameter).map_err(|err| err.to_string())?
    } else {
        pbr(&shot, diameter).map_err(|err| err.to_string())?
    };
    let units = store.units()?;
    let samples: Vec<Value> = solved
        .samples
        .iter()
        .map(|sample| {
            json!({
                "range_m": sample.range_m,
                "path_m": sample.path_m,
                "range": shown_value(sample.range_m, &units.length),
                "path": shown_value(sample.path_m, &units.small),
            })
        })
        .collect();
    let (range_lo, range_hi) = sample_extent(&samples, "range");
    let (path_lo, path_hi) = sample_extent(&samples, "path");
    let radius_display = shown_value(solved.radius_m, &units.small);
    let y_lo = path_lo.min(-radius_display);
    let y_hi = path_hi.max(radius_display);
    let optional_display = |value: Option<f64>| {
        value
            .map(|metres| shown(metres, &units.length))
            .unwrap_or_else(|| "—".into())
    };
    Ok(json!({
        "profile_id": meta.profile_id,
        "profile_label": meta.profile_label,
        "mode": if mode == "fixed" { "fixed" } else { "optimal" },
        "radius_m": solved.radius_m,
        "near_m": solved.near_m,
        "far_m": solved.far_m,
        "optimal_zero_m": solved.optimal_zero_m,
        "near_zero_m": solved.near_zero_m,
        "far_zero_m": solved.far_zero_m,
        "starts_inside": solved.starts_inside,
        "exits_above": solved.exits_above,
        "ordinate_m": solved.ordinate_m,
        "ordinate_range_m": solved.ordinate_range_m,
        "near_display": shown(solved.near_m, &units.length),
        "far_display": shown(solved.far_m, &units.length),
        "zero_display": shown(solved.optimal_zero_m, &units.length),
        "near_zero_display": optional_display(solved.near_zero_m),
        "far_zero_display": optional_display(solved.far_zero_m),
        "ordinate_display": shown(solved.ordinate_m, &units.small),
        "ordinate_range_display": shown(solved.ordinate_range_m, &units.length),
        "radius_display": radius_display,
        "x": axis_json(&chart_axis(range_lo, range_hi, 6, true), &units.length),
        "y": axis_json(&chart_axis(y_lo, y_hi, 5, true), &units.small),
        "length_unit": units.length,
        "small_unit": units.small,
        "zone_m": diameter,
        "samples": samples,
    }))
}

pub fn apply_zero(store: &Store, body: &Value) -> Result<Value, String> {
    let (shot, meta) = build_shot(store, body)?;
    let diameter = qty(body, "zone", Dimension::Length, "m")?;
    let solved = pbr(&shot, diameter).map_err(|err| err.to_string())?;
    let confirm = body
        .get("confirm")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let current = shot.zero_range_m.unwrap_or(0.0);
    let next = solved.optimal_zero_m;
    let text = format!("{next:.1} m");
    if !confirm {
        return Ok(json!({
            "applied": false,
            "current_m": current,
            "next_m": next,
            "next_text": text,
            "profile_label": meta.profile_label,
        }));
    }
    let stored = text.clone();
    store.mutate_body("profile", &meta.profile_id, |record| {
        record.insert("zero_range_m".into(), json!(next));
        record.insert("zero_range_text".into(), json!(stored));
        Ok(())
    })?;
    Ok(json!({
        "applied": true,
        "next_m": next,
        "next_text": text,
    }))
}
