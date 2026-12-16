//! Field-level merge for LAN sync.
//!
//! The bundle path still merges a whole record. This module is the rule for
//! two devices that have per-field stamps. An empty stamp map means the record
//! was last saved before those stamps existed, so a record that moved is
//! treated as every field moving together.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::sync::{
    comparable_body, is_deleted, later_time, record_label, FieldStamp, MergeStatus, SeenRevision,
    SyncBase, SyncError, SyncRecord, BUNDLE_SCHEMA_VERSION,
};

/// LAN messages carry the same schema number as a bundle. A mismatch refuses
/// the whole exchange.
pub const LAN_SCHEMA: i64 = BUNDLE_SCHEMA_VERSION;

/// Only rifle serial numbers stay excluded from field-level merging.
/// Coordinates participate in stamped field-level merging when location
/// sharing is enabled, and are stripped from both records and bases by the
/// wire layer before `lan_preview` when location sharing is disabled.
const PRIVATE_KEYS: &[&str] = &["serial"];

/// Chronograph sessions, groups, and history rows are appended. Their bodies
/// are not merged field by field. Truing history lives on the profile and is
/// split into one field per entry by [`field_values`].
pub fn append_only_kind(kind: &str) -> bool {
    matches!(kind, "chrono" | "group" | "history")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stamped {
    pub record: SyncRecord,
    pub fields: BTreeMap<String, FieldStamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Mine,
    Theirs,
}

impl Side {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "mine" | "keep-mine" => Some(Self::Mine),
            "theirs" | "take-theirs" => Some(Self::Theirs),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mine => "mine",
            Self::Theirs => "theirs",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanChoice {
    KeepMine,
    TakeTheirs,
    KeepBoth { copy_id: String },
    Fields(BTreeMap<String, Side>),
}

impl LanChoice {
    pub fn parse(value: &Value) -> Option<Self> {
        let choice = value.get("choice")?.as_str()?;
        match choice {
            "keep-mine" => Some(Self::KeepMine),
            "take-theirs" => Some(Self::TakeTheirs),
            "keep-both" => Some(Self::KeepBoth {
                copy_id: value.get("copy_id")?.as_str()?.to_string(),
            }),
            "fields" => {
                let map = value.get("fields")?.as_object()?;
                let mut fields = BTreeMap::new();
                for (key, side) in map {
                    fields.insert(key.clone(), Side::parse(side.as_str()?)?);
                }
                Some(Self::Fields(fields))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LanConflict {
    pub field: String,
    pub local_text: String,
    pub remote_text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LanRow {
    pub id: String,
    pub kind: String,
    pub status: MergeStatus,
    /// True when the initiator has the row and the responder does not.
    pub push: bool,
    pub label: String,
    pub local_label: String,
    pub remote_label: String,
    pub keep_both: bool,
    pub conflicts: Vec<LanConflict>,
    pub merged: Option<Stamped>,
    pub local: Option<Stamped>,
    pub remote: Option<Stamped>,
    pub(crate) auto_fields: BTreeMap<String, Value>,
    pub(crate) auto_stamps: BTreeMap<String, FieldStamp>,
    pub(crate) existing_base: Option<SyncBase>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LanPreview {
    pub schema: i64,
    pub rows: Vec<LanRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordStamp {
    pub device_id: String,
    pub revision: i64,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

impl RecordStamp {
    pub fn from_record(record: &SyncRecord) -> Self {
        Self {
            device_id: record.device_id.clone(),
            revision: record.revision,
            updated_at: record.updated_at.clone(),
            deleted_at: record.deleted_at.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LanCommit {
    pub writes: Vec<Stamped>,
    pub bases: Vec<(String, SyncBase)>,
    /// Preview-time local record stamps for optimistic concurrency checks at apply time.
    /// `None` means the record did not exist locally at preview time.
    pub expected_local: BTreeMap<String, Option<RecordStamp>>,
}

impl LanCommit {
    /// Re-key `expected_local` against the responder's snapshot (`row.remote`)
    /// when `lan_preview` was called as `lan_preview(initiator, responder)`.
    pub fn for_responder(mut self, preview: &LanPreview) -> Self {
        let mut expected = BTreeMap::new();
        for row in &preview.rows {
            if row.status == MergeStatus::Unchanged {
                continue;
            }
            expected.insert(
                row.id.clone(),
                row.remote
                    .as_ref()
                    .map(|s| RecordStamp::from_record(&s.record)),
            );
        }
        for write in &self.writes {
            expected.entry(write.record.id.clone()).or_insert(None);
        }
        self.expected_local = expected;
        self
    }
}

/// Top-level fields, plus one field per truing-history entry.
/// Serials are left out. Coordinates are included so field-level sync tracks
/// coordinate edits when location sharing is enabled.
pub fn field_values(body: &Value) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let Some(map) = body.as_object() else {
        return out;
    };
    for (key, value) in map {
        if PRIVATE_KEYS.contains(&key.as_str()) {
            continue;
        }
        if key == "truing" {
            flatten_truing(value, &mut out);
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

pub fn body_from_fields(fields: &BTreeMap<String, Value>) -> Value {
    let mut body = Map::new();
    let mut history = BTreeMap::new();
    let mut truing = Map::new();
    for (key, value) in fields {
        if let Some(id) = key.strip_prefix("truing.history.") {
            if !id.is_empty() {
                history.insert(id.to_string(), value.clone());
            }
        } else if let Some(sub) = key.strip_prefix("truing.") {
            truing.insert(sub.to_string(), value.clone());
        } else {
            body.insert(key.clone(), value.clone());
        }
    }
    if !history.is_empty() || !truing.is_empty() {
        let rows: Vec<Value> = history.into_values().collect();
        truing.insert("history".into(), Value::Array(rows));
        body.insert("truing".into(), Value::Object(truing));
    }
    Value::Object(body)
}

pub fn lan_preview(
    local: &[Stamped],
    remote: &[Stamped],
    local_bases: &BTreeMap<String, SyncBase>,
    remote_bases: &BTreeMap<String, SyncBase>,
) -> LanPreview {
    let mut ids = BTreeSet::new();
    for row in local.iter().chain(remote.iter()) {
        ids.insert(row.record.id.clone());
    }
    let local_by: BTreeMap<&str, &Stamped> = local
        .iter()
        .map(|row| (row.record.id.as_str(), row))
        .collect();
    let remote_by: BTreeMap<&str, &Stamped> = remote
        .iter()
        .map(|row| (row.record.id.as_str(), row))
        .collect();
    let mut rows = Vec::new();
    for id in ids {
        let local_row = local_by.get(id.as_str()).copied();
        let remote_row = remote_by.get(id.as_str()).copied();
        rows.push(plan_one(
            local_row,
            remote_row,
            local_bases.get(&id),
            remote_bases.get(&id),
        ));
    }
    rows.sort_by(|left, right| {
        status_rank(left.status)
            .cmp(&status_rank(right.status))
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.label.cmp(&right.label))
            .then_with(|| left.id.cmp(&right.id))
    });
    LanPreview {
        schema: LAN_SCHEMA,
        rows,
    }
}

pub fn lan_commit(
    preview: &LanPreview,
    choices: &BTreeMap<String, LanChoice>,
) -> Result<LanCommit, SyncError> {
    let mut writes = Vec::new();
    let mut bases = Vec::new();
    let mut expected_local = BTreeMap::new();
    for row in &preview.rows {
        if row.status == MergeStatus::Unchanged {
            if let Some(mut base) = anchor(row) {
                merge_base_memory(&mut base, row.existing_base.as_ref());
                bases.push((row.id.clone(), base));
            }
            continue;
        }
        expected_local.insert(
            row.id.clone(),
            row.local
                .as_ref()
                .map(|s| RecordStamp::from_record(&s.record)),
        );
        if row.status != MergeStatus::Conflict {
            let merged = row.merged.clone().ok_or(SyncError::BadRecord("merge"))?;
            let mut base = base_from(&merged);
            merge_base_memory(&mut base, row.existing_base.as_ref());
            bases.push((row.id.clone(), base));
            writes.push(merged);
            continue;
        }
        let choice = choices.get(&row.id).ok_or(SyncError::Unresolved)?;
        match choice {
            LanChoice::KeepMine => {
                let kept = row.local.clone().ok_or(SyncError::BadRecord("local"))?;
                let mut base = base_from(&kept);
                merge_base_memory(&mut base, row.existing_base.as_ref());
                if let Some(remote) = row.remote.as_ref() {
                    if kept.record.device_id != remote.record.device_id
                        && !base.devices.iter().any(|d| d == &remote.record.device_id)
                    {
                        base.devices.push(remote.record.device_id.clone());
                    }
                    let entry = SeenRevision {
                        device_id: remote.record.device_id.clone(),
                        revision: remote.record.revision,
                        updated_at: remote.record.updated_at.clone(),
                        deleted: is_deleted(&remote.record),
                    };
                    if !base.seen.iter().any(|s| s == &entry) {
                        base.seen.push(entry);
                    }
                }
                bases.push((row.id.clone(), base));
                writes.push(kept);
            }
            LanChoice::TakeTheirs => {
                let taken = row.remote.clone().ok_or(SyncError::BadRecord("remote"))?;
                let mut base = base_from(&taken);
                merge_base_memory(&mut base, row.existing_base.as_ref());
                bases.push((row.id.clone(), base));
                writes.push(taken);
            }
            LanChoice::KeepBoth { copy_id } => {
                if !row.keep_both || copy_id.trim().is_empty() {
                    return Err(SyncError::KeepBothUnavailable);
                }
                let remote = row.remote.clone().ok_or(SyncError::BadRecord("remote"))?;
                let local = row.local.clone().ok_or(SyncError::BadRecord("local"))?;
                let mut copy = remote.record.clone();
                copy.id = copy_id.clone();
                copy.revision = 1;
                copy.deleted_at = None;
                copy.device_id = local.record.device_id.clone();
                copy.created_at = local.record.updated_at.clone();
                copy.updated_at = local.record.updated_at.clone();
                let mut fields = BTreeMap::new();
                let stamp = FieldStamp {
                    updated_at: copy.updated_at.clone(),
                    device_id: copy.device_id.clone(),
                    revision: 1,
                };
                for key in remote.fields.keys() {
                    fields.insert(key.clone(), stamp.clone());
                }
                let copied = Stamped {
                    record: copy,
                    fields,
                };
                let mut base = base_from(&local);
                merge_base_memory(&mut base, row.existing_base.as_ref());
                bases.push((row.id.clone(), base));
                bases.push((copy_id.clone(), base_from(&copied)));
                expected_local.entry(copy_id.clone()).or_insert(None);
                writes.push(copied);
            }
            LanChoice::Fields(picks) => {
                let merged = merge_fields(row, picks)?;
                let mut base = base_from(&merged);
                merge_base_memory(&mut base, row.existing_base.as_ref());
                bases.push((row.id.clone(), base));
                writes.push(merged);
            }
        }
    }
    Ok(LanCommit {
        writes,
        bases,
        expected_local,
    })
}

fn plan_one(
    local: Option<&Stamped>,
    remote: Option<&Stamped>,
    local_base: Option<&SyncBase>,
    remote_base: Option<&SyncBase>,
) -> LanRow {
    let mut row = match (local, remote) {
        (None, None) => unreachable!("an id came from a record"),
        (Some(local), None) => one_sided(local, true),
        (None, Some(remote)) => one_sided(remote, false),
        (Some(local), Some(remote)) => both(local, remote, local_base, remote_base),
    };
    row.existing_base = combine_base_memory(local_base, remote_base);
    row
}

fn one_sided(row: &Stamped, push: bool) -> LanRow {
    let status = if is_deleted(&row.record) {
        MergeStatus::Deleted
    } else if push {
        MergeStatus::Updated
    } else {
        MergeStatus::New
    };
    // A tombstone that only the initiator has must still be written on the
    // responder, so the delete propagates. `merged` stays Some for that.
    let merged = Some(row.clone());
    LanRow {
        id: row.record.id.clone(),
        kind: row.record.kind.clone(),
        status,
        push,
        label: record_label(&row.record),
        local_label: if push {
            record_label(&row.record)
        } else {
            String::new()
        },
        remote_label: if push {
            String::new()
        } else {
            record_label(&row.record)
        },
        keep_both: false,
        conflicts: Vec::new(),
        merged,
        local: push.then(|| row.clone()),
        remote: (!push).then(|| row.clone()),
        auto_fields: BTreeMap::new(),
        auto_stamps: BTreeMap::new(),
        existing_base: None,
    }
}

fn both(
    local: &Stamped,
    remote: &Stamped,
    local_base: Option<&SyncBase>,
    remote_base: Option<&SyncBase>,
) -> LanRow {
    if local.record.kind != remote.record.kind {
        return conflict_row(local, remote, Vec::new(), false);
    }
    let same = comparable(&local.record) == comparable(&remote.record)
        && is_deleted(&local.record) == is_deleted(&remote.record);
    if same {
        return unchanged(local, remote);
    }
    if matches_record(&local.record, local_base)
        && local_base.is_some_and(|base| seen_hit(base, &remote.record))
    {
        return unchanged(local, remote);
    }
    if append_only_kind(&local.record.kind) {
        return append_only(local, remote, local_base, remote_base);
    }
    let local_fields = values_of(local);
    let remote_fields = values_of(remote);
    let mut keys = BTreeSet::new();
    keys.extend(local_fields.keys().cloned());
    keys.extend(remote_fields.keys().cloned());
    let local_delete = delete_changed(local, local_base);
    let remote_delete = delete_changed(remote, remote_base);
    let local_deleted = is_deleted(&local.record);
    let remote_deleted = is_deleted(&remote.record);
    if local_deleted && remote_deleted {
        return unchanged(local, remote);
    }
    if local_deleted != remote_deleted {
        let other_edited = if remote_deleted {
            local_delete || fields_changed(local, local_base, &local_fields)
        } else {
            remote_delete || fields_changed(remote, remote_base, &remote_fields)
        };
        if !other_edited {
            let source = if remote_deleted { remote } else { local };
            return LanRow {
                id: local.record.id.clone(),
                kind: local.record.kind.clone(),
                status: MergeStatus::Deleted,
                push: false,
                label: record_label(&local.record),
                local_label: record_label(&local.record),
                remote_label: record_label(&remote.record),
                keep_both: false,
                conflicts: Vec::new(),
                merged: Some(source.clone()),
                local: Some(local.clone()),
                remote: Some(remote.clone()),
                auto_fields: BTreeMap::new(),
                auto_stamps: BTreeMap::new(),
                existing_base: None,
            };
        }
        return conflict_row(local, remote, Vec::new(), false);
    }
    let mut chosen: BTreeMap<String, Value> = BTreeMap::new();
    let mut chosen_stamps: BTreeMap<String, FieldStamp> = BTreeMap::new();
    let mut conflicts = Vec::new();
    for key in keys {
        let lv = local_fields.get(&key);
        let rv = remote_fields.get(&key);
        if lv == rv {
            if let Some(value) = lv {
                chosen.insert(key.clone(), value.clone());
                chosen_stamps.insert(key.clone(), stamp_of(local, &key));
            }
            continue;
        }
        let local_changed = field_changed(local, local_base, &key);
        let remote_changed = field_changed(remote, remote_base, &key);
        if (local_changed && remote_changed) || (!local_changed && !remote_changed) {
            conflicts.push(LanConflict {
                field: key.clone(),
                local_text: preview_text(lv),
                remote_text: preview_text(rv),
            });
            continue;
        }
        let (value, stamp) = if remote_changed {
            (rv.cloned(), stamp_of(remote, &key))
        } else {
            (lv.cloned(), stamp_of(local, &key))
        };
        if let Some(value) = value {
            chosen.insert(key.clone(), value);
            chosen_stamps.insert(key, stamp);
        }
    }
    if !conflicts.is_empty() {
        return conflict_row_with_auto(
            local,
            remote,
            conflicts,
            keep_both_allowed(&local.record, &remote.record),
            chosen,
            chosen_stamps,
        );
    }
    let merged = assemble(local, remote, chosen, chosen_stamps);
    LanRow {
        id: local.record.id.clone(),
        kind: local.record.kind.clone(),
        status: MergeStatus::Updated,
        push: false,
        label: record_label(&merged.record),
        local_label: record_label(&local.record),
        remote_label: record_label(&remote.record),
        keep_both: false,
        conflicts: Vec::new(),
        merged: Some(merged),
        local: Some(local.clone()),
        remote: Some(remote.clone()),
        auto_fields: BTreeMap::new(),
        auto_stamps: BTreeMap::new(),
        existing_base: None,
    }
}

fn append_only(
    local: &Stamped,
    remote: &Stamped,
    local_base: Option<&SyncBase>,
    remote_base: Option<&SyncBase>,
) -> LanRow {
    let local_changed = !matches_record(&local.record, local_base);
    let remote_changed = !matches_record(&remote.record, remote_base);
    if local_changed && remote_changed {
        return conflict_row(
            local,
            remote,
            vec![LanConflict {
                field: "record".into(),
                local_text: record_label(&local.record),
                remote_text: record_label(&remote.record),
            }],
            false,
        );
    }
    let source = if remote_changed { remote } else { local };
    let status = if !remote_changed && !local_changed {
        MergeStatus::Unchanged
    } else if is_deleted(&source.record) {
        MergeStatus::Deleted
    } else {
        MergeStatus::Updated
    };
    if status == MergeStatus::Unchanged {
        return unchanged(local, remote);
    }
    LanRow {
        id: local.record.id.clone(),
        kind: local.record.kind.clone(),
        status,
        push: false,
        label: record_label(&source.record),
        local_label: record_label(&local.record),
        remote_label: record_label(&remote.record),
        keep_both: false,
        conflicts: Vec::new(),
        merged: Some(source.clone()),
        local: Some(local.clone()),
        remote: Some(remote.clone()),
        auto_fields: BTreeMap::new(),
        auto_stamps: BTreeMap::new(),
        existing_base: None,
    }
}

fn unchanged(local: &Stamped, remote: &Stamped) -> LanRow {
    LanRow {
        id: local.record.id.clone(),
        kind: local.record.kind.clone(),
        status: MergeStatus::Unchanged,
        push: false,
        label: record_label(&local.record),
        local_label: record_label(&local.record),
        remote_label: record_label(&remote.record),
        keep_both: false,
        conflicts: Vec::new(),
        merged: None,
        local: Some(local.clone()),
        remote: Some(remote.clone()),
        auto_fields: BTreeMap::new(),
        auto_stamps: BTreeMap::new(),
        existing_base: None,
    }
}

fn conflict_row(
    local: &Stamped,
    remote: &Stamped,
    conflicts: Vec<LanConflict>,
    keep_both: bool,
) -> LanRow {
    conflict_row_with_auto(
        local,
        remote,
        conflicts,
        keep_both,
        BTreeMap::new(),
        BTreeMap::new(),
    )
}

fn conflict_row_with_auto(
    local: &Stamped,
    remote: &Stamped,
    conflicts: Vec<LanConflict>,
    keep_both: bool,
    auto_fields: BTreeMap<String, Value>,
    auto_stamps: BTreeMap<String, FieldStamp>,
) -> LanRow {
    LanRow {
        id: local.record.id.clone(),
        kind: local.record.kind.clone(),
        status: MergeStatus::Conflict,
        push: false,
        label: record_label(&local.record),
        local_label: record_label(&local.record),
        remote_label: record_label(&remote.record),
        keep_both,
        conflicts,
        merged: None,
        local: Some(local.clone()),
        remote: Some(remote.clone()),
        auto_fields,
        auto_stamps,
        existing_base: None,
    }
}

fn merge_fields(row: &LanRow, picks: &BTreeMap<String, Side>) -> Result<Stamped, SyncError> {
    let local = row.local.as_ref().ok_or(SyncError::BadRecord("local"))?;
    let remote = row.remote.as_ref().ok_or(SyncError::BadRecord("remote"))?;
    if row.conflicts.is_empty() || append_only_kind(&local.record.kind) {
        // Delete versus edit, append-only record, or two kinds. A field map cannot express that.
        return Err(SyncError::Unresolved);
    }
    if picks.len() != row.conflicts.len()
        || row
            .conflicts
            .iter()
            .any(|conflict| !picks.contains_key(&conflict.field))
    {
        return Err(SyncError::Unresolved);
    }
    let local_fields = values_of(local);
    let remote_fields = values_of(remote);
    let mut chosen = row.auto_fields.clone();
    let mut stamps = row.auto_stamps.clone();
    for conflict in &row.conflicts {
        let key = &conflict.field;
        let side = picks.get(key).copied().ok_or(SyncError::Unresolved)?;
        let (value, stamp_row) = match side {
            Side::Mine => (local_fields.get(key), local),
            Side::Theirs => (remote_fields.get(key), remote),
        };
        if let Some(value) = value {
            chosen.insert(key.clone(), value.clone());
            stamps.insert(key.clone(), stamp_of(stamp_row, key));
        } else {
            chosen.remove(key);
            stamps.remove(key);
        }
    }
    Ok(assemble(local, remote, chosen, stamps))
}

fn assemble(
    local: &Stamped,
    remote: &Stamped,
    chosen: BTreeMap<String, Value>,
    stamps: BTreeMap<String, FieldStamp>,
) -> Stamped {
    let mut record = local.record.clone();
    record.body = body_from_fields(&chosen);
    record.kind = local.record.kind.clone();
    record.deleted_at = None;
    let mut latest: Option<&FieldStamp> = None;
    let mut revision = local.record.revision.max(remote.record.revision);
    for stamp in stamps.values() {
        revision = revision.max(stamp.revision);
        latest = Some(match latest {
            Some(current) if later_time(&current.updated_at, &stamp.updated_at) => current,
            _ => stamp,
        });
    }
    if let Some(stamp) = latest {
        record.updated_at = stamp.updated_at.clone();
        record.device_id = stamp.device_id.clone();
    }
    record.revision = revision;
    if later_time(&remote.record.created_at, &local.record.created_at) {
        record.created_at = local.record.created_at.clone();
    } else {
        record.created_at = remote.record.created_at.clone();
    }
    Stamped {
        record,
        fields: stamps,
    }
}

fn anchor(row: &LanRow) -> Option<SyncBase> {
    let stamped = row.local.as_ref().or(row.remote.as_ref())?;
    Some(base_from(stamped))
}

fn base_from(row: &Stamped) -> SyncBase {
    let mut base = SyncBase::from_record(&row.record);
    base.fields = row.fields.clone();
    base
}

fn combine_base_memory(
    local_base: Option<&SyncBase>,
    remote_base: Option<&SyncBase>,
) -> Option<SyncBase> {
    let mut combined = match (local_base, remote_base) {
        (Some(base), _) => base.clone(),
        (None, Some(base)) => base.clone(),
        (None, None) => return None,
    };
    if let Some(other) = remote_base {
        merge_base_memory(&mut combined, Some(other));
    }
    Some(combined)
}

fn merge_base_memory(target: &mut SyncBase, existing: Option<&SyncBase>) {
    let Some(existing) = existing else {
        return;
    };
    for device in &existing.devices {
        if !target.devices.iter().any(|d| d == device) {
            target.devices.push(device.clone());
        }
    }
    for entry in &existing.seen {
        if !target.seen.iter().any(|s| s == entry) {
            target.seen.push(entry.clone());
        }
    }
}

fn values_of(row: &Stamped) -> BTreeMap<String, Value> {
    field_values(&row.record.body)
}

fn stamp_of(row: &Stamped, field: &str) -> FieldStamp {
    row.fields.get(field).cloned().unwrap_or(FieldStamp {
        updated_at: row.record.updated_at.clone(),
        device_id: row.record.device_id.clone(),
        revision: row.record.revision,
    })
}

fn field_changed(row: &Stamped, base: Option<&SyncBase>, field: &str) -> bool {
    let Some(base) = base else {
        return true;
    };
    if base.fields.is_empty() {
        return !matches_record(&row.record, Some(base));
    }
    match (row.fields.get(field), base.fields.get(field)) {
        (Some(now), Some(was)) => now != was,
        (None, None) => false,
        _ => true,
    }
}

fn fields_changed(
    row: &Stamped,
    base: Option<&SyncBase>,
    values: &BTreeMap<String, Value>,
) -> bool {
    if base.map(|item| item.fields.is_empty()).unwrap_or(true) {
        return !matches_record(&row.record, base);
    }
    values.keys().any(|key| field_changed(row, base, key))
        || base
            .map(|item| {
                item.fields
                    .keys()
                    .any(|key| !values.contains_key(key) && field_changed(row, Some(item), key))
            })
            .unwrap_or(false)
}

fn delete_changed(row: &Stamped, base: Option<&SyncBase>) -> bool {
    match base {
        Some(base) => is_deleted(&row.record) != base.deleted,
        None => is_deleted(&row.record),
    }
}

fn matches_record(record: &SyncRecord, base: Option<&SyncBase>) -> bool {
    let Some(base) = base else {
        return false;
    };
    record.device_id == base.device_id
        && record.revision == base.revision
        && record.updated_at == base.updated_at
        && is_deleted(record) == base.deleted
}

fn seen_hit(base: &SyncBase, remote: &SyncRecord) -> bool {
    base.seen.iter().any(|seen| {
        seen.device_id == remote.device_id
            && seen.revision == remote.revision
            && seen.updated_at == remote.updated_at
            && seen.deleted == is_deleted(remote)
    })
}

fn comparable(record: &SyncRecord) -> Value {
    let mut copy = comparable_body(&record.kind, &record.body, false);
    if let Some(map) = copy.as_object_mut() {
        map.retain(|key, _| !PRIVATE_KEYS.contains(&key.as_str()));
    }
    copy
}

fn keep_both_allowed(local: &SyncRecord, remote: &SyncRecord) -> bool {
    local.kind != "history"
        && remote.kind != "history"
        && !append_only_kind(&local.kind)
        && local.kind == remote.kind
        && !is_deleted(local)
        && !is_deleted(remote)
}

fn preview_text(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "removed".into();
    };
    let text = value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string());
    if text.chars().count() > 80 {
        let trimmed: String = text.chars().take(80).collect();
        format!("{trimmed}…")
    } else {
        text
    }
}

fn flatten_truing(value: &Value, out: &mut BTreeMap<String, Value>) {
    let Some(map) = value.as_object() else {
        out.insert("truing".into(), value.clone());
        return;
    };
    for (key, child) in map {
        if key == "history" {
            let Some(rows) = child.as_array() else {
                out.insert("truing.history".into(), child.clone());
                continue;
            };
            for row in rows {
                let id = row.get("id").and_then(Value::as_str).unwrap_or("");
                if id.is_empty() {
                    continue;
                }
                out.insert(format!("truing.history.{id}"), row.clone());
            }
        } else {
            out.insert(format!("truing.{key}"), child.clone());
        }
    }
}

fn status_rank(status: MergeStatus) -> u8 {
    match status {
        MergeStatus::Conflict => 0,
        MergeStatus::Deleted => 1,
        MergeStatus::Updated => 2,
        MergeStatus::New => 3,
        MergeStatus::Unchanged => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stamp(device: &str, revision: i64, at: &str) -> FieldStamp {
        FieldStamp {
            updated_at: at.into(),
            device_id: device.into(),
            revision,
        }
    }

    fn row(
        id: &str,
        device: &str,
        revision: i64,
        at: &str,
        body: Value,
        fields: &[(&str, &str, i64, &str)],
    ) -> Stamped {
        let mut map = BTreeMap::new();
        for (key, who, rev, when) in fields {
            map.insert((*key).to_string(), stamp(who, *rev, when));
        }
        Stamped {
            record: SyncRecord {
                id: id.into(),
                kind: "rifle".into(),
                created_at: "2026-11-01T00:00:00.000Z".into(),
                updated_at: at.into(),
                revision,
                deleted_at: None,
                device_id: device.into(),
                body,
            },
            fields: map,
        }
    }

    fn base_for(row: &Stamped) -> SyncBase {
        base_from(row)
    }

    #[test]
    fn independent_fields_merge_and_the_same_sync_is_unchanged() {
        let ancestor = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Alpha", "notes": "old"}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("notes", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let base = base_for(&ancestor);
        let mut local = ancestor.clone();
        local.record.revision = 2;
        local.record.updated_at = "2026-11-01T00:00:02.000Z".into();
        local.record.body["label"] = json!("Mine");
        local
            .fields
            .insert("label".into(), stamp("desk", 2, "2026-11-01T00:00:02.000Z"));
        let mut remote = ancestor;
        remote.record.device_id = "phone".into();
        remote.record.revision = 2;
        remote.record.updated_at = "2026-11-01T00:00:03.000Z".into();
        remote.record.body["notes"] = json!("From the phone");
        remote.fields.insert(
            "notes".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        let bases = BTreeMap::from([("r".into(), base)]);
        let preview = lan_preview(
            std::slice::from_ref(&local),
            std::slice::from_ref(&remote),
            &bases,
            &bases,
        );
        assert_eq!(preview.rows[0].status, MergeStatus::Updated);
        assert!(preview.rows[0].conflicts.is_empty());
        let commit = lan_commit(&preview, &BTreeMap::new()).unwrap();
        let written = &commit.writes[0];
        assert_eq!(written.record.body["label"], "Mine");
        assert_eq!(written.record.body["notes"], "From the phone");
        let next_bases = BTreeMap::from([(written.record.id.clone(), commit.bases[0].1.clone())]);
        let again = lan_preview(
            std::slice::from_ref(written),
            std::slice::from_ref(written),
            &next_bases,
            &next_bases,
        );
        assert_eq!(again.rows[0].status, MergeStatus::Unchanged);
        let second = lan_commit(&again, &BTreeMap::new()).unwrap();
        assert!(second.writes.is_empty());
    }

    #[test]
    fn the_same_field_conflicts_until_someone_chooses() {
        let ancestor = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Alpha", "notes": "old"}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("notes", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let base = base_for(&ancestor);
        let mut local = ancestor.clone();
        local.record.body["label"] = json!("Mine");
        local.record.revision = 2;
        local
            .fields
            .insert("label".into(), stamp("desk", 2, "2026-11-01T00:00:02.000Z"));
        let mut remote = ancestor;
        remote.record.body["label"] = json!("Theirs");
        remote.record.device_id = "phone".into();
        remote.record.revision = 2;
        remote.fields.insert(
            "label".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        let bases = BTreeMap::from([("r".into(), base)]);
        let preview = lan_preview(&[local], &[remote], &bases, &bases);
        assert_eq!(preview.rows[0].status, MergeStatus::Conflict);
        assert_eq!(preview.rows[0].conflicts[0].field, "label");
        assert!(lan_commit(&preview, &BTreeMap::new()).is_err());
        let mut picks = BTreeMap::new();
        picks.insert(
            "r".into(),
            LanChoice::Fields(BTreeMap::from([("label".into(), Side::Theirs)])),
        );
        let commit = lan_commit(&preview, &picks).unwrap();
        assert_eq!(commit.writes[0].record.body["label"], "Theirs");
        assert_eq!(commit.writes[0].record.body["notes"], "old");
    }

    #[test]
    fn keep_mine_is_the_initiator_only_when_that_library_is_first() {
        let initiator = row(
            "r",
            "desk",
            2,
            "2026-11-01T00:00:02.000Z",
            json!({"label": "Initiator", "notes": "old"}),
            &[
                ("label", "desk", 2, "2026-11-01T00:00:02.000Z"),
                ("notes", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let responder = row(
            "r",
            "phone",
            2,
            "2026-11-01T00:00:03.000Z",
            json!({"label": "Responder", "notes": "old"}),
            &[
                ("label", "phone", 2, "2026-11-01T00:00:03.000Z"),
                ("notes", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let ancestor = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Shared", "notes": "old"}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("notes", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let bases = BTreeMap::from([("r".into(), base_for(&ancestor))]);
        // Both sides call lan_preview(initiator, responder).
        let agreed = lan_preview(
            std::slice::from_ref(&initiator),
            std::slice::from_ref(&responder),
            &bases,
            &bases,
        );
        let swapped = lan_preview(
            std::slice::from_ref(&responder),
            std::slice::from_ref(&initiator),
            &bases,
            &bases,
        );
        assert_eq!(agreed.rows[0].status, MergeStatus::Conflict);
        assert_eq!(
            agreed.rows[0].local.as_ref().unwrap().record.body["label"],
            "Initiator"
        );
        assert_eq!(
            swapped.rows[0].local.as_ref().unwrap().record.body["label"],
            "Responder"
        );
        let mut mine = BTreeMap::new();
        mine.insert("r".into(), LanChoice::KeepMine);
        let kept = lan_commit(&agreed, &mine).unwrap();
        let reversed = lan_commit(&swapped, &mine).unwrap();
        assert_eq!(kept.writes.len(), 1);
        assert_eq!(kept.writes[0].record.body["label"], "Initiator");
        assert_eq!(reversed.writes.len(), 1);
        assert_eq!(reversed.writes[0].record.body["label"], "Responder");
        assert_ne!(
            agreed.rows[0].local.as_ref().unwrap().record.body["label"],
            swapped.rows[0].local.as_ref().unwrap().record.body["label"]
        );
    }

    #[test]
    fn a_tombstone_applies_and_an_edit_beside_a_delete_conflicts() {
        let ancestor = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Alpha"}),
            &[("label", "desk", 1, "2026-11-01T00:00:01.000Z")],
        );
        let base = base_for(&ancestor);
        let mut deleted = ancestor.clone();
        deleted.record.deleted_at = Some("2026-11-01T00:00:04.000Z".into());
        deleted.record.revision = 2;
        deleted.record.updated_at = "2026-11-01T00:00:04.000Z".into();
        deleted.record.device_id = "phone".into();
        let bases = BTreeMap::from([("r".into(), base.clone())]);
        let preview = lan_preview(
            std::slice::from_ref(&ancestor),
            std::slice::from_ref(&deleted),
            &bases,
            &bases,
        );
        assert_eq!(preview.rows[0].status, MergeStatus::Deleted);
        let mut edited = ancestor.clone();
        edited.record.body["label"] = json!("Still here");
        edited.record.revision = 2;
        edited
            .fields
            .insert("label".into(), stamp("desk", 2, "2026-11-01T00:00:05.000Z"));
        let clash = lan_preview(&[edited], &[deleted], &bases, &bases);
        assert_eq!(clash.rows[0].status, MergeStatus::Conflict);
        assert!(!clash.rows[0].keep_both);
    }

    #[test]
    fn truing_entries_append_and_the_active_fit_can_conflict() {
        let mut ancestor = row(
            "p",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Profile", "truing": {"active": {"mv": 800}, "history": []}}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("truing.active", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        ancestor.record.kind = "profile".into();
        let base = base_for(&ancestor);
        let mut local = ancestor.clone();
        local.record.body["truing"]["history"] = json!([{"id": "h1", "summary": "desk"}]);
        local.fields.insert(
            "truing.history.h1".into(),
            stamp("desk", 2, "2026-11-01T00:00:02.000Z"),
        );
        let mut remote = ancestor;
        remote.record.device_id = "phone".into();
        remote.record.body["truing"]["history"] = json!([{"id": "h2", "summary": "phone"}]);
        remote.record.body["truing"]["active"] = json!({"mv": 810});
        remote.fields.insert(
            "truing.history.h2".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        remote.fields.insert(
            "truing.active".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        let bases = BTreeMap::from([("p".into(), base)]);
        let preview = lan_preview(&[local.clone()], &[remote.clone()], &bases, &bases);
        assert_eq!(
            preview.rows[0].status,
            MergeStatus::Updated,
            "{:?}",
            preview.rows[0].conflicts
        );
        let commit = lan_commit(&preview, &BTreeMap::new()).unwrap();
        let history = commit.writes[0].record.body["truing"]["history"]
            .as_array()
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(commit.writes[0].record.body["truing"]["active"]["mv"], 810);

        let mut both = local.clone();
        both.record.body["truing"]["active"] = json!({"mv": 790});
        both.fields.insert(
            "truing.active".into(),
            stamp("desk", 3, "2026-11-01T00:00:04.000Z"),
        );
        let clash = lan_preview(&[both], &[remote], &bases, &bases);
        assert!(clash.rows[0]
            .conflicts
            .iter()
            .any(|item| item.field == "truing.active"));
    }

    #[test]
    fn chrono_rows_append_and_a_rewritten_session_conflicts() {
        let mut local = row(
            "c1",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "String", "shots": [800]}),
            &[("label", "desk", 1, "2026-11-01T00:00:01.000Z")],
        );
        local.record.kind = "chrono".into();
        let mut remote = row(
            "c2",
            "phone",
            1,
            "2026-11-01T00:00:02.000Z",
            json!({"label": "Phone string", "shots": [801]}),
            &[("label", "phone", 1, "2026-11-01T00:00:02.000Z")],
        );
        remote.record.kind = "chrono".into();
        let preview = lan_preview(
            &[local.clone()],
            &[remote.clone()],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert!(preview
            .rows
            .iter()
            .all(|row| row.status != MergeStatus::Conflict));
        let commit = lan_commit(&preview, &BTreeMap::new()).unwrap();
        assert_eq!(commit.writes.len(), 2);

        let mut rewritten = remote.clone();
        rewritten.record.id = local.record.id.clone();
        rewritten.record.body["shots"] = json!([1]);
        rewritten.record.revision = 2;
        let base = base_for(&local);
        let mut local_edit = local.clone();
        local_edit.record.revision = 2;
        local_edit.record.body["shots"] = json!([2]);
        let bases = BTreeMap::from([(local.record.id.clone(), base)]);
        let clash = lan_preview(&[local_edit], &[rewritten], &bases, &bases);
        assert_eq!(clash.rows[0].status, MergeStatus::Conflict);
    }

    #[test]
    fn a_newer_schema_constant_matches_the_bundle() {
        assert_eq!(LAN_SCHEMA, 1);
        let _ = json!({"schema": LAN_SCHEMA});
    }

    #[test]
    fn mixed_conflict_and_one_sided_edit_preserves_auto_merged_fields() {
        let ancestor = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Alpha", "notes": "old", "caliber": "6.5"}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("notes", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("caliber", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let base = base_for(&ancestor);
        let mut local = ancestor.clone();
        local.record.revision = 2;
        local.record.body["label"] = json!("Mine");
        local
            .fields
            .insert("label".into(), stamp("desk", 2, "2026-11-01T00:00:02.000Z"));
        let mut remote = ancestor;
        remote.record.device_id = "phone".into();
        remote.record.revision = 2;
        remote.record.body["label"] = json!("Theirs");
        remote.record.body["notes"] = json!("Phone note");
        remote.fields.insert(
            "label".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        remote.fields.insert(
            "notes".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        let bases = BTreeMap::from([("r".into(), base)]);
        let preview = lan_preview(&[local], &[remote], &bases, &bases);
        assert_eq!(preview.rows[0].status, MergeStatus::Conflict);
        assert_eq!(preview.rows[0].conflicts.len(), 1);
        assert_eq!(preview.rows[0].conflicts[0].field, "label");
        let picks = BTreeMap::from([(
            "r".into(),
            LanChoice::Fields(BTreeMap::from([("label".into(), Side::Mine)])),
        )]);
        let commit = lan_commit(&preview, &picks).unwrap();
        assert_eq!(commit.writes[0].record.body["label"], "Mine");
        assert_eq!(commit.writes[0].record.body["notes"], "Phone note");
        assert_eq!(commit.writes[0].record.body["caliber"], "6.5");
    }

    #[test]
    fn keep_mine_is_not_overwritten_on_next_sync() {
        let ancestor = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Shared"}),
            &[("label", "desk", 1, "2026-11-01T00:00:01.000Z")],
        );
        let base = base_for(&ancestor);
        let mut local = ancestor.clone();
        local.record.revision = 2;
        local.record.body["label"] = json!("Mine");
        local
            .fields
            .insert("label".into(), stamp("desk", 2, "2026-11-01T00:00:02.000Z"));
        let mut remote = ancestor;
        remote.record.device_id = "phone".into();
        remote.record.revision = 2;
        remote.record.body["label"] = json!("Theirs");
        remote.fields.insert(
            "label".into(),
            stamp("phone", 2, "2026-11-01T00:00:03.000Z"),
        );
        let bases = BTreeMap::from([("r".into(), base)]);
        let preview = lan_preview(
            std::slice::from_ref(&local),
            std::slice::from_ref(&remote),
            &bases,
            &bases,
        );
        let commit = lan_commit(
            &preview,
            &BTreeMap::from([("r".into(), LanChoice::KeepMine)]),
        )
        .unwrap();
        // Propagated to responder:
        assert_eq!(commit.writes.len(), 1);
        let next_bases = BTreeMap::from([(commit.bases[0].0.clone(), commit.bases[0].1.clone())]);
        let next = lan_preview(
            std::slice::from_ref(&commit.writes[0]),
            std::slice::from_ref(&commit.writes[0]),
            &next_bases,
            &next_bases,
        );
        assert_eq!(next.rows[0].status, MergeStatus::Unchanged);
        // Even if remote still holds its old revision, local's base remembers it as seen:
        let still_old_remote = lan_preview(
            std::slice::from_ref(&local),
            std::slice::from_ref(&remote),
            &next_bases,
            &bases,
        );
        assert_eq!(still_old_remote.rows[0].status, MergeStatus::Unchanged);
    }

    #[test]
    fn reconciled_tombstone_is_not_resurrected_by_stale_peer() {
        let live = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Alpha"}),
            &[("label", "desk", 1, "2026-11-01T00:00:01.000Z")],
        );
        let mut dead = live.clone();
        dead.record.revision = 2;
        dead.record.updated_at = "2026-11-01T00:00:04.000Z".into();
        dead.record.deleted_at = Some("2026-11-01T00:00:04.000Z".into());
        let local_bases = BTreeMap::from([("r".into(), base_for(&dead))]);
        let remote_bases = BTreeMap::from([("r".into(), base_for(&live))]);
        let preview = lan_preview(&[dead], &[live], &local_bases, &remote_bases);
        assert_eq!(preview.rows[0].status, MergeStatus::Deleted);
        assert!(is_deleted(&preview.rows[0].merged.as_ref().unwrap().record));
    }

    #[test]
    fn unchanged_divergent_field_conflicts_without_initiator_bias() {
        let local = row(
            "r",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Desk"}),
            &[("label", "desk", 1, "2026-11-01T00:00:01.000Z")],
        );
        let remote = row(
            "r",
            "phone",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Phone"}),
            &[("label", "phone", 1, "2026-11-01T00:00:01.000Z")],
        );
        let local_bases = BTreeMap::from([("r".into(), base_for(&local))]);
        let remote_bases = BTreeMap::from([("r".into(), base_for(&remote))]);
        let preview = lan_preview(&[local], &[remote], &local_bases, &remote_bases);
        assert_eq!(preview.rows[0].status, MergeStatus::Conflict);
        assert_eq!(preview.rows[0].conflicts[0].field, "label");
    }

    #[test]
    fn append_only_local_delete_reports_deleted_status() {
        let mut ancestor = row(
            "c1",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "String", "shots": [800]}),
            &[("label", "desk", 1, "2026-11-01T00:00:01.000Z")],
        );
        ancestor.record.kind = "chrono".into();
        let base = base_for(&ancestor);
        let mut local_deleted = ancestor.clone();
        local_deleted.record.revision = 2;
        local_deleted.record.updated_at = "2026-11-01T00:00:05.000Z".into();
        local_deleted.record.deleted_at = Some("2026-11-01T00:00:05.000Z".into());
        let bases = BTreeMap::from([("c1".into(), base)]);
        let preview = lan_preview(&[local_deleted], &[ancestor], &bases, &bases);
        assert_eq!(preview.rows[0].status, MergeStatus::Deleted);
    }

    #[test]
    fn unchanged_commit_preserves_seen_and_devices_memory() {
        let desk = row(
            "r1",
            "desk",
            2,
            "2026-11-01T00:00:02.000Z",
            json!({"label": "Desk"}),
            &[("label", "desk", 2, "2026-11-01T00:00:02.000Z")],
        );
        let phone = row(
            "r1",
            "phone",
            2,
            "2026-11-01T00:00:03.000Z",
            json!({"label": "Phone"}),
            &[("label", "phone", 2, "2026-11-01T00:00:03.000Z")],
        );
        let preview1 = lan_preview(
            std::slice::from_ref(&desk),
            std::slice::from_ref(&phone),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let choices = BTreeMap::from([("r1".into(), LanChoice::KeepMine)]);
        let commit1 = lan_commit(&preview1, &choices).unwrap();
        let kept_base = commit1.bases[0].1.clone();
        assert_eq!(kept_base.seen.len(), 1);
        assert_eq!(kept_base.devices, vec!["phone".to_string()]);

        // Second sync is a no-op (Unchanged) — committing it must carry forward seen & devices.
        let local_bases = BTreeMap::from([("r1".into(), kept_base.clone())]);
        let preview2 = lan_preview(
            std::slice::from_ref(&desk),
            std::slice::from_ref(&desk),
            &local_bases,
            &local_bases,
        );
        assert_eq!(preview2.rows[0].status, MergeStatus::Unchanged);
        let commit2 = lan_commit(&preview2, &BTreeMap::new()).unwrap();
        let carried = &commit2.bases[0].1;
        assert_eq!(carried.seen, kept_base.seen);
        assert_eq!(carried.devices, kept_base.devices);

        // If a third device later presents the old rejected phone revision, it stays Unchanged.
        let local_bases3 = BTreeMap::from([("r1".into(), carried.clone())]);
        let preview3 = lan_preview(&[desk], &[phone], &local_bases3, &BTreeMap::new());
        assert_eq!(preview3.rows[0].status, MergeStatus::Unchanged);
    }

    #[test]
    fn field_merge_preserves_coordinates_for_both_include_location_modes() {
        use crate::sync::{merge_private, strip_private, COORD_KEYS};

        let ancestor = row(
            "a1",
            "desk",
            1,
            "2026-11-01T00:00:01.000Z",
            json!({"label": "Range", "temperature": "15 C", "latitude": 59.33, "longitude": 18.06}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("temperature", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("latitude", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("longitude", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let base = base_for(&ancestor);
        // Desk edits label LATER (t=10) without touching coordinates (still at t=1).
        let desk = row(
            "a1",
            "desk",
            2,
            "2026-11-01T00:00:10.000Z",
            json!({"label": "Home Range", "temperature": "15 C", "latitude": 59.33, "longitude": 18.06}),
            &[
                ("label", "desk", 2, "2026-11-01T00:00:10.000Z"),
                ("temperature", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("latitude", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("longitude", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        // Phone edits temperature and coordinates EARLIER (t=5) with include_location = true.
        // Desk's later unrelated label edit must NOT clobber phone's coordinate edit.
        let phone_with_coords = row(
            "a1",
            "phone",
            2,
            "2026-11-01T00:00:05.000Z",
            json!({"label": "Range", "temperature": "10 C", "latitude": 60.12, "longitude": 19.25}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("temperature", "phone", 2, "2026-11-01T00:00:05.000Z"),
                ("latitude", "phone", 2, "2026-11-01T00:00:05.000Z"),
                ("longitude", "phone", 2, "2026-11-01T00:00:05.000Z"),
            ],
        );
        let bases = BTreeMap::from([("a1".into(), base.clone())]);
        let preview_incl = lan_preview(
            std::slice::from_ref(&desk),
            &[phone_with_coords],
            &bases,
            &bases,
        );
        assert_eq!(preview_incl.rows[0].status, MergeStatus::Updated);
        let commit_incl = lan_commit(&preview_incl, &BTreeMap::new()).unwrap();
        let merged_incl = merge_private(
            "atmosphere",
            Some(&desk.record.body),
            &commit_incl.writes[0].record.body,
            true,
        );
        assert_eq!(merged_incl["label"], json!("Home Range"));
        assert_eq!(merged_incl["temperature"], json!("10 C"));
        assert_eq!(merged_incl["latitude"], json!(60.12));
        assert_eq!(merged_incl["longitude"], json!(19.25));

        // Concurrent coordinate edits on both sides surface as explicit field conflicts.
        let desk_coord_edit = row(
            "a1",
            "desk",
            2,
            "2026-11-01T00:00:10.000Z",
            json!({"label": "Range", "temperature": "15 C", "latitude": 58.0, "longitude": 18.06}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("temperature", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("latitude", "desk", 2, "2026-11-01T00:00:10.000Z"),
                ("longitude", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let phone_coord_edit = row(
            "a1",
            "phone",
            2,
            "2026-11-01T00:00:05.000Z",
            json!({"label": "Range", "temperature": "15 C", "latitude": 60.12, "longitude": 18.06}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("temperature", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("latitude", "phone", 2, "2026-11-01T00:00:05.000Z"),
                ("longitude", "desk", 1, "2026-11-01T00:00:01.000Z"),
            ],
        );
        let conflict_preview = lan_preview(&[desk_coord_edit], &[phone_coord_edit], &bases, &bases);
        assert_eq!(conflict_preview.rows[0].status, MergeStatus::Conflict);
        assert!(conflict_preview.rows[0]
            .conflicts
            .iter()
            .any(|c| c.field == "latitude"));

        // When include_location = false, both wire copies and bases strip coordinates,
        // and merge_private restores local coordinates on apply.
        let mut desk_stripped = desk.clone();
        strip_private("atmosphere", &mut desk_stripped.record.body, false);
        desk_stripped
            .fields
            .retain(|k, _| !COORD_KEYS.contains(&k.as_str()));
        let mut stripped_base = base.clone();
        stripped_base
            .fields
            .retain(|k, _| !COORD_KEYS.contains(&k.as_str()));
        let stripped_bases = BTreeMap::from([("a1".into(), stripped_base)]);
        let phone_stripped = row(
            "a1",
            "phone",
            2,
            "2026-11-01T00:00:05.000Z",
            json!({"label": "Range", "temperature": "10 C"}),
            &[
                ("label", "desk", 1, "2026-11-01T00:00:01.000Z"),
                ("temperature", "phone", 2, "2026-11-01T00:00:05.000Z"),
            ],
        );
        let preview_strip = lan_preview(
            &[desk_stripped],
            &[phone_stripped],
            &stripped_bases,
            &stripped_bases,
        );
        assert_eq!(preview_strip.rows[0].status, MergeStatus::Updated);
        let commit_strip = lan_commit(&preview_strip, &BTreeMap::new()).unwrap();
        let merged_strip = merge_private(
            "atmosphere",
            Some(&desk.record.body),
            &commit_strip.writes[0].record.body,
            false,
        );
        assert_eq!(merged_strip["latitude"], json!(59.33));
        assert_eq!(merged_strip["longitude"], json!(18.06));
    }
}
