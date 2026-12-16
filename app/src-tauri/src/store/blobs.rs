use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::records::pdf_filename;
use super::Store;

pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Avoid attempting to chmod shared system temp directories such as /tmp.
        if dir != std::env::temp_dir() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

pub(crate) fn ensure_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.is_file() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).map_err(|err| err.to_string())?;
    file.write_all(bytes).map_err(|err| err.to_string())?;
    ensure_private_file(path);
    Ok(())
}

pub(crate) fn secure_temp_dir() -> Result<PathBuf, String> {
    let dir = if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = runtime.trim();
        if !trimmed.is_empty() {
            PathBuf::from(trimmed).join("holdover/tmp")
        } else {
            fallback_temp_dir()
        }
    } else {
        fallback_temp_dir()
    };
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(&dir).map_err(|err| err.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("the temporary directory is not safe to use".into());
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|err| err.to_string())?;
    }
    Ok(dir)
}

fn fallback_temp_dir() -> PathBuf {
    if let Ok(cache) = std::env::var("XDG_CACHE_HOME") {
        let trimmed = cache.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("holdover/tmp");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join(".cache/holdover/tmp");
        }
    }
    #[cfg(all(unix, not(target_os = "android")))]
    let suffix = format!("holdover-uid-{}", unsafe { libc::geteuid() });
    #[cfg(not(all(unix, not(target_os = "android"))))]
    let suffix = format!("holdover-pid-{}", std::process::id());
    std::env::temp_dir().join(suffix)
}

pub(crate) fn write_temp_file(prefix: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = secure_temp_dir()?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let nonce = Uuid::new_v4().simple();
        let path = dir.join(format!("{prefix}-{stamp}-{pid}-{seq}-{nonce}.{ext}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut file) => {
                file.write_all(bytes).map_err(|err| err.to_string())?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("could not create a unique temporary file".into())
}

impl Store {
    pub(super) fn store_pdf(&self, file: &Value) -> Result<(String, String, u64), String> {
        let filename = pdf_filename(
            file.get("filename")
                .and_then(|v| v.as_str())
                .unwrap_or("document.pdf"),
        )?;
        let encoded = file
            .get("base64")
            .and_then(|v| v.as_str())
            .ok_or("the PDF data is missing")?;
        let bytes = decode_base64(encoded)?;
        if bytes.is_empty() {
            return Err("the PDF is empty".into());
        }
        if bytes.len() > 32 * 1024 * 1024 {
            return Err("a PDF has to be 32 MB or smaller".into());
        }
        if !bytes.starts_with(b"%PDF") {
            return Err("Holdover stores a PDF, and this file is not one".into());
        }
        let hash = self.write_blob(&bytes)?;
        Ok((hash, filename, bytes.len() as u64))
    }

    pub(crate) fn read_blob(&self, hash: &str) -> Result<Vec<u8>, String> {
        let path = self.blob_path(hash)?;
        fs::read(&path).map_err(|_| "bundle-missing-pdf".to_string())
    }

    pub(crate) fn put_blob(&self, bytes: &[u8]) -> Result<String, String> {
        self.write_blob(bytes)
    }

    fn write_blob(&self, bytes: &[u8]) -> Result<String, String> {
        static BLOB_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let hash = hex_encode(&Sha256::digest(bytes));
        let dir = self.blob_dir();
        ensure_private_dir(&dir)?;
        let path = self.blob_path(&hash)?;
        if !path.is_file() {
            let seq = BLOB_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(".{hash}.{}.{seq}.tmp", std::process::id()));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp).map_err(|err| err.to_string())?;
            file.write_all(bytes).map_err(|err| err.to_string())?;
            drop(file);
            fs::rename(&tmp, &path).map_err(|err| err.to_string())?;
        }
        ensure_private_file(&path);
        Ok(hash)
    }

    fn blob_dir(&self) -> PathBuf {
        let mut name = self
            .db_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "holdover".into());
        name.push_str(".blobs");
        self.db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(name)
    }

    pub(super) fn blob_path(&self, hash: &str) -> Result<PathBuf, String> {
        if hash.len() != 64 || !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err("the stored file name is not a hash".into());
        }
        Ok(self.blob_dir().join(hash))
    }
}

pub(super) const MAX_BASE64_INPUT_BYTES: usize = 46 * 1024 * 1024;
const MAX_BASE64_CLEANED_BYTES: usize = 44_739_244; // ceil(32 MiB / 3) * 4

pub(crate) fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    decode_base64_with_limits(text, MAX_BASE64_INPUT_BYTES, MAX_BASE64_CLEANED_BYTES)
}

pub(crate) fn decode_base64_limit(text: &str, max_raw_bytes: usize) -> Result<Vec<u8>, String> {
    let max_cleaned = max_raw_bytes.div_ceil(3).saturating_mul(4);
    let max_input = max_cleaned
        .saturating_add(max_cleaned / 16)
        .saturating_add(1024);
    let bytes = decode_base64_with_limits(text, max_input, max_cleaned)?;
    if bytes.len() > max_raw_bytes {
        return Err("the base64 data is too large".into());
    }
    Ok(bytes)
}

fn decode_base64_with_limits(
    text: &str,
    max_input_bytes: usize,
    max_cleaned_bytes: usize,
) -> Result<Vec<u8>, String> {
    if text.len() > max_input_bytes {
        return Err("the base64 data is too large".into());
    }
    let cleaned: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    if cleaned.len() > max_cleaned_bytes {
        return Err("the base64 data is too large".into());
    }
    if !cleaned.len().is_multiple_of(4) {
        return Err("the base64 data is not valid".into());
    }
    let bytes = cleaned.as_bytes();
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    let mut index = 0;
    while index < bytes.len() {
        let chunk = &bytes[index..index + 4];
        let pad = chunk.iter().filter(|byte| **byte == b'=').count();
        if pad > 2 || (pad > 0 && index + 4 != bytes.len()) {
            return Err("the base64 data is not valid".into());
        }
        let mut packed = 0u32;
        for (place, byte) in chunk.iter().enumerate() {
            let value = if *byte == b'=' {
                0
            } else {
                base64_value(*byte).ok_or("the base64 data is not valid")?
            };
            packed |= value << (18 - 6 * place);
        }
        out.push((packed >> 16) as u8);
        if pad < 2 {
            out.push((packed >> 8) as u8);
        }
        if pad < 1 {
            out.push(packed as u8);
        }
        index += 4;
    }
    Ok(out)
}

fn base64_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a') as u32 + 26),
        b'0'..=b'9' => Some((byte - b'0') as u32 + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}
