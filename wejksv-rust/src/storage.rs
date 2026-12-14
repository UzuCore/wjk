//! Shared durable file I/O. Read limits apply to the opened handle, not only metadata.
use anyhow::{Result, bail};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufReader, Read},
    path::Path,
};

pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    if size > limit as u64 {
        bail!("File is larger than {limit} bytes")
    }
    let mut payload = Vec::with_capacity((size as usize).saturating_add(1));
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut payload)?;
    if payload.len() > limit {
        bail!("File is larger than {limit} bytes")
    }
    Ok(payload)
}

pub fn read_optional_json<T: DeserializeOwned>(path: &Path, limit: usize) -> Result<Option<T>> {
    match read_bounded(path, limit) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub fn sha256(payload: &[u8]) -> String {
    hex::encode(Sha256::digest(payload))
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024].into_boxed_slice();
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn atomic_write(path: &Path, payload: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("webjk");
    let temp = path.with_file_name(format!(
        ".{name}.webjk-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    use std::io::Write;
    let mut owns_temp = false;
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        owns_temp = true;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            };
            let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut moved = false;
            for attempt in 0..20 {
                let ok = unsafe {
                    MoveFileExW(
                        from.as_ptr(),
                        to.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                };
                if ok != 0 {
                    moved = true;
                    break;
                }
                let error = std::io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(5 | 32 | 33)) || attempt == 19 {
                    return Err(error.into());
                }
                std::thread::sleep(std::time::Duration::from_millis((attempt + 1) as u64));
            }
            if !moved {
                bail!("atomic file replacement did not complete");
            }
        }
        #[cfg(not(windows))]
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() && owns_temp {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_read_and_optional_json_preserve_invalid_data() {
        let root = std::env::temp_dir().join(format!("webjk-storage-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("state.json");
        assert!(
            read_optional_json::<serde_json::Value>(&path, 8)
                .unwrap()
                .is_none()
        );
        fs::write(&path, b"12345678").unwrap();
        assert_eq!(read_bounded(&path, 8).unwrap(), b"12345678");
        assert!(read_bounded(&path, 7).is_err());
        assert_eq!(sha256_file(&path).unwrap(), sha256(b"12345678"));
        fs::write(&path, b"[broken").unwrap();
        assert!(read_optional_json::<serde_json::Value>(&path, 8).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"[broken");
        fs::remove_dir_all(root).unwrap();
    }
}
