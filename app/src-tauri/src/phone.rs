//! Phone sensors and the share sheet.
//!
//! Ballistics and group statistics stay in `holdover-core`. This module only
//! reads what the phone measured and formats it with the same unit helpers.
//! Desktop builds report that the sensors are absent.

use std::fs;
use std::path::{Path, PathBuf};

use holdover_core::format_quantity;
use serde_json::{json, Value};

use crate::store::UnitSet;

const ALLOWED_SHARE_MIMES: &[&str] = &[
    "application/pdf",
    "application/octet-stream",
    "application/json",
    "image/png",
    "image/jpeg",
    "text/csv",
    "text/plain",
    "application/zip",
];

pub fn present(raw: &Value, units: &UnitSet) -> Value {
    let mut out = raw.clone();
    out["label"] = json!("Measured (phone)");
    out["pressure_kind"] = json!("station");
    let mut missing = string_list(raw.get("missing"));
    if let Some(hpa) = raw.get("pressure_hpa").and_then(Value::as_f64) {
        match format_quantity(hpa * 100.0, &units.pressure) {
            Ok(text) => {
                out["pressure"] = json!({
                    "text": text,
                    "unit": units.pressure,
                    "kind": "station",
                });
            }
            Err(_) => missing.push("barometer".into()),
        }
    }
    if let Some(metres) = raw.get("altitude_m").and_then(Value::as_f64) {
        match format_quantity(metres, &units.length) {
            Ok(text) => {
                out["altitude"] = json!({ "text": text, "unit": units.length });
            }
            Err(_) => missing.push("gps".into()),
        }
    }
    angle_field(
        &mut out,
        raw,
        "azimuth_deg",
        "azimuth",
        &mut missing,
        "compass",
    );
    angle_field(
        &mut out,
        raw,
        "inclination_deg",
        "inclination",
        &mut missing,
        "inclinometer",
    );
    angle_field(
        &mut out,
        raw,
        "cant_deg",
        "cant",
        &mut missing,
        "inclinometer",
    );
    out["missing"] = json!(missing);
    out["ok"] = json!(true);
    out
}

fn angle_field(
    out: &mut Value,
    raw: &Value,
    source: &str,
    name: &str,
    missing: &mut Vec<String>,
    missing_name: &str,
) {
    let Some(degrees) = raw.get(source).and_then(Value::as_f64) else {
        return;
    };
    match format_quantity(degrees.to_radians(), "deg") {
        Ok(text) => {
            out[name] = json!({ "text": format!("{text} deg"), "unit": "deg" });
        }
        Err(_) => {
            if !missing.iter().any(|item| item == missing_name) {
                missing.push(missing_name.into());
            }
        }
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn read_sensors() -> Result<Value, String> {
    #[cfg(target_os = "android")]
    {
        android::call("readSensors", "")
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({ "ok": false, "kind": "unavailable" }))
    }
}

pub fn prepare(kind: &str) -> Result<Value, String> {
    #[cfg(target_os = "android")]
    {
        android::call("prepare", kind)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = kind;
        Ok(json!({ "ok": true, "kind": "desktop" }))
    }
}

pub fn validate_share_request(
    path: &str,
    mime: &str,
    allowed_dirs: &[PathBuf],
) -> Result<PathBuf, String> {
    if !ALLOWED_SHARE_MIMES.contains(&mime) {
        return Err("unsupported-mime".into());
    }
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("share-path-denied".into());
    }
    let canonical =
        fs::canonicalize(Path::new(trimmed)).map_err(|_| "share-path-denied".to_string())?;
    if !canonical.is_file() {
        return Err("share-path-denied".into());
    }
    for dir in allowed_dirs {
        if let Ok(canon_dir) = fs::canonicalize(dir) {
            if canonical.starts_with(&canon_dir) {
                return Ok(canonical);
            }
        }
    }
    Err("share-path-denied".into())
}

pub fn share_file(path: &str, mime: &str, allowed_dirs: &[PathBuf]) -> Result<Value, String> {
    let canonical = validate_share_request(path, mime, allowed_dirs)?;
    open_target(&canonical.display().to_string(), mime)
}

pub fn open_target(target: &str, mime: &str) -> Result<Value, String> {
    #[cfg(target_os = "android")]
    {
        android::open_target(target, mime)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (target, mime);
        Err("share-desktop".into())
    }
}

pub fn log_line(line: &str) {
    #[cfg(target_os = "android")]
    {
        // liblog does not need the activity or the class loader. The JNI
        // path was not showing up in `adb logcat -s Holdover`.
        android_log(line);
        let _ = android::call("logLine", line);
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = line;
    }
}

#[cfg(target_os = "android")]
fn android_log(line: &str) {
    let tag = std::ffi::CString::new("Holdover").unwrap_or_default();
    let text = std::ffi::CString::new(line.replace('\0', " ")).unwrap_or_default();
    unsafe {
        __android_log_write(4, tag.as_ptr(), text.as_ptr());
    }
}

#[cfg(target_os = "android")]
#[link(name = "log")]
extern "C" {
    fn __android_log_write(
        priority: i32,
        tag: *const std::ffi::c_char,
        text: *const std::ffi::c_char,
    ) -> i32;
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn mdns_advertise(port: u16, device_id: &str, name: &str, spki_hex: &str) {
    #[cfg(target_os = "android")]
    {
        let payload = json!({
            "port": port,
            "id": device_id,
            "name": name,
            "fp": spki_hex,
        })
        .to_string();
        let _ = android::call("advertiseMdns", &payload);
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (port, device_id, name, spki_hex);
    }
}

pub fn mdns_stop() {
    #[cfg(target_os = "android")]
    {
        let _ = android::call("stopMdns", "");
    }
    #[cfg(not(target_os = "android"))]
    {}
}

pub fn system_mode() -> Option<&'static str> {
    #[cfg(target_os = "android")]
    {
        match android::night_mode().as_deref() {
            Ok("light") => Some("light"),
            Ok("dark") => Some("dark"),
            _ => Some("dark"),
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

#[cfg(target_os = "android")]
mod android {
    use jni::objects::{JObject, JString, JValue};
    use jni::JavaVM;
    use serde_json::{json, Value};

    fn with_env<T>(
        f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> Result<T, String>,
    ) -> Result<T, String> {
        let context = ndk_context::android_context();
        let vm = unsafe { JavaVM::from_raw(context.vm().cast()) }.map_err(|err| err.to_string())?;
        let mut env = vm.attach_current_thread().map_err(|err| err.to_string())?;
        let activity = unsafe { JObject::from_raw(context.context().cast()) };
        let result = if activity.as_raw().is_null() {
            Err("the phone context is not ready".into())
        } else {
            f(&mut env, &activity)
        };
        // Detaching this thread with a pending exception aborts the process.
        // FindClass on a Rust thread throws ClassNotFoundException for app
        // classes; clear anything left before the attach guard drops.
        let _ = env.exception_clear();
        result
    }

    /// App classes are invisible to `FindClass` on a thread attached from
    /// Rust. The theme loop is one of those threads, and it asks for the night
    /// mode as soon as the window starts. Load `PhoneBridge` through the
    /// context's own class loader instead.
    fn bridge_class<'a>(
        env: &mut jni::JNIEnv<'a>,
        context: &JObject<'_>,
    ) -> Result<jni::objects::JClass<'a>, String> {
        let loader = env
            .call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])
            .map_err(|err| err.to_string())?;
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Err("the phone context has no class loader".into());
        }
        let loader = loader.l().map_err(|err| err.to_string())?;
        let name = env
            .new_string("se.hallgren.holdover.PhoneBridge")
            .map_err(|err| err.to_string())?;
        let class = env
            .call_method(
                &loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&name)],
            )
            .map_err(|err| err.to_string())?;
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Err("PhoneBridge is not on the app class loader".into());
        }
        Ok(class.l().map_err(|err| err.to_string())?.into())
    }

    fn check(env: &mut jni::JNIEnv) -> Result<(), String> {
        if env.exception_check().map_err(|err| err.to_string())? {
            env.exception_clear().map_err(|err| err.to_string())?;
            return Err("the phone call failed".into());
        }
        Ok(())
    }

    fn jstring(env: &mut jni::JNIEnv, value: JObject) -> Result<String, String> {
        let text: String = env
            .get_string(&JString::from(value))
            .map_err(|err| err.to_string())?
            .into();
        Ok(text)
    }

    pub fn call(method: &str, payload: &str) -> Result<Value, String> {
        let text = with_env(|env, activity| {
            let class = bridge_class(env, activity)?;
            let body = env.new_string(payload).map_err(|err| err.to_string())?;
            let value = env
                .call_static_method(
                    class,
                    method,
                    "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(activity), JValue::Object(&body)],
                )
                .map_err(|err| err.to_string())?;
            check(env)?;
            let object = value.l().map_err(|err| err.to_string())?;
            jstring(env, object)
        })?;
        serde_json::from_str(&text).map_err(|err| err.to_string())
    }

    pub fn open_target(target: &str, mime: &str) -> Result<Value, String> {
        let text = with_env(|env, activity| {
            let class = bridge_class(env, activity)?;
            let jtarget = env.new_string(target).map_err(|err| err.to_string())?;
            let jmime = env.new_string(mime).map_err(|err| err.to_string())?;
            let value = env
                .call_static_method(
                    class,
                    "openTarget",
                    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                    &[
                        JValue::Object(activity),
                        JValue::Object(&jtarget),
                        JValue::Object(&jmime),
                    ],
                )
                .map_err(|err| err.to_string())?;
            check(env)?;
            let object = value.l().map_err(|err| err.to_string())?;
            jstring(env, object)
        })?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "ok": false }));
        if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(parsed)
        } else {
            Err(parsed
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the phone could not open that file")
                .to_string())
        }
    }

    pub fn night_mode() -> Result<String, String> {
        with_env(|env, activity| {
            let class = bridge_class(env, activity)?;
            let value = env
                .call_static_method(
                    class,
                    "nightMode",
                    "(Landroid/content/Context;)Ljava/lang/String;",
                    &[JValue::Object(activity)],
                )
                .map_err(|err| err.to_string())?;
            check(env)?;
            let object = value.l().map_err(|err| err.to_string())?;
            jstring(env, object)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::present;
    use crate::store::UnitSet;
    use serde_json::json;

    #[test]
    fn a_barometer_reading_is_station_pressure_in_the_active_unit() {
        let raw = json!({
            "ok": true,
            "pressure_hpa": 1013.25,
            "altitude_m": 42.0,
            "azimuth_deg": 270.0,
            "inclination_deg": 1.5,
            "cant_deg": -0.25,
            "missing": ["temperature"]
        });
        let shown = present(&raw, &UnitSet::metric());
        assert_eq!(shown["label"], "Measured (phone)");
        assert_eq!(shown["pressure"]["kind"], "station");
        assert_eq!(shown["pressure"]["unit"], "hPa");
        let pressure: f64 = shown["pressure"]["text"].as_str().unwrap().parse().unwrap();
        assert!((pressure - 1013.25).abs() < 0.2, "{pressure}");
        assert_eq!(shown["altitude"]["unit"], "m");
        assert!(shown["azimuth"]["text"].as_str().unwrap().contains("270"));
        assert!(shown["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "temperature"));
    }

    #[test]
    fn the_bridge_is_loaded_through_the_app_class_loader() {
        let source = include_str!("phone.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(
            !code.contains("find_class"),
            "FindClass on a Rust thread cannot see se.hallgren.holdover.PhoneBridge"
        );
        assert!(code.contains("getClassLoader"));
        assert!(code.contains("loadClass"));
        assert!(code.contains("se.hallgren.holdover.PhoneBridge"));
    }

    #[test]
    fn a_reading_without_a_barometer_does_not_invent_pressure() {
        let shown = present(&json!({ "ok": true, "azimuth_deg": 10.0 }), &UnitSet::us());
        assert!(shown.get("pressure").is_none());
        assert!(shown["azimuth"]["text"].as_str().unwrap().ends_with("deg"));
    }

    #[test]
    fn share_validation_enforces_allowed_dirs_and_mimes() {
        let base = std::env::temp_dir().join(format!(
            "holdover-share-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let allowed = base.join("exports");
        let outside = base.join("secret");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let good_file = allowed.join("card.pdf");
        std::fs::write(&good_file, b"%PDF-1.4\n").unwrap();
        let secret_file = outside.join("holdover.db");
        std::fs::write(&secret_file, b"sqlite").unwrap();

        let dirs = vec![allowed.clone()];
        assert!(super::validate_share_request(
            &good_file.display().to_string(),
            "application/pdf",
            &dirs
        )
        .is_ok());
        assert_eq!(
            super::validate_share_request(&good_file.display().to_string(), "text/html", &dirs)
                .unwrap_err(),
            "unsupported-mime"
        );
        assert_eq!(
            super::validate_share_request(
                &secret_file.display().to_string(),
                "application/octet-stream",
                &dirs
            )
            .unwrap_err(),
            "share-path-denied"
        );
        let traversal = allowed.join("../secret/holdover.db");
        assert_eq!(
            super::validate_share_request(
                &traversal.display().to_string(),
                "application/octet-stream",
                &dirs
            )
            .unwrap_err(),
            "share-path-denied"
        );
        #[cfg(unix)]
        {
            let link = allowed.join("escape.pdf");
            std::os::unix::fs::symlink(&secret_file, &link).unwrap();
            assert_eq!(
                super::validate_share_request(
                    &link.display().to_string(),
                    "application/pdf",
                    &dirs
                )
                .unwrap_err(),
                "share-path-denied"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
