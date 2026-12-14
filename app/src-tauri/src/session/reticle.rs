use holdover_core::{card_page, Dimension};
use serde_json::{json, Value};

use crate::store::Store;

use super::qty;

pub fn reticle_scene(store: &Store, body: &Value) -> Result<Value, String> {
    use holdover_core::{
        generic_by_id, marks_true_mrad, parse_reticle, sfp_warning, subtension_factor, to_mrad,
        Eyepiece, FocalPlane, ReticleUnit,
    };
    let mut reticle = if body.get("reticle").is_some() {
        parse_reticle(&body["reticle"]).map_err(|err| err.to_string())?
    } else {
        let id = body
            .get("reticle_id")
            .and_then(|value| value.as_str())
            .unwrap_or("generic-mil-dot");
        if let Some(found) = store
            .live_bodies("reticle")
            .ok()
            .and_then(|rows| rows.into_iter().find(|row| row["id"].as_str() == Some(id)))
        {
            parse_reticle(&found).map_err(|err| err.to_string())?
        } else {
            generic_by_id(id).ok_or_else(|| format!("unknown reticle {id}"))?
        }
    };
    if let Some(focal) = body.get("focal_plane").and_then(|value| value.as_str()) {
        reticle.focal_plane = if focal == "sfp" {
            FocalPlane::Sfp
        } else {
            FocalPlane::Ffp
        };
    }
    if let Some(calibrated) = body
        .get("calibrated_magnification")
        .and_then(|value| value.as_f64())
    {
        reticle.calibrated_magnification = calibrated;
    }
    let magnification = body
        .get("magnification")
        .and_then(|value| value.as_f64())
        .unwrap_or(10.0);
    let fov = body
        .get("apparent_fov_deg")
        .and_then(|value| value.as_f64())
        .unwrap_or(holdover_core::DEFAULT_APPARENT_FOV_DEG);
    let viewport = body
        .get("viewport_px")
        .and_then(|value| value.as_f64())
        .unwrap_or(1000.0);
    let factor = subtension_factor(
        reticle.focal_plane,
        reticle.calibrated_magnification,
        magnification,
    )
    .map_err(|err| err.to_string())?;
    let marks = marks_true_mrad(&reticle, magnification).map_err(|err| err.to_string())?;
    let eye = Eyepiece {
        magnification,
        apparent_fov_deg: fov,
        viewport_px: viewport,
    };
    let px_per_mrad = eye.px_per_mrad().map_err(|err| err.to_string())?;
    let range_m = if body.get("range").is_some() {
        qty(body, "range", Dimension::Length, "m")?
    } else {
        body.get("range_m")
            .and_then(|value| value.as_f64())
            .unwrap_or(100.0)
    };
    let cm = holdover_core::cm_per_mrad(range_m).map_err(|err| err.to_string())?;
    let elevation = body
        .get("elevation_mrad")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    let windage = body
        .get("windage_mrad")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    let lead_mrad = body
        .get("lead_mrad")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    let target_id = body
        .get("target_id")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let geometry = if target_id.is_empty() {
        Value::Null
    } else if let Some(mut doc) = holdover_core::target_by_id(target_id) {
        if body.get("facing").and_then(|value| value.as_str()) == Some("right") {
            doc.paths = holdover_core::mirror_paths(&doc.paths);
        }
        holdover_core::target_json(&doc)
    } else if let Ok(saved) = store.saved_target(target_id) {
        saved
    } else {
        return Err(format!("unknown target {target_id}"));
    };
    let unit = match reticle.unit {
        ReticleUnit::Mrad => "mrad",
        ReticleUnit::Moa => "MOA",
    };
    Ok(json!({
        "px_per_mrad": px_per_mrad,
        "viewport_px": viewport,
        "sfp_factor": factor,
        "sfp_warning": sfp_warning(&reticle, magnification),
        "focal_plane": match reticle.focal_plane {
            FocalPlane::Ffp => "ffp",
            FocalPlane::Sfp => "sfp",
        },
        "unit": unit,
        "calibrated_magnification": reticle.calibrated_magnification,
        "magnification": magnification,
        "nominal_one_true_mrad": to_mrad(1.0, reticle.unit) * factor,
        "elements": marks,
        "target": geometry,
        "cm_per_mrad": cm,
        "range_m": range_m,
        "aim_mrad": {
            "x": -(windage + lead_mrad),
            "y": -elevation,
        },
        "elevation_mrad": elevation,
        "windage_mrad": windage,
        "lead_mrad": lead_mrad,
    }))
}

pub fn target_pdf_bytes(
    store: &Store,
    body: &Value,
) -> Result<holdover_core::PrintedTarget, String> {
    let id = body
        .get("target_id")
        .and_then(|value| value.as_str())
        .unwrap_or("sjf-algfigur");
    let mut doc = if let Some(found) = holdover_core::target_by_id(id) {
        found
    } else {
        let saved = store.saved_target(id)?;
        serde_json::from_value(saved).map_err(|err| err.to_string())?
    };
    if body
        .get("geometry_override")
        .and_then(|value| value.as_bool())
        == Some(true)
    {
        if let Some(rows) = body.get("paths").and_then(|value| value.as_array()) {
            doc.paths = rows.iter().filter_map(pdf_path).collect();
        }
        if let Some(rings) = body.get("rings_cm").and_then(|value| value.as_array()) {
            doc.rings = rings
                .iter()
                .filter_map(|value| value.as_f64())
                .filter(|diameter| *diameter > 0.0)
                .map(|diameter| holdover_core::RingDoc {
                    diameter_cm: diameter,
                    label_primary: String::new(),
                    label_alt: String::new(),
                    points_primary: None,
                    points_alt: None,
                    verified: true,
                })
                .collect();
        }
    } else {
        if body.get("facing").and_then(|value| value.as_str()) == Some("right") {
            doc.paths = holdover_core::mirror_paths(&doc.paths);
        }
        let show_silhouette = body
            .get("show_silhouette")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !show_silhouette {
            doc.paths.retain(|path| path.role != "silhouette");
        }
    }
    let page_id = body
        .get("page")
        .and_then(|value| value.as_str())
        .unwrap_or("a4");
    let page = card_page(page_id).ok_or_else(|| format!("unknown page {page_id}"))?;
    let notes = body
        .get("notes")
        .and_then(|value| value.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.as_str().map(|text| text.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let (width, height) = holdover_core::bounds_cm(&doc);
    let paths = doc
        .paths
        .iter()
        .map(|path| holdover_core::TargetPath {
            points: path
                .points
                .iter()
                .map(|point| (point[0], point[1]))
                .collect(),
            closed: path.closed,
            dashed: path.placeholder,
        })
        .collect();
    let sheet = holdover_core::TargetPrint {
        page_width_mm: page.width_mm,
        page_height_mm: page.height_mm,
        title: doc.name.clone(),
        notes,
        rings_cm: doc.rings.iter().map(|ring| ring.diameter_cm).collect(),
        paths,
        cell_cm: doc.cell_cm,
        span_cm: (width, height),
    };
    Ok(holdover_core::render_target_pdf(&sheet))
}

fn pdf_path(value: &Value) -> Option<holdover_core::PathDoc> {
    let points = value.get("points")?.as_array()?;
    let parsed = points
        .iter()
        .filter_map(|point| {
            let pair = point.as_array()?;
            Some([pair.first()?.as_f64()?, pair.get(1)?.as_f64()?])
        })
        .collect::<Vec<_>>();
    if parsed.is_empty() {
        return None;
    }
    Some(holdover_core::PathDoc {
        role: "print".into(),
        points: parsed,
        placeholder: value
            .get("dashed")
            .and_then(|flag| flag.as_bool())
            .unwrap_or(true),
        for_scoring: false,
        closed: value
            .get("closed")
            .and_then(|flag| flag.as_bool())
            .unwrap_or(true),
    })
}
