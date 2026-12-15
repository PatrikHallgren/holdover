use holdover_core::{
    combine_offsets, format_number, lead, parse_quantity, parse_twist, parse_wind_direction,
    BcBand, BcReference, Bullet, CdScale, Click, Dimension, DragModel, DragSpec, Effects, Shot,
    TrajectoryPoint, Twist, TwistHand, Wind,
};
use serde_json::{json, Value};

use crate::store::{atmosphere_from_form, stored_atmosphere, Store};

use super::{
    atmospheres_differ, field_text, hold_json, pressure_kind_label, pretty_phrase, pretty_unit,
    qty, qty_line, shown, text_of, warning_text,
};

pub(super) struct Meta {
    pub(super) profile_id: String,
    pub(super) profile_label: String,
    pub(super) zero_summary: String,
    pub(super) zero_air: Value,
    pub(super) differs: bool,
    pub(super) station_note: Option<String>,
    pub(super) truing_label: String,
}

pub fn solve(store: &Store, body: &Value) -> Result<Value, String> {
    let angular = body
        .get("angular")
        .and_then(|v| v.as_str())
        .unwrap_or("mrad");
    let (shot, meta) = build_shot(store, body)?;
    let range_m = qty(body, "range", Dimension::Length, "m")?;
    if range_m <= 0.0 {
        return Err("range must be positive".into());
    }
    let solution = holdover_core::solve(&shot, range_m).map_err(|err| err.to_string())?;
    let point = solution
        .points
        .first()
        .ok_or("the solver returned no point")?;
    let step = qty(body, "range_step", Dimension::Length, "m").unwrap_or(10.0);
    let wind_step = qty(body, "wind_step", Dimension::Velocity, "mps").unwrap_or(1.0);
    let sensitivity = nearby(&shot, range_m, step, wind_step, angular);
    let units = store.units()?;
    let lead_value = lead_of(&shot, body, range_m, point, angular, &units.length)?;
    let mut remembered = body.clone();
    if let Some(object) = remembered.as_object_mut() {
        object.insert("angular".into(), json!(angular));
    }
    store.remember_solve(&remembered)?;
    Ok(json!({
        "profile_id": meta.profile_id,
        "profile_label": meta.profile_label,
        "zero_summary": meta.zero_summary,
        "zero_air": meta.zero_air,
        "current_differs": meta.differs,
        "range_m": point.range_m,
        "elevation": hold_json(&point.elevation, angular),
        "windage": hold_json(&point.windage, angular),
        "velocity_mps": point.velocity_mps,
        "velocity_display": shown(point.velocity_mps, &units.velocity),
        "velocity_unit": units.velocity,
        "energy_j": point.energy_j,
        "energy_display": shown(point.energy_j, &units.energy),
        "energy_unit": units.energy,
        "drop_m": point.drop_m,
        "drop_display": shown(point.drop_m.abs(), &units.small),
        "drop_unit": units.small,
        "path_m": point.path_m,
        "tof_s": point.tof_s,
        "mach": point.mach,
        "sg": point.sg,
        "sg_corrected": point.sg_corrected,
        "spin_drift_m": point.spin_drift_m,
        "density_altitude_m": solution.density_altitude_m,
        "density_altitude_display": shown(solution.density_altitude_m, &units.length),
        "density_altitude_unit": units.length,
        "station_pressure_note": meta.station_note,
        "warnings": solution.warnings.iter().map(warning_text).collect::<Vec<_>>(),
        "transonic_range_m": solution.transonic_range_m,
        "bore_angle_mrad": solution.bore_angle_rad * 1000.0,
        "sensitivity": sensitivity,
        "angular": angular,
        "truing": meta.truing_label,
        "lead": lead_value,
        "disclaimer": holdover_core::DISCLAIMER,
    }))
}

pub fn compare(store: &Store, body: &Value) -> Result<Value, String> {
    let ids = body
        .get("profile_ids")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if ids.len() > 6 {
        return Err("compare at most six profiles".into());
    }
    let units = store.units()?;
    let angular = body
        .get("angular")
        .and_then(|v| v.as_str())
        .unwrap_or(units.angular.as_str());
    let mut rows = Vec::new();
    for id in ids {
        let id = id.as_str().unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        let mut request = body.clone();
        request["profile_id"] = json!(id);
        let (shot, meta) = build_shot(store, &request)?;
        let bundle = store.profile_bundle(&id)?;
        let range_m = qty(body, "range", Dimension::Length, "m")?;
        if range_m <= 0.0 {
            return Err("range must be positive".into());
        }
        let solution = holdover_core::solve(&shot, range_m).map_err(|err| err.to_string())?;
        let point = solution
            .points
            .first()
            .ok_or("the solver returned no point")?;
        let bullet = &bundle["bullet"];
        let bc = bullet
            .get("bands")
            .and_then(|v| v.as_array())
            .and_then(|bands| bands.first())
            .and_then(|band| band.get("bc"))
            .and_then(|v| v.as_f64());
        rows.push(json!({
            "id": id,
            "label": meta.profile_label,
            "rifle": text_of(&bundle["rifle"], "label"),
            "barrel": qty_line(&bundle["rifle"], "barrel_length", &units.small),
            "twist": text_of(&bundle["rifle"], "twist_text"),
            "twist_hand": text_of(&bundle["rifle"], "twist_hand"),
            "sight_height": qty_line(&bundle["rifle"], "sight_height", &units.small),
            "weight": qty_line(&bundle["rifle"], "weight", &units.mass),
            "scope": text_of(&bundle["scope"], "label"),
            "focal_plane": pretty_phrase(&text_of(&bundle["scope"], "focal_plane")),
            "click": qty_line(&bundle["scope"], "click", &units.angle),
            "bullet": text_of(bullet, "label"),
            "drag": text_of(bullet, "drag_model"),
            "bc": bc,
            "bullet_weight": qty_line(bullet, "weight", &units.mass),
            "load": text_of(&bundle["load"], "label"),
            "mv": qty_line(&bundle["load"], "mv", &units.velocity),
            "zero": meta.zero_summary,
            "truing": meta.truing_label,
            "drop": format!("{} {}", shown(point.drop_m.abs(), &units.small), pretty_unit(&units.small)),
            "drop_m": point.drop_m,
            "elevation": hold_json(&point.elevation, angular),
            "windage": hold_json(&point.windage, angular),
            "velocity": format!("{} {}", shown(point.velocity_mps, &units.velocity), pretty_unit(&units.velocity)),
            "energy": format!("{} {}", shown(point.energy_j, &units.energy), pretty_unit(&units.energy)),
            "tof_s": point.tof_s,
            "mach": point.mach,
            "sg": point.sg,
            "warnings": solution.warnings.iter().map(warning_text).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({
        "rows": rows,
        "range_unit": units.length,
        "angular": angular,
        "small_unit": units.small,
        "velocity_unit": units.velocity,
    }))
}

pub(super) fn build_shot(store: &Store, body: &Value) -> Result<(Shot, Meta), String> {
    let profile_id = body
        .get("profile_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if profile_id.is_empty() {
        return Err("choose a profile".into());
    }
    let bundle = store.profile_bundle(profile_id)?;
    let profile = &bundle["profile"];
    let rifle = &bundle["rifle"];
    let scope = &bundle["scope"];
    let load = &bundle["load"];
    let bullet = &bundle["bullet"];
    let zero_air_value = &bundle["zero_air"];
    let zero_atmo = stored_atmosphere(zero_air_value)?;
    let current = atmosphere_from_form(body.get("current_air").unwrap_or(&json!({})))?;
    let differs = atmospheres_differ(&zero_atmo, &current);
    let bands = bullet
        .get("bands")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let reference = if bullet.get("bc_reference").and_then(|v| v.as_str()) == Some("Army") {
        BcReference::ArmyStandardMetro
    } else {
        BcReference::Icao
    };
    let mut bc_bands = Vec::new();
    for band in bands {
        bc_bands.push(BcBand {
            bc_lb_per_in2: band.get("bc").and_then(|v| v.as_f64()).unwrap_or(0.0),
            min_mps: band.get("min_mps").and_then(|v| v.as_f64()).unwrap_or(0.0),
            reference,
        });
    }
    if bc_bands.is_empty() {
        return Err("the bullet has no BC".into());
    }
    let model = DragModel::parse(
        bullet
            .get("drag_model")
            .and_then(|v| v.as_str())
            .unwrap_or("G7"),
    )
    .map_err(|err| err.to_string())?;
    let mut shot = Shot::basic(
        load.get("mv_mps").and_then(|v| v.as_f64()).unwrap_or(0.0),
        Bullet {
            weight_kg: bullet
                .get("weight_kg")
                .and_then(|v| v.as_f64())
                .or_else(|| bullet.get("weight_si").and_then(|v| v.as_f64()))
                .unwrap_or(0.0),
            diameter_m: bullet
                .get("diameter_m")
                .and_then(|v| v.as_f64())
                .or_else(|| bullet.get("diameter_si").and_then(|v| v.as_f64()))
                .unwrap_or(0.0),
            length_m: bullet
                .get("length_si")
                .and_then(|v| v.as_f64())
                .or_else(|| bullet.get("length_m").and_then(|v| v.as_f64())),
            drag: DragSpec::Standard {
                model,
                bands: bc_bands,
            },
        },
        current,
    );
    shot.sight_height_m = rifle
        .get("sight_height_si")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    shot.zero_range_m = Some(
        profile
            .get("zero_range_m")
            .and_then(|v| v.as_f64())
            .unwrap_or(100.0),
    );
    shot.zero_offset_m = profile
        .get("zero_offset_m")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    shot.zero_atmosphere = Some(zero_atmo);
    shot.mv_temperature_c = load.get("mv_temperature_si").and_then(|v| v.as_f64());
    shot.temperature_sensitivity_mps_per_c = load.get("sensitivity_si").and_then(|v| v.as_f64());
    shot.zero_powder_temperature_c = profile.get("zero_powder_si").and_then(|v| v.as_f64());
    shot.twist = twist_of(rifle)?;
    shot.click = Some(Click {
        value_rad: scope
            .get("click_rad")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0001),
        tracking_factor: scope
            .get("tracking_factor")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0),
        travel_up_rad: scope.get("travel_up_si").and_then(|v| v.as_f64()),
        travel_down_rad: scope.get("travel_down_si").and_then(|v| v.as_f64()),
        travel_left_rad: scope.get("travel_left_si").and_then(|v| v.as_f64()),
        travel_right_rad: scope.get("travel_right_si").and_then(|v| v.as_f64()),
    });
    shot.wind = wind_of(body)?;
    shot.inclination_rad = qty(body, "inclination", Dimension::Angle, "deg").unwrap_or(0.0);
    shot.cant_rad = qty(body, "cant", Dimension::Angle, "deg").unwrap_or(0.0);
    shot.latitude_rad = qty(body, "latitude", Dimension::Angle, "deg").unwrap_or(0.0);
    shot.azimuth_rad = qty(body, "azimuth", Dimension::Angle, "deg").unwrap_or(0.0);
    shot.effects = effects_of(body);
    let truing_label = apply_truing(&mut shot, profile);
    let state = shot.atmosphere.state().map_err(|err| err.to_string())?;
    let units = store.units()?;
    let zero_summary = format!(
        "{} {} · {} {} · {} · {}%",
        shown(shot.zero_range_m.unwrap_or(0.0), &units.length),
        pretty_unit(&units.length),
        shown(zero_atmo.temperature_c, &units.temperature),
        pretty_unit(&units.temperature),
        pressure_kind_label(zero_atmo.pressure_kind),
        format_number(zero_atmo.humidity * 100.0)
    );
    let station_note = if state.pressure_kind_suspicious {
        Some(format!(
            "Station pressure is {} {}. Density altitude is {} {}.",
            shown(state.station_pressure_pa, &units.pressure),
            units.pressure,
            shown(state.density_altitude_m, &units.length),
            units.length
        ))
    } else {
        None
    };
    Ok((
        shot,
        Meta {
            profile_id: profile_id.into(),
            profile_label: profile
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("Profile")
                .into(),
            zero_summary,
            zero_air: zero_air_value.clone(),
            differs,
            station_note,
            truing_label,
        },
    ))
}

fn nearby(shot: &Shot, range_m: f64, step: f64, wind_step: f64, angular: &str) -> Value {
    let mut items = Vec::new();
    for (label, range) in [("minus", range_m - step), ("plus", range_m + step)] {
        if range <= 0.0 {
            continue;
        }
        if let Ok(solution) = holdover_core::solve(shot, range) {
            if let Some(point) = solution.points.first() {
                items.push(json!({
                    "kind": "range",
                    "label": label,
                    "range_m": range,
                    "elevation": hold_json(&point.elevation, angular),
                    "windage": hold_json(&point.windage, angular),
                }));
            }
        }
    }
    let mut wind_shot = shot.clone();
    let base = wind_shot.wind.speed_mps;
    for (label, speed) in [
        ("slower", (base - wind_step).max(0.0)),
        ("faster", base + wind_step),
    ] {
        wind_shot.wind.speed_mps = speed;
        if let Ok(solution) = holdover_core::solve(&wind_shot, range_m) {
            if let Some(point) = solution.points.first() {
                items.push(json!({
                    "kind": "wind",
                    "label": label,
                    "speed_mps": speed,
                    "elevation": hold_json(&point.elevation, angular),
                    "windage": hold_json(&point.windage, angular),
                }));
            }
        }
    }
    json!(items)
}

pub(super) fn wind_brackets(body: &Value) -> Result<Vec<(String, f64)>, String> {
    let raw = body
        .get("brackets")
        .and_then(|v| v.as_str())
        .unwrap_or("2 m/s, 4 m/s, 6 m/s");
    let unit = body
        .get("bracket_unit")
        .and_then(|v| v.as_str())
        .unwrap_or("mps");
    let mut out = Vec::new();
    for part in raw.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let speed =
            parse_quantity(part, Dimension::Velocity, Some(unit)).map_err(|err| err.to_string())?;
        out.push((pretty_phrase(part), speed));
    }
    if out.len() > 6 {
        return Err("use at most six wind brackets".into());
    }
    Ok(out)
}

fn wind_of(body: &Value) -> Result<Wind, String> {
    let speed_text = field_text(body, "wind_speed");
    let speed = if speed_text.trim().is_empty() {
        0.0
    } else {
        qty(body, "wind_speed", Dimension::Velocity, "mps")?
    };
    let direction = body
        .get("wind_direction")
        .and_then(|v| v.as_str())
        .unwrap_or("12oc");
    let from_clock_rad = if direction.trim().is_empty() {
        0.0
    } else {
        parse_wind_direction(direction).map_err(|err| err.to_string())?
    };
    Ok(Wind {
        speed_mps: speed,
        from_clock_rad,
    })
}

fn effects_of(body: &Value) -> Effects {
    let effects = body.get("effects").cloned().unwrap_or(json!({}));
    Effects {
        incline: effects
            .get("incline")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        spin_drift: effects
            .get("spin_drift")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        coriolis: effects
            .get("coriolis")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        cant: effects
            .get("cant")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        aerodynamic_jump: effects
            .get("aerodynamic_jump")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    }
}

fn twist_of(rifle: &Value) -> Result<Option<Twist>, String> {
    let text = rifle
        .get("twist_text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return Ok(None);
    }
    let hand = rifle
        .get("twist_hand")
        .and_then(|v| v.as_str())
        .unwrap_or("right");
    let text = if hand == "left"
        && !text.to_lowercase().contains("lh")
        && !text.to_lowercase().contains("left")
    {
        format!("LH {text}")
    } else {
        text
    };
    let mut twist = parse_twist(&text).map_err(|err| err.to_string())?;
    twist.hand = if hand == "left" {
        TwistHand::Left
    } else {
        twist.hand
    };
    Ok(Some(twist))
}

fn apply_truing(shot: &mut Shot, profile: &Value) -> String {
    let Some(active) = profile
        .get("truing")
        .and_then(|value| value.get("active"))
        .filter(|value| value.is_object())
    else {
        return "Not trued".into();
    };
    if let Some(mv) = active.get("mv_mps").and_then(|value| value.as_f64()) {
        shot.mv_mps = mv;
    }
    if let Some(scales) = active.get("cd_scales").and_then(|value| value.as_array()) {
        shot.cd_scales = scales.iter().filter_map(scale_of).collect();
    }
    if let Some(factor) = active
        .get("tracking_factor")
        .and_then(|value| value.as_f64())
    {
        if let Some(click) = shot.click.as_mut() {
            click.tracking_factor = factor;
        }
    }
    active
        .get("label")
        .and_then(|value| value.as_str())
        .unwrap_or("Trued")
        .to_string()
}

fn scale_of(value: &Value) -> Option<CdScale> {
    Some(CdScale {
        mach_min: value.get("mach_min")?.as_f64()?,
        mach_max: value.get("mach_max")?.as_f64()?,
        multiplier: value.get("multiplier")?.as_f64()?,
    })
}

pub(super) fn lead_of(
    shot: &Shot,
    body: &Value,
    range_m: f64,
    point: &TrajectoryPoint,
    angular: &str,
    length_unit: &str,
) -> Result<Value, String> {
    if body.get("target_speed").is_none() {
        return Ok(Value::Null);
    }
    let speed = qty(body, "target_speed", Dimension::Velocity, "mps")?;
    if speed <= 0.0 {
        return Ok(Value::Null);
    }
    let direction_text = field_text(body, "target_direction");
    let direction = parse_wind_direction(if direction_text.trim().is_empty() {
        "3oc"
    } else {
        direction_text.as_str()
    })
    .map_err(|err| err.to_string())?;
    let reaction = body
        .get("reaction_s")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    let solved = lead(shot, range_m, speed, direction, reaction).map_err(|err| err.to_string())?;
    let combined = combine_offsets(
        point.windage.rad.tan() * solved.impact_range_m,
        solved.lead_m + solved.reaction_lead_m,
        solved.impact_range_m,
        false,
        shot.click.as_ref(),
    );
    Ok(json!({
        "lead_m": solved.lead_m,
        "lead_display": shown(solved.lead_m.abs(), "cm"),
        "reaction_lead_m": solved.reaction_lead_m,
        "reaction_s": reaction,
        "reaction_note": "Reaction time is your assumption. It is added only when you enter one.",
        "tof_s": solved.tof_s,
        "impact_range_m": solved.impact_range_m,
        "impact_range_display": shown(solved.impact_range_m, length_unit),
        "length_unit": length_unit,
        "iterations": solved.iterations,
        "mrad": solved.lead.mrad,
        "moa": solved.lead.moa,
        "cm": solved.lead_m * 100.0,
        "lead": hold_json(&solved.with_reaction, angular),
        "flight_lead": hold_json(&solved.lead, angular),
        "combined": hold_json(&combined, angular),
        "outline": lead_outline(body),
        "target": lead_target_doc(body),
    }))
}

fn lead_outline(body: &Value) -> &'static str {
    match body.get("lead_target").and_then(|value| value.as_str()) {
        Some(id) if !id.is_empty() && holdover_core::target_by_id(id).is_some() => {
            "The selected target is drawn at the impact range. Placeholder outlines are marked."
        }
        _ => "A target outline is not drawn. This is the numeric lead.",
    }
}

pub(super) fn lead_target_doc(body: &Value) -> Value {
    let Some(id) = body.get("lead_target").and_then(|value| value.as_str()) else {
        return Value::Null;
    };
    let Some(mut doc) = holdover_core::target_by_id(id) else {
        return Value::Null;
    };
    if body.get("facing").and_then(|value| value.as_str()) == Some("right") {
        doc.paths = holdover_core::mirror_paths(&doc.paths);
    }
    holdover_core::target_json(&doc)
}
