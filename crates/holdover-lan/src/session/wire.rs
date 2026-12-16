//! Typed wire messages and JSON conversion helpers for the LAN pairing and sync protocol.

use std::collections::BTreeMap;
use std::io::Write;

use holdover_core::{
    record_value, strip_private, FieldStamp, LanChoice, LanPreview, MergeStatus, SeenRevision,
    Stamped, SyncBase, SyncRecord, RECORD_KINDS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::Library;
use crate::tls::{write_json, LanError};

/// Outgoing wire frames serialized with exact `"t"` tags and field names.
#[derive(Serialize)]
#[serde(tag = "t")]
pub(super) enum WireOut<'a> {
    #[serde(rename = "pair-hello")]
    PairHello {
        token: &'a str,
        schema: i64,
        device_id: &'a str,
        name: &'a str,
        hosts: Vec<String>,
    },
    #[serde(rename = "pair-reject")]
    PairReject { code: &'a str },
    #[serde(rename = "pair-accept")]
    PairAccept {
        device_id: &'a str,
        name: &'a str,
        schema: i64,
    },
    #[serde(rename = "pair-ack")]
    PairAck,
    #[serde(rename = "pair-denied")]
    PairDenied,
    #[serde(rename = "sync-hello")]
    SyncHelloClient {
        schema: i64,
        device_id: &'a str,
        include_location: bool,
    },
    #[serde(rename = "sync-hello")]
    SyncHelloServer { schema: i64, device_id: &'a str },
    #[serde(rename = "sync-refuse")]
    SyncRefuse { code: &'a str },
    #[serde(rename = "snapshot")]
    Snapshot { library: Value },
    #[serde(rename = "choices")]
    Choices { choices: Value },
    #[serde(rename = "abort")]
    Abort { code: &'a str },
    #[serde(rename = "need")]
    Need { hashes: &'a [String] },
    #[serde(rename = "blob-chunk")]
    BlobChunk {
        hash: &'a str,
        b64: String,
        #[serde(rename = "final")]
        is_final: bool,
    },
    #[serde(rename = "blobs-done")]
    BlobsDone,
    #[serde(rename = "commit-now")]
    CommitNow,
    #[serde(rename = "committed")]
    Committed,
    #[serde(rename = "failed")]
    Failed { code: &'a str },
}

/// Incoming `pair-hello` payload fields.
#[derive(Deserialize)]
pub(super) struct PairHelloIn {
    #[serde(default)]
    pub(super) token: String,
    #[serde(default)]
    pub(super) schema: i64,
    #[serde(default)]
    pub(super) device_id: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) hosts: Option<Value>,
}

/// Incoming `blob-chunk` payload fields.
#[derive(Deserialize)]
pub(super) struct BlobChunkIn {
    #[serde(default)]
    pub(super) hash: String,
    #[serde(default)]
    pub(super) b64: String,
    #[serde(default, rename = "final")]
    pub(super) is_final: bool,
}

pub(super) fn send_wire<W: Write>(stream: &mut W, msg: &WireOut<'_>) -> Result<(), LanError> {
    let value = serde_json::to_value(msg).map_err(|_| LanError::new("corrupt"))?;
    write_json(stream, &value)
}

pub(super) fn msg_type(value: &Value) -> Option<&str> {
    value.get("t").and_then(Value::as_str)
}

pub(super) fn msg_code<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
    value
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(fallback)
}

pub(super) fn announced_hosts(value: Option<&Value>) -> Vec<String> {
    let mut hosts = Vec::new();
    let Some(list) = value.and_then(Value::as_array) else {
        return hosts;
    };
    for item in list.iter().take(8) {
        let Some(text) = item.as_str() else {
            continue;
        };
        let Ok(addr) = text.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if addr.is_unspecified() || addr.is_broadcast() || addr.is_link_local() {
            continue;
        }
        let text = addr.to_string();
        if !hosts.contains(&text) {
            hosts.push(text);
        }
    }
    crate::discover::sort_hosts(&mut hosts);
    hosts
}

pub(super) fn stripped(library: &Library, include_location: bool) -> Library {
    let records = library
        .records
        .iter()
        .map(|row| {
            let mut copy = row.clone();
            strip_private(&copy.record.kind, &mut copy.record.body, include_location);
            let live = holdover_core::field_values(&copy.record.body);
            copy.fields.retain(|key, _| live.contains_key(key));
            copy
        })
        .collect();
    let bases = if include_location {
        library.bases.clone()
    } else {
        library
            .bases
            .iter()
            .map(|(id, base)| {
                let mut copy = base.clone();
                copy.fields
                    .retain(|key, _| !holdover_core::COORD_KEYS.contains(&key.as_str()));
                (id.clone(), copy)
            })
            .collect()
    };
    Library { records, bases }
}

pub(super) fn library_value(library: &Library) -> Value {
    json!({
        "records": library.records.iter().map(stamped_value).collect::<Vec<_>>(),
        "bases": bases_value(&library.bases),
    })
}

fn stamped_value(row: &Stamped) -> Value {
    let mut value = record_value(&row.record);
    let mut fields = Map::new();
    for (key, stamp) in &row.fields {
        fields.insert(
            key.clone(),
            json!({"updated_at": stamp.updated_at, "device_id": stamp.device_id, "revision": stamp.revision}),
        );
    }
    value["fields"] = Value::Object(fields);
    value
}

pub(super) fn parse_library(value: &Value) -> Result<Library, LanError> {
    let records = value
        .get("records")
        .and_then(Value::as_array)
        .ok_or_else(|| LanError::new("corrupt"))?;
    let mut parsed = Vec::new();
    for item in records {
        parsed.push(parse_stamped(item)?);
    }
    let mut bases = BTreeMap::new();
    if let Some(map) = value.get("bases").and_then(Value::as_object) {
        for (id, base) in map {
            bases.insert(id.clone(), parse_base(base)?);
        }
    }
    Ok(Library {
        records: parsed,
        bases,
    })
}

fn parse_stamped(value: &Value) -> Result<Stamped, LanError> {
    let object = value.as_object().ok_or_else(|| LanError::new("corrupt"))?;
    let kind = text(object, "kind")?;
    if !RECORD_KINDS.contains(&kind.as_str()) {
        return Err(LanError::new("corrupt"));
    }
    let revision = object
        .get("revision")
        .and_then(Value::as_i64)
        .filter(|rev| *rev >= 1)
        .ok_or_else(|| LanError::new("corrupt"))?;
    let deleted_at = match object.get("deleted_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(Value::String(text)) => Some(text.clone()),
        _ => return Err(LanError::new("corrupt")),
    };
    let body = object
        .get("body")
        .filter(|item| item.is_object())
        .cloned()
        .ok_or_else(|| LanError::new("corrupt"))?;
    let mut fields = BTreeMap::new();
    if let Some(map) = object.get("fields").and_then(Value::as_object) {
        for (key, stamp) in map {
            fields.insert(
                key.clone(),
                FieldStamp {
                    updated_at: stamp
                        .get("updated_at")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    device_id: stamp
                        .get("device_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    revision: stamp.get("revision").and_then(Value::as_i64).unwrap_or(1),
                },
            );
        }
    }
    Ok(Stamped {
        record: SyncRecord {
            id: text(object, "id")?,
            kind,
            created_at: text(object, "created_at")?,
            updated_at: text(object, "updated_at")?,
            revision,
            deleted_at,
            device_id: text(object, "device_id")?,
            body,
        },
        fields,
    })
}

fn parse_base(value: &Value) -> Result<SyncBase, LanError> {
    let object = value.as_object().ok_or_else(|| LanError::new("corrupt"))?;
    let mut fields = BTreeMap::new();
    if let Some(map) = object.get("fields").and_then(Value::as_object) {
        for (key, stamp) in map {
            fields.insert(
                key.clone(),
                FieldStamp {
                    updated_at: stamp
                        .get("updated_at")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    device_id: stamp
                        .get("device_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    revision: stamp.get("revision").and_then(Value::as_i64).unwrap_or(1),
                },
            );
        }
    }
    let mut devices = Vec::new();
    if let Some(items) = object.get("devices").and_then(Value::as_array) {
        for item in items {
            if let Some(device) = item.as_str() {
                if !device.is_empty() {
                    devices.push(device.to_string());
                }
            }
        }
    }
    let mut seen = Vec::new();
    if let Some(items) = object.get("seen").and_then(Value::as_array) {
        for item in items {
            if let Some(obj) = item.as_object() {
                let device_id = obj
                    .get("device_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let updated_at = obj
                    .get("updated_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !device_id.is_empty() && !updated_at.is_empty() {
                    seen.push(SeenRevision {
                        device_id,
                        revision: obj.get("revision").and_then(Value::as_i64).unwrap_or(1),
                        updated_at,
                        deleted: obj.get("deleted").and_then(Value::as_bool).unwrap_or(false),
                    });
                }
            }
        }
    }
    Ok(SyncBase {
        device_id: text(object, "device_id")?,
        revision: object.get("revision").and_then(Value::as_i64).unwrap_or(1),
        updated_at: text(object, "updated_at")?,
        deleted: object
            .get("deleted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        devices,
        seen,
        fields,
    })
}

fn bases_value(bases: &BTreeMap<String, SyncBase>) -> Value {
    let mut map = Map::new();
    for (id, base) in bases {
        let mut fields = Map::new();
        for (key, stamp) in &base.fields {
            fields.insert(
                key.clone(),
                json!({"updated_at": stamp.updated_at, "device_id": stamp.device_id, "revision": stamp.revision}),
            );
        }
        let seen: Vec<Value> = base
            .seen
            .iter()
            .map(|entry| {
                json!({
                    "device_id": entry.device_id,
                    "revision": entry.revision,
                    "updated_at": entry.updated_at,
                    "deleted": entry.deleted,
                })
            })
            .collect();
        map.insert(
            id.clone(),
            json!({
                "device_id": base.device_id,
                "revision": base.revision,
                "updated_at": base.updated_at,
                "deleted": base.deleted,
                "devices": base.devices,
                "seen": seen,
                "fields": Value::Object(fields),
            }),
        );
    }
    Value::Object(map)
}

pub(super) fn choices_value(choices: &BTreeMap<String, LanChoice>) -> Value {
    let mut map = Map::new();
    for (id, choice) in choices {
        map.insert(
            id.clone(),
            match choice {
                LanChoice::KeepMine => json!({"choice": "keep-mine"}),
                LanChoice::TakeTheirs => json!({"choice": "take-theirs"}),
                LanChoice::KeepBoth { copy_id } => {
                    json!({"choice": "keep-both", "copy_id": copy_id})
                }
                LanChoice::Fields(fields) => {
                    let mut picked = Map::new();
                    for (key, side) in fields {
                        picked.insert(key.clone(), json!(side.as_str()));
                    }
                    json!({"choice": "fields", "fields": Value::Object(picked)})
                }
            },
        );
    }
    Value::Object(map)
}

pub(super) fn parse_choices(value: &Value) -> Result<BTreeMap<String, LanChoice>, LanError> {
    let mut out = BTreeMap::new();
    let Some(map) = value.as_object() else {
        return Ok(out);
    };
    for (id, choice) in map {
        let parsed = LanChoice::parse(choice).ok_or_else(|| LanError::new("unresolved"))?;
        out.insert(id.clone(), parsed);
    }
    Ok(out)
}

fn text(object: &Map<String, Value>, key: &str) -> Result<String, LanError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| LanError::new("corrupt"))
}

pub fn preview_value(preview: &LanPreview) -> Value {
    let rows: Vec<Value> = preview
        .rows
        .iter()
        .filter(|row| row.status != MergeStatus::Unchanged)
        .map(|row| {
            json!({
                "id": row.id,
                "kind": row.kind,
                "status": row.status.as_str(),
                "push": row.push,
                "label": row.label,
                "local_label": row.local_label,
                "remote_label": row.remote_label,
                "keep_both": row.keep_both,
                "conflicts": row.conflicts.iter().map(|item| json!({
                    "field": item.field,
                    "local": item.local_text,
                    "remote": item.remote_text,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "schema_version": preview.schema,
        "unchanged": unchanged_count(preview),
        "rows": rows,
    })
}

fn unchanged_count(preview: &LanPreview) -> usize {
    preview
        .rows
        .iter()
        .filter(|row| row.status == MergeStatus::Unchanged)
        .count()
}
