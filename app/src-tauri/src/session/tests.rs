use super::*;
use crate::store::Store;
use uuid::Uuid;

fn store() -> Store {
    let path = std::env::temp_dir().join(format!(
        "holdover-session-{}-{}.db",
        std::process::id(),
        Uuid::new_v4()
    ));
    let store = Store::open(&path).unwrap();
    let id = store.seed_example().unwrap();
    store.set_active(&id).unwrap();
    store
}

#[test]
fn example_at_300_m_matches_the_oracle_when_spin_drift_is_off() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    let body = json!({
        "profile_id": id,
        "range": {"text": "300 m", "unit": "m"},
        "wind_speed": {"text": "0 mps", "unit": "mps"},
        "wind_direction": "12oc",
        "inclination": {"text": "0 deg", "unit": "deg"},
        "current_air": {
            "temperature": {"text": "15 C", "unit": "C"},
            "pressure": {"text": "1013.25 hPa", "unit": "hPa"},
            "pressure_kind": "station",
            "humidity": "0%",
            "altitude": {"text": "0 m", "unit": "m"}
        },
        "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false},
        "angular": "mrad",
        "range_step": {"text": "10 m", "unit": "m"},
        "wind_step": {"text": "1 mps", "unit": "mps"}
    });
    let solved = solve(&store, &body).unwrap();
    let mrad = solved["elevation"]["mrad"].as_f64().unwrap();
    assert!((mrad - 1.6097).abs() < 0.002, "{mrad}");
    assert!(solved["elevation"]["clicks"].as_i64().unwrap() > 0);
    let zero_text = store.profile_bundle(&id).unwrap()["zero_air"]["temperature_text"]
        .as_str()
        .unwrap()
        .to_string();
    let warm = json!({
        "profile_id": id,
        "range": {"text": "300 m", "unit": "m"},
        "wind_speed": {"text": "0 mps", "unit": "mps"},
        "wind_direction": "12oc",
        "inclination": {"text": "0 deg", "unit": "deg"},
        "current_air": {
            "temperature": {"text": "30 C", "unit": "C"},
            "pressure": {"text": "1013.25 hPa", "unit": "hPa"},
            "pressure_kind": "station",
            "humidity": "0%",
            "altitude": {"text": "0 m", "unit": "m"}
        },
        "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
    });
    let warm_solve = solve(&store, &warm).unwrap();
    assert!(warm_solve["current_differs"].as_bool().unwrap());
    let zero_after = store.profile_bundle(&id).unwrap()["zero_air"]["temperature_text"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(zero_after, zero_text);
    assert!((warm_solve["elevation"]["mrad"].as_f64().unwrap() - mrad).abs() > 1e-6);

    let mut moa = body.clone();
    moa["angular"] = json!("MOA");
    moa["wind_speed"] = json!({"text": "10 mps", "unit": "mps"});
    let labelled = solve(&store, &moa).unwrap();
    assert!(
        labelled["elevation"]["primary"]
            .as_str()
            .unwrap()
            .contains("MOA"),
        "{}",
        labelled["elevation"]["primary"]
    );
    let card = range_card(
        &store,
        &json!({
            "profile_id": id,
            "from": {"text": "300 m", "unit": "m"},
            "to": {"text": "300 m", "unit": "m"},
            "step": {"text": "300 m", "unit": "m"},
            "brackets": "4 mps",
            "wind_speed": {"text": "10 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "inclination": {"text": "0 deg", "unit": "deg"},
            "current_air": body["current_air"],
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false},
            "angular": "mrad"
        }),
    )
    .unwrap();
    let card_mrad = card["rows"][0]["elevation"]["mrad"].as_f64().unwrap();
    assert!((card_mrad - mrad).abs() < 0.002, "{card_mrad} vs {mrad}");
}

#[test]
fn chart_axes_follow_the_preset_and_include_zero() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    let plotted = chart(
        &store,
        &json!({
            "profile_ids": [id],
            "from": {"text": "0 m", "unit": "m"},
            "to": {"text": "300 m", "unit": "m"},
            "step": {"text": "100 m", "unit": "m"},
            "wind_speed": {"text": "3 mps", "unit": "mps"},
            "wind_direction": "9oc",
            "inclination": {"text": "0 deg", "unit": "deg"},
            "current_air": {
                "temperature": {"text": "15 C", "unit": "C"},
                "pressure": {"text": "1013.25 hPa", "unit": "hPa"},
                "pressure_kind": "station",
                "humidity": "0%",
                "altitude": {"text": "0 m", "unit": "m"}
            },
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false},
            "angular": "MOA"
        }),
    )
    .unwrap();
    assert_eq!(plotted["x"]["unit"], "m");
    assert_eq!(plotted["drop"]["unit"], "cm");
    assert_eq!(plotted["wind"]["unit"], "MOA");
    assert_eq!(plotted["x"]["step"].as_f64().unwrap(), 50.0);
    let x_labels = plotted["x"]["labels"].as_array().unwrap();
    assert!(x_labels.iter().any(|label| label == "0"));
    assert!(x_labels.iter().any(|label| label == "300"));
    assert!(plotted["drop"]["axis"]["labels"]
        .as_array()
        .unwrap()
        .iter()
        .any(|label| label == "0"));
    assert!(plotted["wind"]["axis"]["labels"]
        .as_array()
        .unwrap()
        .iter()
        .any(|label| label == "0"));
    let points = plotted["series"][0]["points"].as_array().unwrap();
    assert!(points.len() >= 3);
    assert!(!plotted["series"][0]["label"].as_str().unwrap().is_empty());
    let last_wind = points.last().unwrap()["windage"].as_f64().unwrap();
    assert!(last_wind.abs() > 0.0, "{last_wind}");
}

fn air() -> Value {
    json!({
        "temperature": {"text": "15 C", "unit": "C"},
        "pressure": {"text": "1013.25 hPa", "unit": "hPa"},
        "pressure_kind": "station",
        "humidity": "0%",
        "altitude": {"text": "0 m", "unit": "m"}
    })
}

#[test]
fn card_scale_bar_truing_confirm_and_chrono_keep_every_shot() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    let card = range_card(
        &store,
        &json!({
            "profile_id": id,
            "from": {"text": "100 m", "unit": "m"},
            "to": {"text": "100 m", "unit": "m"},
            "step": {"text": "100 m", "unit": "m"},
            "brackets": "2 mps",
            "page": "a4",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    assert_eq!(card["scale_bar_mm"], 100.0);
    assert_eq!(card["scale_bar_label"], "10 cm");
    assert_eq!(card["page"]["width_mm"], 210.0);
    let print_css = card["print_css"].as_str().unwrap();
    assert!(
        print_css.contains("@page { size: 210mm 297mm; margin: 10mm; }"),
        "{print_css}"
    );
    assert!(
        print_css.contains("width: 100mm !important;"),
        "{print_css}"
    );
    assert!(!print_css.contains("px"), "{print_css}");
    assert!(card["csv"].as_str().unwrap().contains("Range (m)"));
    let compact = range_card(
        &store,
        &json!({
            "profile_id": id,
            "from": {"text": "100 m", "unit": "m"},
            "to": {"text": "100 m", "unit": "m"},
            "step": {"text": "100 m", "unit": "m"},
            "page": "compact",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false}
        }),
    )
    .unwrap();
    assert_eq!(compact["scale_bar_mm"], 50.0);

    let solved = solve(
        &store,
        &json!({
            "profile_id": id,
            "range": {"text": "400 m", "unit": "m"},
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "inclination": {"text": "0 deg", "unit": "deg"},
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false},
            "angular": "mrad"
        }),
    )
    .unwrap();
    let observed = solved["elevation"]["mrad"].as_f64().unwrap() + 0.4;
    let request = json!({
        "profile_id": id,
        "kind": "mv",
        "observe_range": {"text": "400 m", "unit": "m"},
        "observe_elevation": {"text": format!("{observed} mrad"), "unit": "mrad"},
        "shots": 5,
        "group_text": "6 cm",
        "current_air": air(),
        "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
    });
    let mut preview = request.clone();
    preview["confirm"] = json!(false);
    let preview = truing(&store, &preview).unwrap();
    assert_eq!(preview["applied"], false);
    assert!(preview["detail"]["guidance"]
        .as_str()
        .unwrap()
        .contains("transonic"));
    let unchanged = store.profile_bundle(&id).unwrap()["load"]["mv_mps"]
        .as_f64()
        .unwrap();
    assert!((unchanged - 800.0).abs() < 1e-6);
    let mut apply = request.clone();
    apply["confirm"] = json!(true);
    let applied = truing(&store, &apply).unwrap();
    assert_eq!(applied["applied"], true);
    let again = solve(
        &store,
        &json!({
            "profile_id": id,
            "range": {"text": "400 m", "unit": "m"},
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "inclination": {"text": "0 deg", "unit": "deg"},
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    assert!(
        (again["elevation"]["mrad"].as_f64().unwrap() - observed).abs() < 0.02,
        "{}",
        again["elevation"]["mrad"]
    );
    assert_ne!(again["truing"], "Not trued");

    let load_id = store.profile_bundle(&id).unwrap()["load"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let stats = chrono_session(
        &store,
        &json!({
            "op": "stats",
            "shots": "800, 800, 800, 800, 800, 800, 800, 900 mps"
        }),
    )
    .unwrap();
    assert!((stats["mean_mps"].as_f64().unwrap() - 812.5).abs() < 1e-6);
    assert_eq!(stats["outliers"][0], 7);
    let saved = chrono_session(
        &store,
        &json!({
            "op": "save",
            "confirm": true,
            "load_id": load_id,
            "label": "Bench",
            "shots": "800 mps, 802 mps",
            "temperature": {"text": "15 C", "unit": "C"}
        }),
    )
    .unwrap();
    assert_eq!(saved["saved"], true);
    let zone = point_blank(
        &store,
        &json!({
            "profile_id": id,
            "zone": {"text": "10 cm", "unit": "cm"},
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    let near = zone["near_m"].as_f64().unwrap();
    let zero = zone["optimal_zero_m"].as_f64().unwrap();
    let far = zone["far_m"].as_f64().unwrap();
    assert!(near < zero && zero < far, "{near} {zero} {far}");
    assert!(zone["near_zero_m"].as_f64().unwrap() > 1.0);
    assert!(zone["far_zero_m"].as_f64().unwrap() > zone["near_zero_m"].as_f64().unwrap());
    assert!(zone["x"]["labels"].as_array().unwrap().len() > 2);
    assert!(!zone["y"]["unit"].as_str().unwrap().is_empty());
    let fixed = point_blank(
        &store,
        &json!({
            "profile_id": id,
            "mode": "fixed",
            "zero": {"text": "100 m", "unit": "m"},
            "zone": {"text": "10 cm", "unit": "cm"},
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    assert_eq!(fixed["mode"], "fixed");
    assert!((fixed["far_zero_m"].as_f64().unwrap() - 100.0).abs() < 2.0);
    let pending = apply_zero(
        &store,
        &json!({
            "profile_id": id,
            "zone": {"text": "10 cm", "unit": "cm"},
            "confirm": false,
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    assert_eq!(pending["applied"], false);
    let still = store.profile_bundle(&id).unwrap()["profile"]["zero_range_m"]
        .as_f64()
        .unwrap();
    assert!((still - 100.0).abs() < 1e-6);

    let mut right = json!({
        "profile_id": id,
        "range": {"text": "80 m", "unit": "m"},
        "wind_speed": {"text": "0 mps", "unit": "mps"},
        "wind_direction": "12oc",
        "inclination": {"text": "0 deg", "unit": "deg"},
        "current_air": air(),
        "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false},
        "target_speed": {"text": "5.3 mps", "unit": "mps"},
        "target_direction": "3oc",
        "reaction_s": 0.0,
        "angular": "mrad"
    });
    let to_the_right = solve(&store, &right).unwrap();
    let lead = &to_the_right["lead"];
    assert!(lead["mrad"].as_f64().unwrap().abs() > 0.2, "{lead}");
    assert!(lead["moa"].as_f64().unwrap().abs() > lead["mrad"].as_f64().unwrap().abs());
    assert!(lead["cm"].as_f64().unwrap().abs() > 1.0);
    assert!(lead["tof_s"].as_f64().unwrap() > 0.0);
    assert!(lead["outline"].as_str().unwrap().contains("not drawn"));
    right["target_direction"] = json!("9oc");
    let to_the_left = solve(&store, &right).unwrap();
    assert!(
        to_the_left["lead"]["mrad"].as_f64().unwrap()
            * to_the_right["lead"]["mrad"].as_f64().unwrap()
            < 0.0
    );
    right["target_speed"] = json!({"text": "2 mps", "unit": "mps"});
    right["target_direction"] = json!("3oc");
    let slower = solve(&store, &right).unwrap();
    assert!(
        slower["lead"]["mrad"].as_f64().unwrap().abs()
            < to_the_right["lead"]["mrad"].as_f64().unwrap().abs()
    );
}

#[test]
fn letter_pdf_page_is_612_by_792_and_the_bar_is_283_46_pt() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    let bytes = card_pdf_bytes(
        &store,
        &json!({
            "profile_id": id,
            "from": {"text": "100 m", "unit": "m"},
            "to": {"text": "200 m", "unit": "m"},
            "step": {"text": "100 m", "unit": "m"},
            "page": "letter",
            "brackets": "2 mps",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    assert!(bytes.starts_with(b"%PDF-1.4"));
    let text = String::from_utf8_lossy(&bytes);
    let marker = "/MediaBox [0 0 ";
    let start = text.find(marker).unwrap() + marker.len();
    let end = text[start..].find(']').unwrap();
    let nums: Vec<f64> = text[start..start + end]
        .split_whitespace()
        .map(|part| part.parse().unwrap())
        .collect();
    assert!((nums[0] - 612.0).abs() < 0.01, "{}", nums[0]);
    assert!((nums[1] - 792.0).abs() < 0.01, "{}", nums[1]);
    let bar = text.find("% HOLDOVER_SCALE_BAR ").unwrap() + "% HOLDOVER_SCALE_BAR ".len();
    let bar_end = text[bar..].find('\n').unwrap();
    let commented: f64 = text[bar..bar + bar_end].trim().parse().unwrap();
    assert!((commented - 283.46).abs() < 0.01, "{commented}");
    let drawn: f64 = text[bar + bar_end..]
        .split(" re")
        .next()
        .unwrap()
        .split_whitespace()
        .filter_map(|token| token.parse().ok())
        .nth_back(1)
        .unwrap();
    assert!((drawn - 283.46).abs() < 0.01, "{drawn}");
    assert_eq!(store.paper_id().unwrap(), "letter");

    store
        .set_preferences(&json!({"preset": "metric", "paper": "a6"}))
        .unwrap();
    assert_eq!(store.paper_id().unwrap(), "a6");
    let compact = card_pdf_bytes(
        &store,
        &json!({
            "profile_id": id,
            "from": {"text": "100 m", "unit": "m"},
            "to": {"text": "100 m", "unit": "m"},
            "step": {"text": "100 m", "unit": "m"},
            "page": "compact",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false}
        }),
    )
    .unwrap();
    let compact_text = String::from_utf8_lossy(&compact);
    let compact_bar =
        compact_text.find("% HOLDOVER_SCALE_BAR ").unwrap() + "% HOLDOVER_SCALE_BAR ".len();
    let compact_end = compact_text[compact_bar..].find('\n').unwrap();
    let compact_pt: f64 = compact_text[compact_bar..compact_bar + compact_end]
        .trim()
        .parse()
        .unwrap();
    assert!((compact_pt - 141.73).abs() < 0.01, "{compact_pt}");
}

#[test]
fn sfp_scene_scales_at_three_magnifications_and_moose_is_flagged() {
    let store = store();
    for (mag, factor) in [(5.0, 2.0), (10.0, 1.0), (20.0, 0.5)] {
        let scene = reticle_scene(
            &store,
            &json!({
                "reticle_id": "generic-mil-dot",
                "focal_plane": "sfp",
                "calibrated_magnification": 10.0,
                "magnification": mag,
                "apparent_fov_deg": 22.0,
                "viewport_px": 1000.0,
                "range_m": 100.0,
                "target_id": "sjf-algfigur"
            }),
        )
        .unwrap();
        assert!((scene["sfp_factor"].as_f64().unwrap() - factor).abs() < 1e-9);
        let px = scene["px_per_mrad"].as_f64().unwrap();
        let one = scene["nominal_one_true_mrad"].as_f64().unwrap();
        let pixels = one * px;
        let at_ten = {
            let apparent = 22.0_f64.to_radians() * 1000.0;
            1000.0 / (apparent / 10.0)
        };
        assert!((pixels - at_ten).abs() < 1.0, "{pixels} {at_ten}");
    }
    let impact = impact(
        &store,
        &json!({
            "profile_ids": [store.bootstrap().unwrap()["settings"]["active_profile_id"]],
            "range": {"text": "80 m", "unit": "m"},
            "target": "sjf-algfigur",
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "inclination": {"text": "0 deg", "unit": "deg"},
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    let flags = impact["geometry"]["flags"].as_array().unwrap();
    assert!(flags.iter().any(|flag| flag["code"] == "T2"));
    assert!(flags.iter().any(|flag| flag["code"] == "T3"));
    assert!(impact["geometry"]["paths"].as_array().unwrap().len() >= 2);
    let diameter = 0.15_f64;
    let got = impact["rings_cm"].as_array().unwrap()[0].as_f64().unwrap() / 100.0;
    assert!((got - diameter).abs() < 1e-9);
}

#[test]
fn compare_lists_two_loads_and_a_faster_one_drops_less() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    let bundle = store.profile_bundle(&id).unwrap();
    let before = solve(
        &store,
        &json!({
            "profile_id": id,
            "range": {"text": "300 m", "unit": "m"},
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": true}
        }),
    )
    .unwrap();
    let load = store
        .save_load(&json!({
            "label": "Faster",
            "bullet_id": bundle["load"]["bullet_id"],
            "mv": {"text": "900 mps", "unit": "mps"}
        }))
        .unwrap();
    store
        .save_load_log(&json!({
            "label": "Notebook",
            "load_id": bundle["load"]["id"],
            "charge": {"text": "50 gr", "unit": "gr"}
        }))
        .unwrap();
    let after = solve(
        &store,
        &json!({
            "profile_id": id,
            "range": {"text": "300 m", "unit": "m"},
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": true}
        }),
    )
    .unwrap();
    assert_eq!(before["drop_m"], after["drop_m"]);
    assert!(after["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap_or("").contains("not applied")));
    let faster = store
        .save_profile(&json!({
            "label": "Faster",
            "rifle_id": bundle["profile"]["rifle_id"],
            "scope_id": bundle["profile"]["scope_id"],
            "load_id": load["id"],
            "zero_range": {"text": "100 m", "unit": "m"},
            "zero_offset": {"text": "0 cm", "unit": "cm"},
            "zero_temperature": {"text": "15 C", "unit": "C"},
            "zero_pressure": {"text": "1013.25 hPa", "unit": "hPa"},
            "zero_pressure_kind": "station",
            "zero_humidity": "0%",
            "zero_altitude": {"text": "0 m", "unit": "m"}
        }))
        .unwrap();
    let compared = compare(
        &store,
        &json!({
            "profile_ids": [id, faster["id"]],
            "range": {"text": "300 m", "unit": "m"},
            "wind_speed": {"text": "4 mps", "unit": "mps"},
            "wind_direction": "9oc",
            "current_air": air(),
            "effects": {"incline": true, "spin_drift": false, "coriolis": false, "cant": false, "aerodynamic_jump": false}
        }),
    )
    .unwrap();
    let rows = compared["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0]["sight_height"].as_str().unwrap().contains("cm"));
    assert_eq!(rows[0]["bc"].as_f64().unwrap(), 0.243);
    let slow = rows[0]["drop_m"].as_f64().unwrap().abs();
    let fast = rows[1]["drop_m"].as_f64().unwrap().abs();
    assert!(fast < slow, "faster muzzle velocity should drop less");
    store.set_preferences(&json!({"preset": "us"})).unwrap();
    let us = compare(
        &store,
        &json!({
            "profile_ids": [id],
            "range": {"text": "300 m", "unit": "m"},
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "current_air": air(),
            "effects": {"spin_drift": false}
        }),
    )
    .unwrap();
    assert_eq!(us["velocity_unit"], "mph");
    assert!(us["rows"][0]["velocity"].as_str().unwrap().contains("mph"));
    assert!(us["rows"][0]["elevation"]["primary"]
        .as_str()
        .unwrap()
        .contains("MOA"));
    let click = us["rows"][0]["click"].as_str().unwrap();
    assert!(
        click.contains("mrad"),
        "click stays in the scope's unit, got {click}"
    );
}

#[test]
fn chart_rejects_invalid_or_excessive_ranges() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(chart(
        &store,
        &json!({
            "profile_ids": [&id],
            "from": {"text": "0 m", "unit": "m"},
            "to": {"text": "1000 m", "unit": "m"},
            "step": {"text": "0 m", "unit": "m"},
            "current_air": air(),
        })
    )
    .is_err());
    assert!(chart(
        &store,
        &json!({
            "profile_ids": [&id],
            "from": {"text": "500 m", "unit": "m"},
            "to": {"text": "100 m", "unit": "m"},
            "step": {"text": "50 m", "unit": "m"},
            "current_air": air(),
        })
    )
    .is_err());
    assert!(chart(
        &store,
        &json!({
            "profile_ids": [&id],
            "from": {"text": "0 m", "unit": "m"},
            "to": {"text": "1000 m", "unit": "m"},
            "step": {"text": "1 m", "unit": "m"},
            "current_air": air(),
        })
    )
    .is_err());
}

#[test]
fn truing_does_not_panic_when_existing_truing_field_is_malformed() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    store
        .mutate_body("profile", &id, |record| {
            record.insert("truing".into(), json!("corrupt"));
            Ok(())
        })
        .unwrap();
    let applied = truing(
        &store,
        &json!({
            "profile_id": &id,
            "kind": "tracking",
            "confirm": true,
            "advertised": {"text": "10 mrad", "unit": "mrad"},
            "observed": {"text": "9.8 mrad", "unit": "mrad"},
            "current_air": air(),
        }),
    )
    .unwrap();
    assert_eq!(applied["applied"], true);
}

#[test]
fn solve_and_card_pdf_do_not_persist_state_when_validation_fails() {
    let store = store();
    let id = store.bootstrap().unwrap()["settings"]["active_profile_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Baseline solve to set known persisted values.
    let before = store.bootstrap().unwrap()["settings"].clone();
    let initial_range = before["last_range"].as_str().unwrap().to_string();
    let initial_angular = before["angular"].as_str().unwrap().to_string();

    // Trigger failure inside lead_of (invalid target_direction) after ballistic solve succeeds.
    let err = solve(
        &store,
        &json!({
            "profile_id": &id,
            "range": {"text": "650 m", "unit": "m"},
            "wind_speed": {"text": "0 mps", "unit": "mps"},
            "wind_direction": "12oc",
            "inclination": {"text": "0 deg", "unit": "deg"},
            "current_air": air(),
            "angular": "MOA",
            "target_speed": {"text": "5 mps", "unit": "mps"},
            "target_direction": "not-a-direction"
        }),
    );
    assert!(err.is_err());
    let after = store.bootstrap().unwrap()["settings"].clone();
    assert_eq!(after["last_range"], initial_range);
    assert_eq!(after["angular"], initial_angular);

    // Baseline paper size, then fail card_pdf_bytes with an invalid range_card step.
    store.remember_paper("a4").unwrap();
    let pdf_err = card_pdf_bytes(
        &store,
        &json!({
            "profile_id": &id,
            "page": "letter",
            "from": {"text": "500 m", "unit": "m"},
            "to": {"text": "100 m", "unit": "m"},
            "step": {"text": "50 m", "unit": "m"},
            "current_air": air()
        }),
    );
    assert!(pdf_err.is_err());
    assert_eq!(store.paper_id().unwrap(), "a4");
}
