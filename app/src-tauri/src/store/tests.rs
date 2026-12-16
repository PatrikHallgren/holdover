use super::blobs::MAX_BASE64_INPUT_BYTES;
use super::quantity::{civil_from_days, quantity_text};
use super::*;

fn temp_store() -> Store {
    let path = std::env::temp_dir().join(format!(
        "holdover-{}-{}.db",
        std::process::id(),
        Uuid::new_v4()
    ));
    Store::open(&path).unwrap()
}

#[test]
fn epoch_formats_as_1970() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
}

#[test]
fn unit_switch_save_reload_keeps_si() {
    let store = temp_store();
    let rifle = store
        .save_rifle(&json!({
            "label": "Test",
            "sight_height": {"text": "45 mm", "unit": "mm"},
            "weight": {"text": "175 gr", "unit": "gr"}
        }))
        .unwrap();
    let id = rifle["id"].as_str().unwrap().to_string();
    let sight = rifle["sight_height_si"].as_f64().unwrap();
    let weight = rifle["weight_si"].as_f64().unwrap();
    store.set_preferences(&json!({"preset": "us"})).unwrap();
    let again = store.record_value("rifle", &id).unwrap();
    assert_eq!(
        again["sight_height_si"].as_f64().unwrap().to_bits(),
        sight.to_bits()
    );
    assert_eq!(
        again["weight_si"].as_f64().unwrap().to_bits(),
        weight.to_bits()
    );
    assert_eq!(again["sight_height_text"], "45 mm");
    assert_eq!(again["weight_text"], "175 gr");
    assert_eq!(again["sight_height_unit"], "in");
    store.set_preferences(&json!({"preset": "metric"})).unwrap();
    let metric = store.record_value("rifle", &id).unwrap();
    assert_eq!(
        metric["sight_height_si"].as_f64().unwrap().to_bits(),
        sight.to_bits()
    );
    assert_eq!(metric["sight_height_display"], "4.5");
    let doc = store.export_library().unwrap();
    assert_eq!(doc["rifles"][0]["serial"], "");
    let other = temp_store();
    other.import_library(&doc, true).unwrap();
    let imported = other.record_value("rifle", &id).unwrap();
    assert_eq!(
        imported["sight_height_si"].as_f64().unwrap().to_bits(),
        sight.to_bits()
    );
    assert_eq!(imported["sight_height_text"], "45 mm");
}

#[test]
fn preset_switches_do_not_rewrite_several_dimensions() {
    let store = temp_store();
    let bullet = store
        .save_bullet(&json!({
            "label": "B",
            "diameter": {"text": "0.308 in", "unit": "in"},
            "weight": {"text": "175 gr", "unit": "gr"},
            "length": {"text": "1.24 in", "unit": "in"},
            "drag_model": "G7",
            "bc": 0.243,
            "bc_reference": "ICAO"
        }))
        .unwrap();
    let before = bullet["weight_si"].as_f64().unwrap().to_bits();
    for preset in ["us", "metric", "custom", "metric"] {
        store
            .set_preferences(&json!({"preset": preset, "units": UnitSet::metric().to_json()}))
            .unwrap();
        let again = store
            .record_value("bullet", bullet["id"].as_str().unwrap())
            .unwrap();
        assert_eq!(again["weight_si"].as_f64().unwrap().to_bits(), before);
        assert_eq!(again["weight_text"], "175 gr");
    }
}

fn rifle_body(label: &str, serial: &str) -> Value {
    json!({
        "label": label,
        "serial": serial,
        "sight_height": {"text": "45 mm", "unit": "mm"}
    })
}

fn sync_of(record: &Value) -> Value {
    json!({
        "id": record["id"],
        "created_at": record["created_at"],
        "updated_at": record["updated_at"],
        "revision": record["revision"],
        "deleted_at": record["deleted_at"],
        "device_id": record["device_id"],
        "label": record.get("label").cloned().unwrap_or(Value::Null),
        "serial": record.get("serial").cloned().unwrap_or(Value::Null),
    })
}

#[test]
fn json_and_csv_round_trip_keep_sync_fields_and_schema() {
    let store = temp_store();
    let rifle = store.save_rifle(&rifle_body("Kept", "SN-SECRET")).unwrap();
    let rifle_id = rifle["id"].as_str().unwrap();
    assert_eq!(
        store.record_value("rifle", rifle_id).unwrap()["serial"],
        "SN-SECRET"
    );
    let scope = store
        .save_scope(&json!({
            "label": "Gone",
            "focal_plane": "ffp",
            "click": {"text": "0.1 mrad", "unit": "mrad"}
        }))
        .unwrap();
    store
        .delete_record("scope", scope["id"].as_str().unwrap())
        .unwrap();
    store
        .save_weather_place(&json!({
            "weather_place": "Home",
            "weather_latitude": "59.33",
            "weather_longitude": "18.07",
            "weather_stale_minutes": 30
        }))
        .unwrap();
    let doc = store.export_library().unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["rifles"][0]["serial"], "");
    assert!(doc["settings"].get("weather_latitude").is_none());
    assert!(doc["settings"].get("weather_longitude").is_none());
    assert_eq!(doc["settings"]["weather_place"], "Home");
    assert_eq!(doc["rifles"][0]["device_id"], store.device_id().unwrap());
    let deleted = doc["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "Gone")
        .unwrap();
    assert!(deleted["deleted_at"].as_str().is_some());

    let other = temp_store();
    let other_device = other.device_id().unwrap();
    let preview = other.import_library(&doc, false).unwrap();
    assert_eq!(preview["written"], false);
    assert!(other.export_library().unwrap()["rifles"]
        .as_array()
        .unwrap()
        .is_empty());
    other.import_library(&doc, true).unwrap();
    assert_eq!(other.device_id().unwrap(), other_device);
    let again = other.export_library().unwrap();
    assert_eq!(again["schema_version"], 1);
    assert_eq!(again["device_id"], other_device);
    assert_eq!(sync_of(&doc["rifles"][0]), sync_of(&again["rifles"][0]));
    assert_eq!(sync_of(deleted), sync_of(&again["scopes"][0]));
    assert_eq!(
        other.weather_place().unwrap().latitude,
        None,
        "a backup without coordinates does not invent any"
    );

    let csv = store.export_library_csv(false).unwrap();
    let parsed = crate::library::csv_to_document(&csv).unwrap();
    let third = temp_store();
    third.import_library(&parsed, true).unwrap();
    let from_csv = third.export_library().unwrap();
    assert_eq!(from_csv["schema_version"], 1);
    assert_eq!(sync_of(&doc["rifles"][0]), sync_of(&from_csv["rifles"][0]));
    assert_eq!(sync_of(deleted), sync_of(&from_csv["scopes"][0]));

    let with_place = store.export_library_with(true).unwrap();
    assert_eq!(with_place["settings"]["weather_latitude"], 59.33);
    let placed = temp_store();
    placed.import_library(&with_place, true).unwrap();
    let latitude = placed.weather_place().unwrap().latitude.unwrap();
    assert!((latitude - 59.33).abs() < 1e-6);
}

#[test]
fn import_preview_and_refusal_write_nothing() {
    let store = temp_store();
    let rifle = store.save_rifle(&rifle_body("Local", "SN")).unwrap();
    let id = rifle["id"].as_str().unwrap().to_string();
    let before = store.export_library().unwrap();
    let mut newer = before.clone();
    newer["schema_version"] = json!(2);
    assert_eq!(
        store.import_library(&newer, true).unwrap_err(),
        "schema-newer"
    );
    assert_eq!(store.record_value("rifle", &id).unwrap()["serial"], "SN");
    let err = store
        .import_text("Name,BC\nHornady,0.2\n", true, "replace")
        .unwrap_err();
    assert_eq!(err, "not-holdover");
    assert_eq!(store.record_value("rifle", &id).unwrap()["label"], "Local");
    let mut duplicate = store.export_library().unwrap();
    duplicate["scopes"] = duplicate["rifles"].clone();
    assert!(store
        .import_library(&duplicate, true)
        .unwrap_err()
        .starts_with("duplicate:"));
    assert_eq!(store.record_value("rifle", &id).unwrap()["serial"], "SN");
}

#[test]
fn import_failure_rolls_back_the_whole_library() {
    let store = temp_store();
    let rifle = store.save_rifle(&rifle_body("Local", "SN-SECRET")).unwrap();
    let id = rifle["id"].as_str().unwrap().to_string();
    store.set_preferences(&json!({"preset": "us"})).unwrap();
    let incoming = {
        let other = temp_store();
        other.save_rifle(&rifle_body("Incoming", "")).unwrap();
        other.export_library().unwrap()
    };
    let err = store
        .import_prepared(&incoming, true, "replace", Some(0))
        .unwrap_err();
    assert_eq!(err, "aborted");
    let kept = store.record_value("rifle", &id).unwrap();
    assert_eq!(kept["label"], "Local");
    assert_eq!(kept["serial"], "SN-SECRET");
    assert_eq!(store.export_library().unwrap()["settings"]["preset"], "us");
    assert_eq!(
        store.export_library().unwrap()["rifles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn merge_replaces_duplicates_and_keeps_local_only_rows() {
    let store = temp_store();
    let local = store.save_rifle(&rifle_body("Stay", "")).unwrap();
    let shared = store.save_rifle(&rifle_body("Old", "")).unwrap();
    let mut doc = store.export_library().unwrap();
    doc["rifles"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["id"] == shared["id"]);
    doc["rifles"][0]["label"] = json!("New");
    let preview = store.import_prepared(&doc, false, "merge", None).unwrap();
    assert_eq!(preview["written"], false);
    assert_eq!(preview["duplicates"].as_array().unwrap().len(), 1);
    assert_eq!(preview["local_only"], 1);
    store.import_prepared(&doc, true, "merge", None).unwrap();
    assert_eq!(
        store
            .record_value("rifle", local["id"].as_str().unwrap())
            .unwrap()["label"],
        "Stay"
    );
    assert_eq!(
        store
            .record_value("rifle", shared["id"].as_str().unwrap())
            .unwrap()["label"],
        "New"
    );
}

#[test]
fn fetched_weather_uses_surface_pressure_and_manual_edit_clears_it() {
    let store = temp_store();
    store.set_preferences(&json!({"preset": "us"})).unwrap();
    store
        .apply_weather(&json!({
            "temperature_c": 7.4,
            "humidity": 0.86,
            "elevation_m": 28.0,
            "surface_pressure_pa": 100420.0,
            "sea_level_pressure_pa": 100780.0,
            "pressure_used": "station",
            "fetched_at": "2026-10-21T01:00:12Z",
            "valid_time": "2026-10-21T01:00",
            "grid_latitude": 59.3294,
            "grid_longitude": 18.0686,
            "place_name": "Home",
            "wind_speed_mps": 4.5,
            "wind_from_deg": 210
        }))
        .unwrap();
    let air = store.export_library_with(true).unwrap()["settings"]["current_air"].clone();
    assert_eq!(air["pressure_kind"], "station");
    assert_eq!(air["provenance"]["pressure_field"], "surface_pressure");
    assert_eq!(air["provenance"]["source"], "fetched");
    assert!(air["pressure"]["text"].as_str().unwrap().ends_with(" inHg"));
    assert!(air["temperature"]["text"].as_str().unwrap().ends_with(" F"));
    assert!(air["altitude"]["text"].as_str().unwrap().ends_with(" yd"));
    assert!(air["provenance"]["grid_latitude"].as_f64().is_some());
    let stripped = store.export_library().unwrap();
    assert!(stripped["settings"]["current_air"]["provenance"]
        .get("grid_latitude")
        .is_none());
    assert!(stripped["settings"]["current_air"]["provenance"]
        .get("grid_longitude")
        .is_none());
    assert!(stripped["settings"].get("weather_age_secs").is_none());
    assert!(stripped["settings"].get("weather_stale").is_none());
    assert!(stripped["settings"].get("weather_stale_minutes").is_some());

    let (age, stale) =
        crate::weather::weather_age("2026-10-21T01:00:12Z", "2026-10-21T03:00:12Z", 30 * 60)
            .unwrap();
    assert_eq!(age, 7200);
    assert!(stale);

    store
        .remember_solve(&json!({
            "current_air": air,
            "wind_direction": "9oc",
            "wind_speed": "0 mph"
        }))
        .unwrap();
    let kept = store.export_library_with(true).unwrap()["settings"]["current_air"].clone();
    assert_eq!(kept["provenance"]["fetched_at"], "2026-10-21T01:00:12Z");

    let mut edited = air.clone();
    edited["temperature"] = json!({"text": "90 F", "unit": "F"});
    edited.as_object_mut().unwrap().remove("provenance");
    store
        .remember_solve(&json!({
            "current_air": edited,
            "wind_direction": "9oc"
        }))
        .unwrap();
    let manual = store.export_library().unwrap()["settings"]["current_air"].clone();
    assert_eq!(manual["provenance"]["source"], "manual");

    store
        .apply_weather(&json!({
            "accept_wind": true,
            "wind_speed_mps": 4.5
        }))
        .unwrap();
    let settings = store.export_library().unwrap()["settings"].clone();
    assert!(settings["last_wind_speed"]
        .as_str()
        .unwrap()
        .ends_with(" mph"));
    assert_eq!(settings["last_wind_direction"], "9oc");
}

#[test]
fn load_log_stores_a_charge_and_leaves_muzzle_velocity_alone() {
    let store = temp_store();
    let id = store.seed_example().unwrap();
    let bundle = store.profile_bundle(&id).unwrap();
    let load_id = bundle["load"]["id"].as_str().unwrap().to_string();
    let before = bundle["load"]["mv_mps"].as_f64().unwrap();
    let log = store
        .save_load_log(&json!({
            "label": "Range day",
            "load_id": load_id,
            "powder": "a powder I wrote down",
            "powder_lot": "lot 1",
            "charge": {"text": "45 gr", "unit": "gr"},
            "coal": {"text": "71 mm", "unit": "mm"},
            "notes": "from my notebook"
        }))
        .unwrap();
    assert!(log["charge_si"].as_f64().unwrap() > 0.0);
    assert!(log["coal_si"].as_f64().unwrap() > 0.0);
    let after = store.profile_bundle(&id).unwrap()["load"]["mv_mps"]
        .as_f64()
        .unwrap();
    assert_eq!(before, after);
    store.set_preferences(&json!({"preset": "us"})).unwrap();
    let shown = store
        .record_value("load_log", log["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(log["charge_unit"], "g");
    assert_eq!(
        shown["charge_si"].as_f64().unwrap(),
        log["charge_si"].as_f64().unwrap()
    );
    assert_eq!(shown["charge_unit"], "gr");
    assert_eq!(shown["coal_unit"], "in");
}

#[test]
fn archive_and_history_round_trip() {
    let store = temp_store();
    let rifle = store
        .save_rifle(&json!({
            "label": "First",
            "sight_height": {"text": "45 mm", "unit": "mm"}
        }))
        .unwrap();
    let id = rifle["id"].as_str().unwrap().to_string();
    store
        .save_rifle(&json!({
            "id": id,
            "label": "Second",
            "sight_height": {"text": "45 mm", "unit": "mm"}
        }))
        .unwrap();
    let history = store.bootstrap().unwrap()["equipment"]["history"].clone();
    assert_eq!(history["count"], 1);
    assert_eq!(history["rows"][0]["subject_label"], "First");
    store.delete_record("rifle", &id).unwrap();
    assert!(store.record_value("rifle", &id).is_err());
    let archived = store.bootstrap().unwrap()["equipment"]["archived"].clone();
    assert_eq!(archived[0]["label"], "Second");
    store.restore_record("rifle", &id).unwrap();
    assert_eq!(store.record_value("rifle", &id).unwrap()["label"], "Second");
    let history_id = history["rows"][0]["id"].as_str().unwrap();
    let restored = store.restore_history(history_id).unwrap();
    assert_eq!(restored["label"], "First");
    let again = store.bootstrap().unwrap()["equipment"]["history"]["count"]
        .as_i64()
        .unwrap();
    assert!(again >= 2);
}

#[test]
fn a_document_link_and_pdf_are_stored_without_executing_them() {
    let store = temp_store();
    let link = store
        .save_document(&json!({
            "title": "Load data",
            "edition": "2026",
            "edition_date": "2026 printing",
            "link_url": "https://example.com/load-data",
            "notes": "my own pointer"
        }))
        .unwrap();
    assert_eq!(link["link_url"], "https://example.com/load-data");
    assert!(store
        .save_document(&json!({"title": "Bad", "link_url": "file:///tmp/x"}))
        .is_err());
    let pdf = b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\n%%EOF\n";
    let encoded = base64_std(pdf);
    let saved = store
        .save_document(&json!({
            "title": "Printed manual",
            "file": {"filename": "manual.pdf", "base64": encoded}
        }))
        .unwrap();
    let hash = saved["sha256"].as_str().unwrap();
    assert_eq!(hash.len(), 64);
    let path = store.blob_path(hash).unwrap();
    assert_eq!(fs::read(&path).unwrap(), pdf);
    let again = store
        .save_document(&json!({
            "title": "Same bytes",
            "file": {"filename": "other.pdf", "base64": encoded}
        }))
        .unwrap();
    assert_eq!(again["sha256"], saved["sha256"]);
    let target = store
        .document_target(saved["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(target["kind"], "file");
    assert!(target["path"].as_str().unwrap().ends_with(".pdf"));
    let exported = store.export_library().unwrap();
    let documents = exported["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 3);
    assert!(documents.iter().all(|row| row.get("base64").is_none()));
    let mut older = exported.clone();
    older.as_object_mut().unwrap().remove("documents");
    older.as_object_mut().unwrap().remove("load_logs");
    older.as_object_mut().unwrap().remove("history");
    let other = temp_store();
    other.import_library(&older, true).unwrap();
}

#[test]
fn export_library_strips_group_gps_and_historical_rifle_serials() {
    let store = temp_store();
    let rifle = store
        .save_rifle(&rifle_body("First", "SN-TOP-SECRET"))
        .unwrap();
    let rifle_id = rifle["id"].as_str().unwrap().to_string();
    store
        .save_rifle(&json!({
            "id": rifle_id,
            "label": "Updated",
            "serial": "SN-UPDATED-SECRET",
            "sight_height": {"text": "45 mm", "unit": "mm"}
        }))
        .unwrap();

    let group_id = store
        .write_record(
            "group",
            &json!({}),
            json!({
                "label": "Range group 1",
                "latitude": 59.3294,
                "longitude": 18.0686,
                "atmosphere": {
                    "provenance": {
                        "grid_latitude": 59.33,
                        "grid_longitude": 18.07
                    }
                }
            }),
        )
        .unwrap();
    store
        .write_record(
            "group",
            &json!({ "id": group_id }),
            json!({
                "label": "Range group 2",
                "latitude": 59.3295,
                "longitude": 18.0687
            }),
        )
        .unwrap();

    let stripped = store.export_library_with(false).unwrap();
    let groups = stripped["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert!(groups[0].get("latitude").is_none());
    assert!(groups[0].get("longitude").is_none());

    let history = stripped["history"].as_array().unwrap();
    let rifle_hist = history
        .iter()
        .find(|item| item["subject_kind"] == "rifle")
        .unwrap();
    assert_eq!(rifle_hist["snapshot"]["serial"], "");
    let group_hist = history
        .iter()
        .find(|item| item["subject_kind"] == "group")
        .unwrap();
    assert!(group_hist["snapshot"].get("latitude").is_none());
    assert!(group_hist["snapshot"].get("longitude").is_none());
    assert!(group_hist["snapshot"]["atmosphere"]["provenance"]
        .get("grid_latitude")
        .is_none());

    let with_loc = store.export_library_with(true).unwrap();
    assert_eq!(with_loc["groups"][0]["latitude"], 59.3295);
    let with_loc_rifle_hist = with_loc["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["subject_kind"] == "rifle")
        .unwrap();
    assert_eq!(with_loc_rifle_hist["snapshot"]["serial"], "");
}

#[test]
fn save_profile_and_preferences_validate_before_mutating_and_replace_clears_sync_tables() {
    let store = temp_store();
    let id = store.seed_example().unwrap();
    let bundle = store.profile_bundle(&id).unwrap();
    let before_atmos = store.live_bodies("atmosphere").unwrap().len();
    assert!(store
        .save_profile(&json!({
            "label": "",
            "rifle_id": bundle["rifle"]["id"],
            "scope_id": bundle["scope"]["id"],
            "load_id": bundle["load"]["id"],
            "zero_range": {"text": "100 m", "unit": "m"},
            "zero_offset": {"text": "0 cm", "unit": "cm"},
            "zero_temperature": {"text": "15 C", "unit": "C"},
            "zero_pressure": {"text": "1013.25 hPa", "unit": "hPa"},
            "zero_humidity": "0%",
            "zero_altitude": {"text": "0 m", "unit": "m"}
        }))
        .is_err());
    assert_eq!(
        store.live_bodies("atmosphere").unwrap().len(),
        before_atmos,
        "failed save_profile must not leave an orphan atmosphere row"
    );

    assert!(store
        .set_preferences(&json!({
            "preset": "us",
            "weather_latitude": "999"
        }))
        .is_err());
    assert_eq!(
        store.units().unwrap().preset,
        "metric",
        "failed set_preferences must not partially update preset"
    );

    // Verify replace import clears field_rev and sync_base.
    store
        .conn
        .execute(
            "INSERT INTO sync_base (id, device_id, revision, updated_at, deleted, suppress)
             VALUES ('stale', 'dev', 1, '2026-01-01T00:00:00Z', 0, '')",
            [],
        )
        .unwrap();
    let field_rev_before: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM field_rev", [], |row| row.get(0))
        .unwrap();
    assert!(field_rev_before > 0);
    let empty_doc = temp_store().export_library().unwrap();
    store.import_library(&empty_doc, true).unwrap();
    let field_rev_after: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM field_rev", [], |row| row.get(0))
        .unwrap();
    let sync_base_after: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM sync_base", [], |row| row.get(0))
        .unwrap();
    assert_eq!(field_rev_after, 0);
    assert_eq!(sync_base_after, 0);
}

#[test]
fn decode_base64_rejects_oversized_and_uses_generic_error() {
    assert_eq!(
        decode_base64("not!valid").unwrap_err(),
        "the base64 data is not valid"
    );
    let huge = "A".repeat(MAX_BASE64_INPUT_BYTES + 4);
    assert_eq!(
        decode_base64(&huge).unwrap_err(),
        "the base64 data is too large"
    );
}

#[test]
fn merge_import_clears_stale_sync_metadata_and_repopulates_field_rev() {
    let store = temp_store();
    let local = store.save_rifle(&rifle_body("Stay", "")).unwrap();
    let shared = store.save_rifle(&rifle_body("Old", "")).unwrap();
    let local_id = local["id"].as_str().unwrap().to_string();
    let shared_id = shared["id"].as_str().unwrap().to_string();

    for id in [&local_id, &shared_id] {
        store
            .conn
            .execute(
                "INSERT INTO sync_base (id, device_id, revision, updated_at, deleted, suppress)
                 VALUES (?1, 'dev-old', 1, '2026-01-01T00:00:00Z', 0, '')",
                params![id],
            )
            .unwrap();
    }
    store
        .conn
        .execute(
            "INSERT INTO field_rev (record_id, field, updated_at, device_id, revision)
             VALUES (?1, 'stale_field', '2026-01-01T00:00:00Z', 'dev-old', 1)",
            params![&shared_id],
        )
        .unwrap();

    let mut doc = store.export_library().unwrap();
    doc["rifles"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["id"] == shared["id"]);
    doc["rifles"][0]["label"] = json!("Merged");
    doc["rifles"][0]["revision"] = json!(5);
    doc["rifles"][0]["device_id"] = json!("dev-remote");
    doc["rifles"][0]["updated_at"] = json!("2026-10-22T00:00:00Z");

    store.import_prepared(&doc, true, "merge", None).unwrap();

    let shared_base: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sync_base WHERE id = ?1",
            params![&shared_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(shared_base, 0, "replaced record must clear sync_base");

    let local_base: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sync_base WHERE id = ?1",
            params![&local_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(local_base, 1, "local-only record must keep sync_base");

    let stale_field: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM field_rev WHERE record_id = ?1 AND field = 'stale_field'",
            params![&shared_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stale_field, 0, "stale field_rev must be cleared");

    let label_rev: (String, i64) = store
        .conn
        .query_row(
            "SELECT device_id, revision FROM field_rev WHERE record_id = ?1 AND field = 'label'",
            params![&shared_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(label_rev, ("dev-remote".to_string(), 5));
}

#[test]
fn partial_set_preferences_preserves_omitted_fields() {
    let store = temp_store();
    store
        .set_preferences(&json!({
            "preset": "us",
            "appearance": "dark",
            "large_text": true,
            "reduced_motion": true,
            "card_pinned": true,
            "angular": "IPHY"
        }))
        .unwrap();
    store
        .set_preferences(&json!({ "appearance": "light" }))
        .unwrap();
    let settings = store.settings_json().unwrap();
    assert_eq!(settings["preset"], "us");
    assert_eq!(settings["appearance"], "light");
    assert_eq!(settings["large_text"], true);
    assert_eq!(settings["reduced_motion"], true);
    assert_eq!(settings["card_pinned"], true);
    assert_eq!(settings["angular"], "IPHY");
    assert_eq!(store.units().unwrap().length, "yd");
}

#[test]
fn settings_validation_rejects_invalid_values_across_preferences_solve_and_import() {
    let store = temp_store();
    assert!(store
        .set_preferences(&json!({ "angular": "furlongs" }))
        .is_err());
    assert!(store
        .set_preferences(&json!({
            "preset": "custom",
            "units": { "length": "furlong" }
        }))
        .is_err());
    assert!(store
        .set_preferences(&json!({ "range_step": "0 m" }))
        .is_err());
    assert!(store
        .set_preferences(&json!({ "range_step": "-10 m" }))
        .is_err());
    assert!(store
        .set_preferences(&json!({ "wind_step": "-1 mps" }))
        .is_err());
    assert!(store
        .set_preferences(&json!({ "active_profile_id": "missing-profile" }))
        .is_err());

    assert!(store
        .remember_solve(&json!({ "angular": "bogus" }))
        .is_err());
    assert!(store
        .remember_solve(&json!({ "range_step": "0 m" }))
        .is_err());
    assert!(store
        .remember_solve(&json!({ "wind_step": "-2 mps" }))
        .is_err());
    assert!(store
        .remember_solve(&json!({ "wind_direction": "not-a-direction" }))
        .is_err());
    assert!(store
        .remember_solve(&json!({ "profile_id": "missing-profile" }))
        .is_err());

    let mut bad_import = store.export_library().unwrap();
    bad_import["settings"]["preset"] = json!("imperial-bogus");
    assert!(store.import_library(&bad_import, true).is_err());

    let mut bad_coords = store.export_library().unwrap();
    bad_coords["settings"]["weather_latitude"] = json!(120.0);
    assert!(store.import_library(&bad_coords, true).is_err());

    let mut bad_profile = store.export_library().unwrap();
    bad_profile["settings"]["active_profile_id"] = json!("nonexistent");
    assert!(store.import_library(&bad_profile, true).is_err());
}

#[test]
fn quantity_text_drops_unknown_unit_label() {
    assert_eq!(quantity_text(500.0, "m"), "500 m");
    assert_eq!(quantity_text(500.0, "furlong"), "500");
}

#[test]
fn json_backup_round_trip_restores_pdf_and_group_photo_into_fresh_db() {
    let source = temp_store();
    let pdf_bytes = b"%PDF-1.4\n1 0 obj<<>>endobj\n%%EOF\n";
    let saved_doc = source
        .save_document(&json!({
            "title": "Load data PDF",
            "file": {
                "filename": "loads.pdf",
                "base64": base64_std(pdf_bytes),
            }
        }))
        .unwrap();
    let doc_id = saved_doc["id"].as_str().unwrap().to_string();
    let doc_hash = saved_doc["sha256"].as_str().unwrap().to_string();

    // Minimal valid PNG header + bytes for a group photograph blob.
    let photo_bytes = b"\x89PNG\r\n\x1a\nfake-group-photo-payload";
    let photo_hash = source.put_blob(photo_bytes).unwrap();
    source
        .write_record(
            "group",
            &json!({}),
            json!({
                "label": "100m zero group",
                "photo": { "sha256": photo_hash, "filename": "target.png", "width": 100, "height": 100 },
            }),
        )
        .unwrap();

    let backup = source.export_library().unwrap();
    assert!(backup["blobs"][&doc_hash].is_string());
    assert!(backup["blobs"][&photo_hash].is_string());

    // Restore into a completely fresh Store in a separate directory.
    let dest = temp_store();
    assert!(dest.read_blob(&doc_hash).is_err());
    assert!(dest.read_blob(&photo_hash).is_err());

    dest.import_library(&backup, true).unwrap();
    assert_eq!(dest.read_blob(&doc_hash).unwrap(), pdf_bytes);
    assert_eq!(dest.read_blob(&photo_hash).unwrap(), photo_bytes);
    let restored_doc = dest.record_value("document", &doc_id).unwrap();
    assert_eq!(restored_doc["sha256"], doc_hash);
}

#[cfg(unix)]
#[test]
fn sensitive_database_and_blob_files_use_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir =
        std::env::temp_dir().join(format!("holdover-perms-{}", uuid::Uuid::new_v4().simple()));
    let db_path = dir.join("holdover.db");
    let store = Store::open(&db_path).unwrap();
    let pdf = b"%PDF-1.4\n%%EOF\n";
    let hash = store.put_blob(pdf).unwrap();
    let blob_path = store.blob_path(&hash).unwrap();
    let blob_dir = blob_path.parent().unwrap();

    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    let blob_dir_mode = std::fs::metadata(blob_dir).unwrap().permissions().mode() & 0o777;
    let blob_mode = std::fs::metadata(&blob_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "data directory must be 0700");
    assert_eq!(db_mode, 0o600, "database file must be 0600");
    assert_eq!(blob_dir_mode, 0o700, "blob directory must be 0700");
    assert_eq!(blob_mode, 0o600, "blob file must be 0600");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn android_manifest_disables_auto_backup() {
    let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("gen/android/app/src/main/AndroidManifest.xml");
    let xml = std::fs::read_to_string(&manifest_path).unwrap();
    assert!(
        xml.contains("android:allowBackup=\"false\""),
        "AndroidManifest.xml must disable Auto Backup to protect the LAN private key"
    );
}

fn base64_std(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let packed = ((bytes[index] as u32) << 16)
            | ((bytes[index + 1] as u32) << 8)
            | bytes[index + 2] as u32;
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push(TABLE[((packed >> 6) & 63) as usize] as char);
        out.push(TABLE[(packed & 63) as usize] as char);
        index += 3;
    }
    let rest = bytes.len() - index;
    if rest == 1 {
        let packed = (bytes[index] as u32) << 16;
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rest == 2 {
        let packed = ((bytes[index] as u32) << 16) | ((bytes[index + 1] as u32) << 8);
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push(TABLE[((packed >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}
