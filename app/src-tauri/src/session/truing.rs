use holdover_core::{
    chrono_stats, parse_quantity, powder_coefficient, recoil, true_drag, true_mv, true_tracking,
    Dimension, DragMode, RecoilInput, Shot, DRAG_GUIDANCE, MV_GUIDANCE, TRACKING_GUIDANCE,
};
use serde_json::{json, Value};

use crate::store::Store;

use super::shot::build_shot;
use super::{qty, shown};

pub fn truing(store: &Store, body: &Value) -> Result<Value, String> {
    let confirm = body
        .get("confirm")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let action = body
        .get("action")
        .and_then(|value| value.as_str())
        .unwrap_or("fit");
    let profile_id = body
        .get("profile_id")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if profile_id.is_empty() {
        return Err("choose a profile".into());
    }
    if action == "activate" || action == "revert" {
        return truing_history(store, profile_id, body, action, confirm);
    }
    let (shot, meta) = build_shot(store, body)?;
    let kind = body
        .get("kind")
        .and_then(|value| value.as_str())
        .unwrap_or("mv");
    let (summary, patch, detail) = match kind {
        "mv" => fit_mv(&shot, body)?,
        "drag" => fit_drag(&shot, body)?,
        "tracking" => fit_tracking(body)?,
        _ => return Err("truing kind must be mv, drag, or tracking".into()),
    };
    let profile = store.profile_bundle(profile_id)?["profile"].clone();
    let before = active_snapshot(&profile);
    let after = merge_snapshot(&before, &patch);
    if !confirm {
        return Ok(json!({
            "applied": false,
            "kind": kind,
            "summary": summary,
            "before": before,
            "after": after,
            "detail": detail,
            "profile_id": meta.profile_id,
        }));
    }
    let entry = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "kind": kind,
        "created_at": crate::store::now_iso(),
        "summary": summary.clone(),
        "before": before.clone(),
        "after": after.clone(),
        "detail": detail.clone(),
    });
    store.mutate_body("profile", profile_id, |record| {
        let mut truing = record
            .get("truing")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({ "history": [] }));
        if let Some(object) = truing.as_object_mut() {
            let history = object.entry("history").or_insert_with(|| json!([]));
            if !history.is_array() {
                *history = json!([]);
            }
            if let Some(array) = history.as_array_mut() {
                array.push(entry.clone());
            }
            object.insert("active".into(), after.clone());
        }
        record.insert("truing".into(), truing);
        Ok(())
    })?;
    Ok(json!({
        "applied": true,
        "kind": kind,
        "summary": summary,
        "before": before,
        "after": after,
        "detail": detail,
        "profile_id": meta.profile_id,
    }))
}

fn truing_history(
    store: &Store,
    profile_id: &str,
    body: &Value,
    action: &str,
    confirm: bool,
) -> Result<Value, String> {
    let history_id = body
        .get("history_id")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let profile = store.profile_bundle(profile_id)?["profile"].clone();
    let entry = profile
        .get("truing")
        .and_then(|value| value.get("history"))
        .and_then(|value| value.as_array())
        .and_then(|rows| rows.iter().find(|row| row["id"] == history_id))
        .cloned()
        .ok_or_else(|| "that truing entry was not found".to_string())?;
    let snapshot = if action == "revert" {
        entry["before"].clone()
    } else {
        entry["after"].clone()
    };
    if !confirm {
        return Ok(json!({
            "applied": false,
            "action": action,
            "summary": entry["summary"],
            "after": snapshot,
        }));
    }
    store.mutate_body("profile", profile_id, |record| {
        let mut truing = record
            .get("truing")
            .cloned()
            .unwrap_or_else(|| json!({ "history": [] }));
        truing["active"] = snapshot.clone();
        record.insert("truing".into(), truing);
        Ok(())
    })?;
    Ok(json!({
        "applied": true,
        "action": action,
        "summary": entry["summary"],
        "after": snapshot,
    }))
}

fn fit_mv(shot: &Shot, body: &Value) -> Result<(String, Value, Value), String> {
    let range = qty(body, "observe_range", Dimension::Length, "m")?;
    let elevation = qty(body, "observe_elevation", Dimension::Angle, "mrad")?;
    let fit = true_mv(shot, range, elevation).map_err(|err| err.to_string())?;
    let summary = format!(
        "MV {:.1} → {:.1} m/s ({:+.1}%)",
        fit.previous_mv_mps,
        fit.mv_mps,
        fit.change_fraction * 100.0
    );
    let detail = json!({
        "guidance": MV_GUIDANCE,
        "large_change": fit.large_change,
        "before_transonic": fit.before_transonic,
        "mach": fit.mach,
        "residual_mrad": fit.residual_rad * 1000.0,
        "change_fraction": fit.change_fraction,
        "shots": body.get("shots").cloned().unwrap_or(Value::Null),
        "group_text": body.get("group_text").cloned().unwrap_or(Value::Null),
    });
    Ok((summary, json!({ "mv_mps": fit.mv_mps }), detail))
}

fn fit_drag(shot: &Shot, body: &Value) -> Result<(String, Value, Value), String> {
    let rows = body
        .get("observations")
        .and_then(|value| value.as_array())
        .ok_or_else(|| "drag truing needs an observation".to_string())?;
    let mut observations = Vec::new();
    let mut recorded = Vec::new();
    for row in rows {
        let range = qty(row, "range", Dimension::Length, "m")?;
        let elevation = qty(row, "elevation", Dimension::Angle, "mrad")?;
        observations.push((range, elevation));
        recorded.push(json!({
            "range_m": range,
            "elevation_rad": elevation,
            "shots": row.get("shots").cloned().unwrap_or(Value::Null),
            "group_text": row.get("group_text").cloned().unwrap_or(Value::Null),
        }));
    }
    let mode = if body
        .get("piecewise")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        DragMode::MachBands
    } else {
        DragMode::Multiplier
    };
    let fit = true_drag(shot, &observations, mode).map_err(|err| err.to_string())?;
    let summary = format!(
        "BC ×{:.3} (Cd ×{:.3})",
        fit.bc_multiplier, fit.cd_multiplier
    );
    let pieces: Vec<Value> = fit
        .pieces
        .iter()
        .map(|piece| {
            json!({
                "mach_min": piece.mach_min,
                "mach_max": piece.mach_max,
                "multiplier": piece.multiplier,
            })
        })
        .collect();
    let detail = json!({
        "guidance": DRAG_GUIDANCE,
        "large_change": fit.large_change,
        "change_fraction": fit.change_fraction,
        "bc_multiplier": fit.bc_multiplier,
        "cd_multiplier": fit.cd_multiplier,
        "observations": recorded,
    });
    Ok((summary, json!({ "cd_scales": pieces }), detail))
}

fn fit_tracking(body: &Value) -> Result<(String, Value, Value), String> {
    let advertised = qty(body, "advertised", Dimension::Angle, "mrad")?;
    let observed = qty(body, "observed", Dimension::Angle, "mrad")?;
    let factor = true_tracking(advertised, observed).map_err(|err| err.to_string())?;
    let summary = format!("Tracking {factor:.3}");
    Ok((
        summary,
        json!({ "tracking_factor": factor }),
        json!({
            "guidance": TRACKING_GUIDANCE,
            "large_change": (factor - 1.0).abs() > 0.03,
            "tracking_factor": factor,
        }),
    ))
}

fn active_snapshot(profile: &Value) -> Value {
    profile
        .get("truing")
        .and_then(|value| value.get("active"))
        .cloned()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| {
            json!({
                "mv_mps": null,
                "cd_scales": [],
                "tracking_factor": null,
                "label": "Not trued",
            })
        })
}

fn merge_snapshot(before: &Value, patch: &Value) -> Value {
    let mut after = before.clone();
    if let (Some(object), Some(patch)) = (after.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            object.insert(key.clone(), value.clone());
        }
        object.insert("label".into(), json!(snapshot_label(object)));
    }
    after
}

fn snapshot_label(object: &serde_json::Map<String, Value>) -> String {
    let mut parts = Vec::new();
    if let Some(mv) = object.get("mv_mps").and_then(|value| value.as_f64()) {
        parts.push(format!("MV {mv:.0} m/s"));
    }
    if let Some(multiplier) = object
        .get("cd_scales")
        .and_then(|value| value.as_array())
        .and_then(|scales| scales.first())
        .and_then(|scale| scale.get("multiplier"))
        .and_then(|value| value.as_f64())
    {
        parts.push(format!("Cd ×{multiplier:.3}"));
    }
    if let Some(factor) = object
        .get("tracking_factor")
        .and_then(|value| value.as_f64())
    {
        parts.push(format!("tracking {factor:.3}"));
    }
    if parts.is_empty() {
        "Not trued".into()
    } else {
        parts.join(" · ")
    }
}

pub fn chrono_session(store: &Store, body: &Value) -> Result<Value, String> {
    let op = body
        .get("op")
        .and_then(|value| value.as_str())
        .unwrap_or("stats");
    let confirm = body
        .get("confirm")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    match op {
        "stats" | "save" => chrono_stats_op(store, body, op == "save", confirm),
        "set_mv" => set_mv_op(store, body, confirm),
        "fit" | "apply_powder" => powder_op(store, body, op == "apply_powder", confirm),
        _ => Err("unknown chronograph action".into()),
    }
}

fn chrono_stats_op(
    store: &Store,
    body: &Value,
    save: bool,
    confirm: bool,
) -> Result<Value, String> {
    let text = body
        .get("shots")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let speeds = shot_speeds(text)?;
    let stats = chrono_stats(&speeds).map_err(|err| err.to_string())?;
    let units = store.units()?;
    let temperature = body
        .get("temperature")
        .and_then(|_| qty(body, "temperature", Dimension::Temperature, "C").ok());
    let mut saved = false;
    if save {
        if !confirm {
            return Ok(chrono_json(&stats, &units.velocity, temperature, false));
        }
        let load_id = body
            .get("load_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if load_id.is_empty() {
            return Err("choose a load".into());
        }
        let label = body
            .get("label")
            .and_then(|value| value.as_str())
            .filter(|text| !text.is_empty())
            .unwrap_or("Chronograph")
            .to_string();
        let record = json!({
            "label": label,
            "load_id": load_id,
            "shots_text": text,
            "shots_mps": speeds,
            "mean_mps": stats.mean_mps,
            "sd_mps": stats.sd_mps,
            "es_mps": stats.es_mps,
            "min_mps": stats.min_mps,
            "max_mps": stats.max_mps,
            "outlier_indexes": stats.outliers,
            "temperature_c": temperature,
            "temperature_text": body.get("temperature").and_then(|v| v.get("text")).cloned().unwrap_or(Value::Null),
        });
        store.save_chrono_record(&record)?;
        saved = true;
    }
    let mut value = chrono_json(&stats, &units.velocity, temperature, saved);
    value["saved"] = json!(saved);
    Ok(value)
}

fn chrono_json(
    stats: &holdover_core::Chrono,
    unit: &str,
    temperature: Option<f64>,
    saved: bool,
) -> Value {
    json!({
        "count": stats.count,
        "mean_mps": stats.mean_mps,
        "sd_mps": stats.sd_mps,
        "es_mps": stats.es_mps,
        "min_mps": stats.min_mps,
        "max_mps": stats.max_mps,
        "outliers": stats.outliers,
        "mean_display": shown(stats.mean_mps, unit),
        "sd_display": shown(stats.sd_mps, unit),
        "es_display": shown(stats.es_mps, unit),
        "min_display": shown(stats.min_mps, unit),
        "max_display": shown(stats.max_mps, unit),
        "unit": unit,
        "temperature_c": temperature,
        "saved": saved,
        "outlier_note": "Flagged shots stay in the mean and the standard deviation.",
    })
}

fn set_mv_op(store: &Store, body: &Value, confirm: bool) -> Result<Value, String> {
    let load_id = body
        .get("load_id")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let mean = body
        .get("mean_mps")
        .and_then(|value| value.as_f64())
        .ok_or_else(|| "a mean speed is required".to_string())?;
    let temperature = body.get("temperature_c").and_then(|value| value.as_f64());
    if !confirm {
        return Ok(json!({
            "applied": false,
            "load_id": load_id,
            "mean_mps": mean,
            "temperature_c": temperature,
        }));
    }
    if load_id.is_empty() {
        return Err("choose a load".into());
    }
    let text = format!("{mean:.1} mps");
    store.mutate_body("load", load_id, |record| {
        record.insert("mv_mps".into(), json!(mean));
        record.insert("mv_text".into(), json!(text));
        if let Some(temperature) = temperature {
            record.insert("mv_temperature_si".into(), json!(temperature));
            record.insert(
                "mv_temperature_text".into(),
                json!(format!("{temperature:.1} C")),
            );
        }
        Ok(())
    })?;
    Ok(json!({ "applied": true, "mean_mps": mean }))
}

fn powder_op(store: &Store, body: &Value, apply: bool, confirm: bool) -> Result<Value, String> {
    let load_id = body
        .get("load_id")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if load_id.is_empty() {
        return Err("choose a load".into());
    }
    let sessions = store.live_bodies("chrono")?;
    let mut points = Vec::new();
    for session in sessions {
        if session.get("load_id").and_then(|value| value.as_str()) != Some(load_id) {
            continue;
        }
        if let (Some(temperature), Some(mean)) = (
            session
                .get("temperature_c")
                .and_then(|value| value.as_f64()),
            session.get("mean_mps").and_then(|value| value.as_f64()),
        ) {
            points.push((temperature, mean));
        }
    }
    let fit = powder_coefficient(&points).map_err(|err| err.to_string())?;
    if apply && confirm {
        let text = format!("{:.3} mps", fit.slope_mps_per_c);
        store.mutate_body("load", load_id, |record| {
            record.insert("sensitivity_si".into(), json!(fit.slope_mps_per_c));
            record.insert("sensitivity_text".into(), json!(text));
            Ok(())
        })?;
    }
    Ok(json!({
        "applied": apply && confirm,
        "slope_mps_per_c": fit.slope_mps_per_c,
        "intercept_mps": fit.intercept_mps,
        "r_squared": fit.r_squared,
        "n": fit.n,
    }))
}

fn shot_speeds(text: &str) -> Result<Vec<f64>, String> {
    let mut speeds = Vec::new();
    for part in text.split([',', '\n', ';', '\t']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        speeds.push(
            parse_quantity(part, Dimension::Velocity, Some("mps"))
                .map_err(|err| err.to_string())?,
        );
    }
    if speeds.is_empty() {
        return Err("paste at least one shot speed".into());
    }
    Ok(speeds)
}

pub fn recoil_calc(store: &Store, body: &Value) -> Result<Value, String> {
    let ejecta = if body.get("ejecta").is_some() {
        qty(body, "ejecta", Dimension::Velocity, "mps")?
    } else {
        holdover_core::DEFAULT_EJECTA_MPS
    };
    let reduction = body
        .get("reduction")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    let result = recoil(RecoilInput {
        rifle_mass_kg: qty(body, "rifle", Dimension::Mass, "kg")?,
        bullet_mass_kg: qty(body, "bullet", Dimension::Mass, "g")?,
        charge_mass_kg: qty(body, "charge", Dimension::Mass, "g")?,
        mv_mps: qty(body, "mv", Dimension::Velocity, "mps")?,
        ejecta_mps: ejecta,
        reduction_fraction: reduction,
    })
    .map_err(|err| err.to_string())?;
    let units = store.units()?;
    Ok(json!({
        "velocity_mps": result.velocity_mps,
        "energy_j": result.energy_j,
        "velocity_fps": result.velocity_fps,
        "energy_ft_lbf": result.energy_ft_lbf,
        "velocity_display": shown(result.velocity_mps, &units.velocity),
        "energy_display": shown(result.energy_j, &units.energy),
        "velocity_unit": units.velocity,
        "energy_unit": units.energy,
        "convention": result.convention,
        "reduction_is_estimate": result.reduction_is_estimate,
        "ejecta_mps": result.ejecta_mps,
    }))
}
