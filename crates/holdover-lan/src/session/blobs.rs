//! Chunked multi-frame attachment blob exchange and hash validation.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

use holdover_core::{referenced_blobs, LanCommit, SyncRecord};
use serde_json::Value;

use super::wire::{msg_code, msg_type, send_wire, BlobChunkIn, WireOut};
use super::Catalog;
use crate::tls::{read_json, sha256_hex, ClientStream, LanError, ServerStream};

/// Maximum raw size of a single synced attachment (matches bundle MAX_ENTRY).
const MAX_BLOB_BYTES: usize = 32 * 1024 * 1024;

/// Raw bytes per blob chunk frame (4 MiB raw -> ~5.3 MiB base64, well under MAX_FRAME).
pub(super) const BLOB_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of distinct attachment blobs exchanged in a single sync session.
pub(super) const MAX_BLOBS: usize = 512;

/// Maximum total raw blob bytes buffered in memory during a single sync session.
pub(super) const MAX_TOTAL_BLOB_BYTES: usize = 256 * 1024 * 1024;

fn committed_blobs(commit: &LanCommit) -> BTreeSet<String> {
    let records: Vec<SyncRecord> = commit.writes.iter().map(|row| row.record.clone()).collect();
    referenced_blobs(&records).into_iter().collect()
}

pub(super) fn parse_asked_hashes(
    message: &Value,
    allowed: &BTreeSet<String>,
) -> Result<Vec<String>, LanError> {
    if msg_type(message) != Some("need") {
        return Err(LanError::new("disconnected"));
    }
    let Some(items) = message.get("hashes").and_then(Value::as_array) else {
        return Err(LanError::new("blob"));
    };
    if items.len() > MAX_BLOBS {
        return Err(LanError::new("blob"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(hash) = item.as_str() else {
            return Err(LanError::new("blob"));
        };
        if !allowed.contains(hash) {
            return Err(LanError::new("blob"));
        }
        if seen.insert(hash.to_string()) {
            out.push(hash.to_string());
        }
    }
    Ok(out)
}

fn send_blobs<C: Catalog, W: Write>(
    stream: &mut W,
    catalog: &C,
    asked: &[String],
) -> Result<(), LanError> {
    for hash in asked {
        let bytes = match catalog.blob(hash)? {
            Some(bytes)
                if bytes.len() <= MAX_BLOB_BYTES
                    && sha256_hex(&bytes) == *hash
                    && attachment_ok(&bytes) =>
            {
                bytes
            }
            _ => {
                let _ = send_wire(stream, &WireOut::Failed { code: "blob" });
                return Err(LanError::new("blob"));
            }
        };
        let total_chunks = bytes.len().div_ceil(BLOB_CHUNK_BYTES).max(1);
        for (idx, chunk) in bytes.chunks(BLOB_CHUNK_BYTES).enumerate() {
            let is_final = idx + 1 == total_chunks;
            send_wire(
                stream,
                &WireOut::BlobChunk {
                    hash,
                    b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, chunk),
                    is_final,
                },
            )?;
        }
    }
    send_wire(stream, &WireOut::BlobsDone)
}

pub(super) fn recv_blobs<R: Read>(
    stream: &mut R,
    need: &[String],
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    recv_blobs_with_limits(
        stream,
        need,
        MAX_BLOBS,
        MAX_TOTAL_BLOB_BYTES,
        BLOB_CHUNK_BYTES,
    )
}

pub(super) fn recv_blobs_with_limits<R: Read>(
    stream: &mut R,
    need: &[String],
    max_blobs: usize,
    max_total_bytes: usize,
    max_chunk_bytes: usize,
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    let expected: BTreeSet<String> = need.iter().cloned().collect();
    if expected.len() > max_blobs {
        return Err(LanError::new("blob"));
    }
    let mut partial: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut completed: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(expected.len());
    let mut total_bytes: usize = 0;
    let max_b64_len = max_chunk_bytes.div_ceil(3).saturating_mul(4);
    loop {
        let msg = read_json(stream)?;
        match msg_type(&msg) {
            Some("failed") => {
                return Err(LanError::new(msg_code(&msg, "blob")));
            }
            Some("blobs-done") => break,
            Some("blob-chunk") => {
                let chunk_msg: BlobChunkIn =
                    serde_json::from_value(msg).map_err(|_| LanError::new("blob"))?;
                if !expected.contains(&chunk_msg.hash) || completed.contains(&chunk_msg.hash) {
                    return Err(LanError::new("blob"));
                }
                if chunk_msg.b64.len() > max_b64_len {
                    return Err(LanError::new("blob"));
                }
                let chunk = base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    &chunk_msg.b64,
                )
                .map_err(|_| LanError::new("blob"))?;
                if chunk.len() > max_chunk_bytes {
                    return Err(LanError::new("blob"));
                }
                let next_total = total_bytes.saturating_add(chunk.len());
                if next_total > max_total_bytes {
                    return Err(LanError::new("blob"));
                }
                let buf = partial.entry(chunk_msg.hash.clone()).or_default();
                if buf.len().saturating_add(chunk.len()) > MAX_BLOB_BYTES {
                    return Err(LanError::new("blob"));
                }
                total_bytes = next_total;
                buf.extend_from_slice(&chunk);
                if chunk_msg.is_final {
                    let bytes = partial.remove(&chunk_msg.hash).unwrap_or_default();
                    if sha256_hex(&bytes) != chunk_msg.hash || !attachment_ok(&bytes) {
                        return Err(LanError::new("blob"));
                    }
                    completed.insert(chunk_msg.hash.clone());
                    out.push((chunk_msg.hash, bytes));
                }
            }
            _ => return Err(LanError::new("disconnected")),
        }
    }
    if !partial.is_empty() || completed.len() != expected.len() {
        return Err(LanError::new("blob"));
    }
    Ok(out)
}

pub(super) fn exchange_blobs<C: Catalog>(
    stream: &mut ServerStream,
    catalog: &C,
    commit: &LanCommit,
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    let allowed = committed_blobs(commit);
    let need = missing(catalog, commit)?;
    send_wire(stream, &WireOut::Need { hashes: &need })?;
    let got = recv_blobs(stream, &need)?;
    let ask = read_json(stream)?;
    let asked = match parse_asked_hashes(&ask, &allowed) {
        Ok(asked) => asked,
        Err(err) => {
            let _ = send_wire(stream, &WireOut::Failed { code: "blob" });
            return Err(err);
        }
    };
    send_blobs(stream, catalog, &asked)?;
    Ok(got)
}

pub(super) fn finish_blobs<C: Catalog>(
    stream: &mut ClientStream,
    catalog: &C,
    commit: &LanCommit,
    first: &Value,
) -> Result<Vec<(String, Vec<u8>)>, LanError> {
    let allowed = committed_blobs(commit);
    let asked = match parse_asked_hashes(first, &allowed) {
        Ok(asked) => asked,
        Err(err) => {
            let _ = send_wire(stream, &WireOut::Failed { code: "blob" });
            return Err(err);
        }
    };
    send_blobs(stream, catalog, &asked)?;
    let need = missing(catalog, commit)?;
    send_wire(stream, &WireOut::Need { hashes: &need })?;
    recv_blobs(stream, &need)
}

fn missing<C: Catalog>(catalog: &C, commit: &LanCommit) -> Result<Vec<String>, LanError> {
    let records: Vec<SyncRecord> = commit.writes.iter().map(|row| row.record.clone()).collect();
    let mut need = Vec::new();
    for hash in referenced_blobs(&records) {
        match catalog.blob(&hash)? {
            Some(bytes) if sha256_hex(&bytes) == hash => {}
            _ => {
                need.push(hash);
                if need.len() > MAX_BLOBS {
                    return Err(LanError::new("blob"));
                }
            }
        }
    }
    Ok(need)
}

fn attachment_ok(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF")
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}
