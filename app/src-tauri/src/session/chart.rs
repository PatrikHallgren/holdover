use holdover_core::{
    chart_axis, table, vertical_mv_spread_m, ChartAxis, Dimension, TableSpec, Wind,
};
use serde_json::{json, Value};

use crate::store::Store;

use super::shot::{build_shot, wind_brackets};
use super::{hold_scale, pretty_unit, qty, shown_value};

pub fn chart(store: &Store, body: &Value) -> Result<Value, String> {
    let ids = body
        .get("profile_ids")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > 6 {
        return Err("choose one profile and at most five overlays".into());
    }
    let start = qty(body, "from", Dimension::Length, "m").unwrap_or(0.0);
    let end = qty(body, "to", Dimension::Length, "m").unwrap_or(1000.0);
    let step = qty(body, "step", Dimension::Length, "m").unwrap_or(50.0);
    if !start.is_finite() || !end.is_finite() || !step.is_finite() || step <= 0.0 || end < start {
        return Err("the chart needs a positive step and an end at or after the start".into());
    }
    let points_guess = ((end - start) / step).floor();
    if !points_guess.is_finite() || points_guess > 200.0 {
        return Err("a chart can have at most 200 points".into());
    }
    let units = store.units()?;
    let angular = body
        .get("angular")
        .and_then(|v| v.as_str())
        .unwrap_or(units.angular.as_str());
    let (hold_unit, hold_label, clicks_axis) = hold_scale(angular);
    let mut series = Vec::new();
    for id in ids {
        let id = id.as_str().unwrap_or("");
        let mut request = body.clone();
        request["profile_id"] = json!(id);
        let (shot, meta) = build_shot(store, &request)?;
        let solved = table(
            &shot,
            TableSpec {
                start_m: start,
                end_m: end,
                step_m: step,
            },
        )
        .map_err(|err| err.to_string())?;
        let points: Vec<Value> = solved
            .points
            .iter()
            .map(|point| {
                json!({
                    "range_m": point.range_m,
                    "range": shown_value(point.range_m, &units.length),
                    "path": shown_value(point.path_m, &units.small),
                    "wind_linear": shown_value(point.windage_m, &units.small),
                    "elevation": shown_value(point.elevation.rad, &hold_unit),
                    "windage": shown_value(point.windage.rad, &hold_unit),
                    "velocity": shown_value(point.velocity_mps, &units.velocity),
                    "energy": shown_value(point.energy_j, &units.energy),
                    "tof": point.tof_s,
                    "mach": point.mach,
                })
            })
            .collect();
        series.push(json!({
            "id": id,
            "label": meta.profile_label,
            "points": points,
            "transonic_range_m": solved.transonic_range_m,
            "transonic": solved.transonic_range_m.map(|range| shown_value(range, &units.length)),
        }));
    }
    let (range_lo, range_hi) = extent(&series, "range");
    let (path_lo, path_hi) = extent(&series, "path");
    let (wind_lo, wind_hi) = extent(&series, "windage");
    let (velocity_lo, velocity_hi) = extent(&series, "velocity");
    let (energy_lo, energy_hi) = extent(&series, "energy");
    let (tof_lo, tof_hi) = extent(&series, "tof");
    let (mach_lo, mach_hi) = extent(&series, "mach");
    let transonic = series
        .first()
        .and_then(|item| item.get("transonic"))
        .cloned()
        .unwrap_or(Value::Null);
    Ok(json!({
        "x": axis_json(&chart_axis(range_lo, range_hi, 6, true), &units.length),
        "drop": {
            "unit": units.small,
            "hold_unit": hold_label,
            "axis": axis_json(&chart_axis(path_lo, path_hi, 5, true), &units.small),
            "zero": "los",
        },
        "wind": {
            "unit": hold_label,
            "linear_unit": units.small,
            "hold_unit": hold_label,
            "clicks_axis": clicks_axis,
            "axis": axis_json(&chart_axis(wind_lo, wind_hi, 5, true), &hold_label),
            "zero": "zero",
        },
            "velocity": {
            "unit": pretty_unit(&units.velocity),
            "axis": axis_json(&chart_axis(velocity_lo, velocity_hi, 5, false), &pretty_unit(&units.velocity)),
        },
        "energy": {
            "unit": units.energy,
            "axis": axis_json(&chart_axis(energy_lo, energy_hi, 5, false), &units.energy),
        },
        "tof": {
            "unit": "s",
            "axis": axis_json(&chart_axis(tof_lo, tof_hi, 5, false), "s"),
        },
        "mach": {
            "unit": "Mach",
            "axis": axis_json(&chart_axis(mach_lo, mach_hi, 5, false), "Mach"),
        },
        "transonic": transonic,
        "series": series,
    }))
}

pub(super) fn sample_extent(samples: &[Value], key: &str) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for sample in samples {
        if let Some(value) = sample.get(key).and_then(|value| value.as_f64()) {
            lo = lo.min(value);
            hi = hi.max(value);
        }
    }
    if lo.is_finite() && hi.is_finite() {
        (lo, hi)
    } else {
        (0.0, 1.0)
    }
}

fn extent(series: &[Value], key: &str) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for item in series {
        let Some(points) = item.get("points").and_then(|value| value.as_array()) else {
            continue;
        };
        for point in points {
            if let Some(value) = point.get(key).and_then(|value| value.as_f64()) {
                lo = lo.min(value);
                hi = hi.max(value);
            }
        }
    }
    if lo.is_finite() && hi.is_finite() {
        (lo, hi)
    } else {
        (0.0, 1.0)
    }
}

pub(super) fn axis_json(axis: &ChartAxis, unit: &str) -> Value {
    json!({
        "unit": unit,
        "min": axis.min,
        "max": axis.max,
        "step": axis.step,
        "ticks": axis.ticks,
        "labels": axis.labels,
    })
}

pub fn impact(store: &Store, body: &Value) -> Result<Value, String> {
    let ids = body
        .get("profile_ids")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > 6 {
        return Err("choose one profile and at most five overlays".into());
    }
    let range_m = qty(body, "range", Dimension::Length, "m")?;
    let target = body
        .get("target")
        .and_then(|value| value.as_str())
        .unwrap_or("moose");
    let (rings_cm, placeholder, note, geometry) = if target == "custom" {
        let diameter_m = qty(body, "zone", Dimension::Length, "m")?;
        (
            vec![diameter_m * 100.0],
            false,
            "Custom diameter. This is not an official target.".to_string(),
            Value::Null,
        )
    } else {
        let mut doc = holdover_core::target_by_id(target)
            .ok_or_else(|| format!("unknown target {target}"))?;
        if body.get("facing").and_then(|value| value.as_str()) == Some("right") {
            doc.paths = holdover_core::mirror_paths(&doc.paths);
        }
        let placeholder = doc.flags.iter().any(|flag| flag.kind != "resolved");
        let rings = doc.rings.iter().map(|ring| ring.diameter_cm).collect();
        let note = if doc.flags.is_empty() {
            doc.subtitle.clone()
        } else {
            doc.flags
                .iter()
                .map(|flag| flag.detail.clone())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let geometry = holdover_core::target_json(&doc);
        (rings, placeholder, note, geometry)
    };
    let mv_sd = if body.get("mv_sd").is_some() {
        qty(body, "mv_sd", Dimension::Velocity, "mps").unwrap_or(0.0)
    } else {
        0.0
    };
    let range_error = if body.get("range_error").is_some() {
        qty(body, "range_error", Dimension::Length, "m").unwrap_or(1.0)
    } else {
        1.0
    };
    let brackets = wind_brackets(body).unwrap_or_default();
    let mut pois = Vec::new();
    for id in &ids {
        let id = id.as_str().unwrap_or("");
        let mut request = body.clone();
        request["profile_id"] = json!(id);
        let (shot, meta) = build_shot(store, &request)?;
        let solved = holdover_core::solve(&shot, range_m).map_err(|err| err.to_string())?;
        let point = solved
            .points
            .first()
            .ok_or("the solver returned no point")?;
        let (mv_low, mv_high) = if mv_sd > 0.0 {
            vertical_mv_spread_m(&shot, range_m, mv_sd).map_err(|err| err.to_string())?
        } else {
            (point.path_m, point.path_m)
        };
        let path_at = |range: f64| -> f64 {
            holdover_core::solve(&shot, range.max(1.0))
                .ok()
                .and_then(|solution| solution.points.first().map(|item| item.path_m))
                .unwrap_or(point.path_m)
        };
        let mut from_left = shot.clone();
        from_left.wind = Wind {
            speed_mps: 1.0,
            from_clock_rad: std::f64::consts::FRAC_PI_2 * 3.0,
        };
        let mut from_right = shot.clone();
        from_right.wind = Wind {
            speed_mps: 1.0,
            from_clock_rad: std::f64::consts::FRAC_PI_2,
        };
        let wind_left = holdover_core::solve(&from_left, range_m)
            .ok()
            .and_then(|solution| solution.points.first().map(|item| item.windage_m))
            .unwrap_or(0.0);
        let wind_right = holdover_core::solve(&from_right, range_m)
            .ok()
            .and_then(|solution| solution.points.first().map(|item| item.windage_m))
            .unwrap_or(0.0);
        let mut bracket_points = Vec::new();
        for (label, speed) in &brackets {
            let mut trial = shot.clone();
            trial.wind = Wind {
                speed_mps: *speed,
                from_clock_rad: std::f64::consts::FRAC_PI_2 * 3.0,
            };
            if let Some(windage) = holdover_core::solve(&trial, range_m)
                .ok()
                .and_then(|solution| solution.points.first().map(|item| item.windage_m))
            {
                bracket_points.push(json!({
                    "label": label,
                    "windage_cm": windage * 100.0,
                }));
            }
        }
        pois.push(json!({
            "id": id,
            "label": meta.profile_label,
            "path_cm": point.path_m * 100.0,
            "windage_cm": point.windage_m * 100.0,
            "mv_low_cm": mv_low * 100.0,
            "mv_high_cm": mv_high * 100.0,
            "range_low_cm": path_at(range_m - range_error) * 100.0,
            "range_high_cm": path_at(range_m + range_error) * 100.0,
            "wind_left_cm": wind_left * 100.0,
            "wind_right_cm": wind_right * 100.0,
            "brackets": bracket_points,
        }));
    }
    Ok(json!({
        "range_m": range_m,
        "target": target,
        "rings_cm": rings_cm,
        "placeholder": placeholder,
        "note": note,
        "geometry": geometry,
        "range_error_m": range_error,
        "mv_sd_mps": mv_sd,
        "pois": pois,
        "measured": group_marks(store, body)?,
    }))
}

fn group_marks(store: &Store, body: &Value) -> Result<Vec<Value>, String> {
    let Some(id) = body
        .get("group_id")
        .and_then(|value| value.as_str())
        .filter(|id| !id.is_empty())
    else {
        return Ok(Vec::new());
    };
    let record = store
        .body("group", id)
        .map_err(|_| "that group was not found".to_string())?;
    let holes = record
        .pointer("/analysis/holes")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let mut marks = Vec::new();
    for hole in holes {
        let Some(relative) = hole.get("relative_mm").and_then(|value| value.as_array()) else {
            continue;
        };
        let x_cm = relative
            .first()
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0)
            / 10.0;
        let y_cm = relative
            .get(1)
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0)
            / 10.0;
        let count = hole
            .get("count")
            .and_then(|value| value.as_u64())
            .unwrap_or(1);
        marks.push(json!({ "x_cm": x_cm, "y_cm": y_cm, "count": count }));
    }
    Ok(marks)
}
