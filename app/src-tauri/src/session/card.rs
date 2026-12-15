use holdover_core::{
    card_page, parse_quantity, print_sheet_css, render_card_pdf, scale_bar_mm, table, CardSheet,
    Dimension, Shot, Solution, TableSpec, Wind,
};
use serde_json::{json, Value};

use crate::store::Store;

use super::shot::{build_shot, wind_brackets};
use super::{card_number, edition_label, hold_json, pretty_phrase, pretty_unit, qty, shown};

pub fn range_card(store: &Store, body: &Value) -> Result<Value, String> {
    let (mut shot, meta) = build_shot(store, body)?;
    // The elevation column is the no-wind hold. Wind brackets are crosswinds.
    shot.wind = Wind {
        speed_mps: 0.0,
        from_clock_rad: 0.0,
    };
    let start = qty(body, "from", Dimension::Length, "m")?;
    let end = qty(body, "to", Dimension::Length, "m")?;
    let step = qty(body, "step", Dimension::Length, "m")?;
    if step <= 0.0 || end < start {
        return Err("the card needs a positive step and an end at or after the start".into());
    }
    let rows_guess = ((end - start) / step).floor() as i32;
    if rows_guess > 80 {
        return Err("a card can have at most 80 rows".into());
    }
    let brackets = wind_brackets(body)?;
    let base = table(
        &shot,
        TableSpec {
            start_m: start,
            end_m: end,
            step_m: step,
        },
    )
    .map_err(|err| err.to_string())?;
    let mut wind_columns = Vec::new();
    for (label, speed) in &brackets {
        shot.wind = Wind {
            speed_mps: *speed,
            from_clock_rad: std::f64::consts::FRAC_PI_2 * 3.0,
        };
        let solved = table(
            &shot,
            TableSpec {
                start_m: start,
                end_m: end,
                step_m: step,
            },
        )
        .map_err(|err| err.to_string())?;
        wind_columns.push((label.clone(), solved));
    }
    let units = store.units()?;
    let length_unit = if body
        .get("pinned_metric")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        "m"
    } else {
        units.length.as_str()
    };
    let angular = body
        .get("angular")
        .and_then(|v| v.as_str())
        .unwrap_or(units.angular.as_str());
    let page_id = body.get("page").and_then(|v| v.as_str()).unwrap_or("a4");
    let page = card_page(page_id).ok_or_else(|| format!("unknown card size {page_id}"))?;
    let conditions = condition_tables(&shot, body, start, end, step)?;
    let condition_labels: Vec<String> = conditions.iter().map(|(label, _)| label.clone()).collect();
    let mut rows = Vec::new();
    for (index, point) in base.points.iter().enumerate() {
        let mut winds = Vec::new();
        for (label, solved) in &wind_columns {
            if let Some(wind_point) = solved.points.get(index) {
                winds.push(json!({
                    "label": label,
                    "windage": hold_json(&wind_point.windage, angular),
                    "windage_m": wind_point.windage_m,
                }));
            }
        }
        let mut condition_holds = Vec::new();
        for (label, solved) in &conditions {
            if let Some(condition_point) = solved.points.get(index) {
                condition_holds.push(json!({
                    "label": label,
                    "elevation": hold_json(&condition_point.elevation, angular),
                }));
            }
        }
        rows.push(json!({
            "range_m": point.range_m,
            "range_display": shown(point.range_m, length_unit),
            "elevation": hold_json(&point.elevation, angular),
            "drop_display": shown(point.drop_m.abs(), if length_unit == "m" { "cm" } else { "in" }),
            "velocity_display": shown(point.velocity_mps, &units.velocity),
            "energy_display": shown(point.energy_j, &units.energy),
            "tof_s": point.tof_s,
            "mach": point.mach,
            "winds": winds,
            "conditions": condition_holds,
        }));
    }
    Ok(json!({
        "profile_label": meta.profile_label,
        "zero_summary": meta.zero_summary,
        "length_unit": length_unit,
        "angular": angular,
        "velocity_unit": units.velocity,
        "energy_unit": units.energy,
        "rows": rows,
        "brackets": brackets.iter().map(|(label, _)| label).collect::<Vec<_>>(),
        "disclaimer": holdover_core::DISCLAIMER,
        "footer": "Predicted values; confirm with live fire.",
        "effects": body.get("effects").cloned().unwrap_or(json!({})),
        "truing": meta.truing_label,
        "date": edition_label(body),
        "page": {
            "id": page.id,
            "name": page.name,
            "width_mm": page.width_mm,
            "height_mm": page.height_mm,
        },
        "scale_bar_mm": scale_bar_mm(page),
        "scale_bar_label": if scale_bar_mm(page) >= 100.0 { "10 cm" } else { "5 cm" },
        "print_css": print_sheet_css(page),
        "conditions": condition_labels,
        "csv": card_csv(&rows, &brackets, angular, length_unit),
    }))
}

pub fn card_pdf_bytes(store: &Store, body: &Value) -> Result<Vec<u8>, String> {
    let mut owned = body.clone();
    if owned.get("page").and_then(|value| value.as_str()).is_none() {
        owned["page"] = json!(store.paper_id()?);
    }
    let page_id = owned
        .get("page")
        .and_then(|value| value.as_str())
        .unwrap_or("a4")
        .to_string();
    let card = range_card(store, &owned)?;
    let page = card_page(&page_id).ok_or_else(|| format!("unknown card size {page_id}"))?;
    store.remember_paper(&page_id)?;
    Ok(render_card_pdf(page, &sheet_from_card(&card)))
}

fn sheet_from_card(card: &Value) -> CardSheet {
    let mut headers = vec![
        "Range".to_string(),
        "Elevation".to_string(),
        "Drop".to_string(),
        "Velocity".to_string(),
        "Energy".to_string(),
        "TOF".to_string(),
        "Mach".to_string(),
    ];
    if let Some(brackets) = card.get("brackets").and_then(|value| value.as_array()) {
        for label in brackets {
            headers.push(label.as_str().unwrap_or("Wind").to_string());
        }
    }
    if let Some(conditions) = card.get("conditions").and_then(|value| value.as_array()) {
        for label in conditions {
            headers.push(label.as_str().unwrap_or("Temp").to_string());
        }
    }
    let length = card["length_unit"].as_str().unwrap_or("");
    let mut rows = Vec::new();
    if let Some(source) = card.get("rows").and_then(|value| value.as_array()) {
        for row in source {
            let mut cells = vec![
                format!("{} {length}", row["range_display"].as_str().unwrap_or("")),
                hold_cell(&row["elevation"]),
                row["drop_display"].as_str().unwrap_or("").to_string(),
                row["velocity_display"].as_str().unwrap_or("").to_string(),
                row["energy_display"].as_str().unwrap_or("").to_string(),
                format!("{:.3}", row["tof_s"].as_f64().unwrap_or(0.0)),
                format!("{:.2}", row["mach"].as_f64().unwrap_or(0.0)),
            ];
            if let Some(winds) = row.get("winds").and_then(|value| value.as_array()) {
                for wind in winds {
                    cells.push(hold_cell(&wind["windage"]));
                }
            }
            if let Some(conditions) = row.get("conditions").and_then(|value| value.as_array()) {
                for condition in conditions {
                    cells.push(hold_cell(&condition["elevation"]));
                }
            }
            rows.push(cells);
        }
    }
    let label = card["scale_bar_label"].as_str().unwrap_or("10 cm");
    CardSheet {
        title: card["profile_label"]
            .as_str()
            .unwrap_or("Range card")
            .to_string(),
        subtitle: card["zero_summary"].as_str().unwrap_or("").to_string(),
        meta: vec![
            format!(
                "Truing: {} · {}",
                card["truing"].as_str().unwrap_or(""),
                card["date"].as_str().unwrap_or("")
            ),
            format!("No-wind elevation. Crosswind brackets from 9 o'clock. Scale bar {label}."),
        ],
        headers,
        rows,
        footer: card["footer"]
            .as_str()
            .unwrap_or("Predicted values; confirm with live fire.")
            .to_string(),
        disclaimer: card["disclaimer"].as_str().unwrap_or("").to_string(),
        scale_label: label.to_string(),
    }
}

fn hold_cell(hold: &Value) -> String {
    format!(
        "{} {}",
        hold["direction"].as_str().unwrap_or(""),
        hold["primary"].as_str().unwrap_or("")
    )
}

fn condition_tables(
    shot: &Shot,
    body: &Value,
    start: f64,
    end: f64,
    step: f64,
) -> Result<Vec<(String, Solution)>, String> {
    let text = body
        .get("conditions")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if out.len() >= 4 {
            return Err("a card can have at most four extra temperatures".into());
        }
        let temperature = parse_quantity(part, Dimension::Temperature, Some("C"))
            .map_err(|err| err.to_string())?;
        let mut trial = shot.clone();
        trial.atmosphere.temperature_c = temperature;
        trial.wind = Wind::default();
        let solved = table(
            &trial,
            TableSpec {
                start_m: start,
                end_m: end,
                step_m: step,
            },
        )
        .map_err(|err| err.to_string())?;
        out.push((part.to_string(), solved));
    }
    Ok(out)
}

fn card_csv(
    rows: &[Value],
    brackets: &[(String, f64)],
    angular: &str,
    length_unit: &str,
) -> String {
    let length_label = pretty_unit(length_unit);
    let angular_label = pretty_unit(angular);
    let mut header = format!("Range ({length_label}),Elevation ({angular_label})");
    for (label, _) in brackets {
        header.push_str(&format!(",Wind {} ({angular_label})", pretty_phrase(label)));
    }
    header.push('\n');
    for row in rows {
        let range = row["range_display"].as_str().unwrap_or("");
        let elevation = card_number(&row["elevation"], angular);
        header.push_str(&format!("{range},{elevation}"));
        if let Some(winds) = row.get("winds").and_then(|value| value.as_array()) {
            for wind in winds {
                header.push(',');
                header.push_str(&card_number(&wind["windage"], angular));
            }
        }
        header.push('\n');
    }
    header
}
