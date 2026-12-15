//! Shared durable file I/O. Read limits apply to the opened handle, not only metadata.
use anyhow::{Result, bail};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufReader, Read},
    path::Path,
};

#[cfg(test)]
pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    read_handle_bounded(fs::File::open(path)?, limit)
}

#[cfg(all(windows, test))]
pub fn read_bounded_validated(
    path: &Path,
    limit: usize,
    validate: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vec<u8>> {
    read_handle_bounded(open_validated_file(path, validate)?, limit)
}

#[cfg(windows)]
pub(crate) fn open_validated_file(
    path: &Path,
    validate: impl FnOnce(&Path) -> Result<()>,
) -> Result<fs::File> {
    let file = fs::File::open(path)?;
    validate(&opened_path(&file)?)?;
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn opened_path(file: &fs::File) -> Result<std::path::PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buffer = vec![0u16; 512];
    loop {
        let size = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if size == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if size < buffer.len() {
            return Ok(std::ffi::OsString::from_wide(&buffer[..size]).into());
        }
        if size >= 32768 {
            bail!("opened file path exceeds Windows path limit");
        }
        buffer.resize(size + 1, 0);
    }
}

fn read_handle_bounded(file: fs::File, limit: usize) -> Result<Vec<u8>> {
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
    file_state(path, limit)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(Into::into))
        .transpose()
}

/// Bound the serialized byte buffer without first materializing the full JSON.
/// None means a deterministic capacity rejection, not an I/O failure.
pub fn bounded_json<T: serde::Serialize + ?Sized>(
    value: &T,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    struct Limited {
        bytes: Vec<u8>,
        limit: usize,
        exceeded: bool,
    }
    impl std::io::Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                self.exceeded = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "JSON size limit",
                ));
            }
            let required = self.bytes.len() + bytes.len();
            if required > self.bytes.capacity() {
                let capacity = self
                    .bytes
                    .capacity()
                    .saturating_mul(2)
                    .max(256)
                    .max(required)
                    .min(self.limit);
                self.bytes.reserve_exact(capacity - self.bytes.len());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Limited {
        bytes: Vec::new(),
        limit,
        exceeded: false,
    };
    let result = serde_json::to_writer(&mut writer, value);
    if writer.exceeded {
        return Ok(None);
    }
    result?;
    Ok(Some(writer.bytes))
}

pub fn sha256(payload: &[u8]) -> String {
    hex::encode(Sha256::digest(payload))
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    sha256_file_checked(path, || Ok(())).map_err(std::io::Error::other)
}

pub fn sha256_file_checked(path: &Path, mut check: impl FnMut() -> Result<()>) -> Result<String> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024].into_boxed_slice();
    loop {
        check()?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Open ordinary files without following a final reparse point on Windows.
/// A dangling link is not a missing file.
pub(crate) fn open_ordinary_file(path: &Path) -> Result<Option<fs::File>> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let meta = file.metadata()?;
        if meta.file_attributes() & 0x400 != 0 || !meta.is_file() {
            bail!("expected an ordinary file: {}", path.display());
        }
        Ok(Some(file))
    }
    #[cfg(not(windows))]
    {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            bail!("expected an ordinary file: {}", path.display());
        }
        Ok(Some(fs::File::open(path)?))
    }
}

pub fn file_state(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    open_ordinary_file(path)?
        .map(|file| read_handle_bounded(file, limit))
        .transpose()
}

// Compare exact bytes in bounded chunks, without allocating a copy of the
// receipt store or another large preimage for every atomic replacement.
fn matches_file_state(path: &Path, expected: Option<&[u8]>) -> Result<bool> {
    match (open_ordinary_file(path)?, expected) {
        (None, None) => Ok(true),
        (Some(mut file), Some(expected)) => {
            if file.metadata()?.len() != expected.len() as u64 {
                return Ok(false);
            }
            let mut buffer = [0u8; 64 * 1024];
            for chunk in expected.chunks(buffer.len()) {
                file.read_exact(&mut buffer[..chunk.len()])?;
                if buffer[..chunk.len()] != *chunk {
                    return Ok(false);
                }
            }
            Ok(file.read(&mut buffer[..1])? == 0)
        }
        _ => Ok(false),
    }
}

pub fn check_file_state(path: &Path, expected: Option<&[u8]>) -> Result<()> {
    if !matches_file_state(path, expected).unwrap_or(false) {
        bail!("File changed after validation: {}", path.display());
    }
    Ok(())
}

/// Compute an exact ordinary-file fingerprint without materializing its contents.
pub fn file_fingerprint(path: &Path, limit: usize) -> Result<Option<(u64, String)>> {
    let Some(mut file) = open_ordinary_file(path)? else {
        return Ok(None);
    };
    let size = file.metadata()?.len();
    if size > limit as u64 {
        bail!("File is larger than {limit} bytes");
    }
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut remaining = size;
    while remaining != 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }
    if file.read(&mut buffer[..1])? != 0 {
        bail!("File changed during fingerprint");
    }
    Ok(Some((size, hex::encode(hash.finalize()))))
}

pub fn delete_checked(path: &Path, expected: &[u8]) -> Result<()> {
    check_file_state(path, Some(expected))?;
    fs::remove_file(path)?;
    Ok(())
}

pub fn atomic_write_checked(path: &Path, payload: &[u8], expected: Option<&[u8]>) -> Result<()> {
    use std::io::Write;
    atomic_write_impl(
        path,
        || check_file_state(path, expected),
        expected.is_none(),
        expected.is_some(),
        true,
        |file| Ok(file.write_all(payload)?),
    )
}

pub fn atomic_write(path: &Path, payload: &[u8]) -> Result<()> {
    use std::io::Write;
    atomic_write_impl(
        path,
        || Ok(()),
        false,
        false,
        true,
        |file| Ok(file.write_all(payload)?),
    )
}

/// Publish a new, durably flushed file with no replace-existing semantics.
/// Stream the contents into the temporary file instead of assembling a second buffer.
pub fn atomic_write_new_with(
    path: &Path,
    writer: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    atomic_write_impl(
        path,
        || check_file_state(path, None),
        true,
        false,
        true,
        writer,
    )
}

/// New-file publication with a caller's path/authorization validation at both
/// staging and the final no-replace rename.
pub fn atomic_write_new_checked(
    path: &Path,
    payload: &[u8],
    validate: impl Fn() -> Result<()>,
) -> Result<()> {
    use std::io::Write;
    atomic_write_impl(
        path,
        || {
            validate()?;
            check_file_state(path, None)
        },
        true,
        false,
        false,
        |file| Ok(file.write_all(payload)?),
    )
}

fn atomic_write_impl(
    path: &Path,
    validate: impl Fn() -> Result<()>,
    no_replace: bool,
    preserve_metadata: bool,
    create_parent: bool,
    writer: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    if create_parent && let Some(parent) = path.parent() {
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
    let mut owns_temp = false;
    let result = (|| -> Result<()> {
        validate()?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        owns_temp = true;
        #[cfg(windows)]
        if preserve_metadata {
            // Restrict the staged payload before writing it. Do not silently
            // fall back to a file with the parent directory's permissions.
            copy_dacl(path, &temp)?;
        }
        #[cfg(not(windows))]
        if preserve_metadata {
            file.set_permissions(fs::metadata(path)?.permissions())?;
        }
        writer(&mut file)?;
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
            if preserve_metadata {
                validate()?;
                return replace_preserving(path, &temp, &to, &from);
            }
            let mut moved = false;
            for attempt in 0..20 {
                validate()?;
                let ok = unsafe {
                    MoveFileExW(
                        from.as_ptr(),
                        to.as_ptr(),
                        MOVEFILE_WRITE_THROUGH
                            | if no_replace {
                                0
                            } else {
                                MOVEFILE_REPLACE_EXISTING
                            },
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
        {
            validate()?;
            if no_replace {
                fs::hard_link(&temp, path)?;
                fs::remove_file(&temp)?;
            } else {
                fs::rename(&temp, path)?;
            }
        }
        Ok(())
    })();
    if result.is_err() && owns_temp {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Private JSON snapshots retain their original schema. Loading never
/// silently replaces malformed state; publication is conditional on the last
/// known disk fingerprint, and serialization is streamed through a bounded
/// writer instead of materializing another complete JSON buffer.
pub(crate) struct JsonStore {
    path: std::path::PathBuf,
    limit: usize,
    state: parking_lot::Mutex<Option<Option<(u64, String)>>>,
}
impl JsonStore {
    pub fn load<T: DeserializeOwned>(path: std::path::PathBuf, limit: usize) -> (Self, Option<T>) {
        let loaded = (|| -> Result<_> {
            match file_state(&path, limit)? {
                None => Ok((None, None)),
                Some(bytes) => {
                    let value = serde_json::from_slice::<T>(&bytes)?;
                    Ok((Some((bytes.len() as u64, sha256(&bytes))), Some(value)))
                }
            }
        })();
        let (state, value) = match loaded {
            Ok((fingerprint, value)) => (Some(fingerprint), value),
            Err(_) => (None, None),
        };
        (
            Self {
                path,
                limit,
                state: parking_lot::Mutex::new(state),
            },
            value,
        )
    }
    pub fn available(&self) -> bool {
        self.state.lock().is_some()
    }
    pub fn invalidate(&self) {
        *self.state.lock() = None;
    }
    pub fn verify(&self) -> Result<()> {
        let mut state = self.state.lock();
        let Some(expected) = &*state else {
            bail!("durable JSON storage unavailable; existing state preserved");
        };
        if !matches!(file_fingerprint(&self.path, self.limit), Ok(ref actual) if actual == expected)
        {
            *state = None;
            bail!("durable JSON file changed externally; existing state preserved");
        }
        Ok(())
    }
    pub fn save<T: serde::Serialize + ?Sized>(&self, value: &T) -> Result<()> {
        use std::io::{BufWriter, Write};
        struct Output<'a> {
            file: &'a mut fs::File,
            hash: Sha256,
            count: usize,
            limit: usize,
        }
        impl Write for Output<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > self.limit.saturating_sub(self.count) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "durable JSON size limit",
                    ));
                }
                let n = self.file.write(bytes)?;
                self.hash.update(&bytes[..n]);
                self.count += n;
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.file.flush()
            }
        }
        let mut state = self.state.lock();
        let Some(expected) = &*state else {
            bail!("durable JSON storage unavailable; existing state preserved");
        };
        let mut fingerprint = None;
        let result = atomic_write_impl(
            &self.path,
            || {
                if file_fingerprint(&self.path, self.limit)? != *expected {
                    bail!("durable JSON file changed externally; existing state preserved");
                }
                Ok(())
            },
            expected.is_none(),
            false,
            true,
            |file| {
                let mut output = Output {
                    file,
                    hash: Sha256::new(),
                    count: 0,
                    limit: self.limit,
                };
                {
                    let mut buffer = BufWriter::with_capacity(64 * 1024, &mut output);
                    serde_json::to_writer(&mut buffer, value)?;
                    buffer.flush()?;
                }
                fingerprint = Some((output.count as u64, hex::encode(output.hash.finalize())));
                Ok(())
            },
        );
        if result.is_ok() {
            *state = Some(fingerprint);
        } else {
            *state = None;
        }
        result
    }
}

#[cfg(windows)]
pub(crate) fn copy_dacl(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetFileSecurityW, GetSecurityDescriptorControl,
        PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, SetFileSecurityW,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut required = 0u32;
    unsafe {
        GetFileSecurityW(
            source.as_ptr(),
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut required,
        );
    }
    if required == 0 || required > 1024 * 1024 {
        bail!("could not read bounded source DACL");
    }
    // SECURITY_DESCRIPTOR requires native alignment.
    let mut descriptor = vec![0usize; (required as usize).div_ceil(std::mem::size_of::<usize>())];
    let ptr = descriptor.as_mut_ptr().cast();
    if unsafe {
        GetFileSecurityW(
            source.as_ptr(),
            DACL_SECURITY_INFORMATION,
            ptr,
            required,
            &mut required,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut control = 0u16;
    let mut revision = 0u32;
    if unsafe { GetSecurityDescriptorControl(ptr, &mut control, &mut revision) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let flags = DACL_SECURITY_INFORMATION
        | if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
    if unsafe { SetFileSecurityW(destination.as_ptr(), flags, ptr) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
fn replace_preserving(
    path: &Path,
    temp: &Path,
    target_wide: &[u16],
    temp_wide: &[u16],
) -> Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
        MOVEFILE_WRITE_THROUGH, MoveFileExW, ReplaceFileW, SetFileAttributesW,
    };
    let attrs = fs::metadata(path)?.file_attributes();
    if attrs & FILE_ATTRIBUTE_READONLY != 0 {
        bail!("refusing to replace a read-only file: {}", path.display());
    }
    let basic = attrs
        & (FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_SYSTEM
            | FILE_ATTRIBUTE_ARCHIVE
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED);
    if unsafe {
        SetFileAttributesW(
            temp_wide.as_ptr(),
            if basic == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                basic
            },
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let backup = path.with_file_name(format!(
        ".webjk-replace-{}.bak",
        uuid::Uuid::new_v4().simple()
    ));
    let backup_wide: Vec<u16> = backup.as_os_str().encode_wide().chain(Some(0)).collect();
    // ReplaceFile merges creation time, DACLs, compression/encryption and named
    // streams. Never ignore ACL/merge errors. A backup protects the original
    // against the API's documented partial-rename failure modes.
    if unsafe {
        ReplaceFileW(
            target_wide.as_ptr(),
            temp_wide.as_ptr(),
            backup_wide.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        let error = std::io::Error::last_os_error();
        if fs::symlink_metadata(&backup).is_ok() {
            // No replace-existing flag: a newly created target is never clobbered.
            if unsafe {
                MoveFileExW(
                    backup_wide.as_ptr(),
                    target_wide.as_ptr(),
                    MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                bail!(
                    "file replacement failed: {error}; original preserved at {}",
                    backup.display()
                );
            }
        }
        return Err(error.into());
    }
    if let Err(error) = fs::remove_file(&backup) {
        // The new file is already published. Do not report a failed mutation
        // and cause a retry; retain the complete old file for manual cleanup.
        eprintln!(
            "warning: replaced file backup retained at {}: {error}",
            backup.display()
        );
    }
    debug_assert!(!temp.exists());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual real file comparison benchmark"]
    fn benchmark_streaming_file_comparison() -> Result<()> {
        use std::time::Instant;
        let root = std::env::temp_dir().join(format!("wjk-stream-bench-{}", uuid::Uuid::new_v4()));
        let path = root.join("payload");
        let bytes = vec![0x5a; 8 * 1024 * 1024];
        atomic_write(&path, &bytes)?;
        let mut before = Vec::new();
        let mut after = Vec::new();
        for trial in 0..31 {
            for streaming in if trial % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            } {
                let start = Instant::now();
                if streaming {
                    check_file_state(&path, Some(&bytes))?;
                    after.push(start.elapsed().as_secs_f64() * 1000.0);
                } else {
                    assert_eq!(
                        file_state(&path, bytes.len())?.as_deref(),
                        Some(bytes.as_slice())
                    );
                    before.push(start.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
        before.sort_by(f64::total_cmp);
        after.sort_by(f64::total_cmp);
        println!(
            "FILE_COMPARE 8MiB snapshot_p50_ms={:.3} streaming_p50_ms={:.3} scratch_bytes=65536 prior_payload_bytes={}",
            before[15],
            after[15],
            bytes.len()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn disk_full_during_staging_preserves_original_and_removes_partial_file() -> Result<()> {
        use std::io::Write;
        let root = std::env::temp_dir().join(format!("wjk-disk-full-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let existing = root.join("existing.txt");
        let new = root.join("new.txt");
        fs::write(&existing, b"original")?;
        for (path, no_replace, preserve_metadata) in [(&existing, false, true), (&new, true, false)]
        {
            let result = atomic_write_impl(
                path,
                || Ok(()),
                no_replace,
                preserve_metadata,
                false,
                |file| {
                    file.write_all(b"partially staged bytes")?;
                    // Inject a disk-full error at the actual publication boundary
                    // without exhausting the user's drive.
                    #[cfg(windows)]
                    let disk_full = std::io::Error::from_raw_os_error(112);
                    #[cfg(not(windows))]
                    let disk_full = std::io::Error::from_raw_os_error(28);
                    Err(disk_full.into())
                },
            );
            assert!(result.is_err());
            assert_eq!(fs::read(&existing)?, b"original");
            assert!(!new.exists());
            assert_eq!(fs::read_dir(&root)?.count(), 1);
        }
        atomic_write(&existing, b"retry succeeded")?;
        assert_eq!(fs::read(&existing)?, b"retry succeeded");
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn streamed_json_preserves_external_state_and_never_exceeds_budget() -> Result<()> {
        let root = std::env::temp_dir().join(format!("wjk-json-store-{}", uuid::Uuid::new_v4()));
        let path = root.join("snapshot.json");
        let (store, value) = JsonStore::load::<serde_json::Value>(path.clone(), 1024);
        assert!(value.is_none());
        store.save(&serde_json::json!({"text":"한글🙂","count":1}))?;
        let durable = fs::read(&path)?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&durable)?["count"],
            1
        );
        assert!(
            store
                .save(&serde_json::json!({"text":"x".repeat(2048)}))
                .is_err()
        );
        assert_eq!(fs::read(&path)?, durable);
        let (store, _) = JsonStore::load::<serde_json::Value>(path.clone(), 1024);
        fs::write(&path, b"external")?;
        assert!(store.verify().is_err());
        assert!(!store.available());
        assert!(store.save(&serde_json::json!({})).is_err());
        assert_eq!(fs::read(&path)?, b"external");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn streaming_state_matches_exact_bytes_and_distinguishes_empty_missing() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-stream-check-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let file = root.join("test.bin");
        assert!(check_file_state(&file, None).is_ok());
        assert!(check_file_state(&file, Some(b"")).is_err());
        atomic_write_new_with(&file, |_| Ok(()))?;
        assert!(check_file_state(&file, None).is_err());
        assert!(check_file_state(&file, Some(b"")).is_ok());
        let payload = vec![0x5a; 8 * 1024 * 1024];
        atomic_write(&file, &payload)?;
        check_file_state(&file, Some(&payload))?;
        assert_eq!(
            file_fingerprint(&file, payload.len())?,
            Some((payload.len() as u64, sha256(&payload)))
        );
        let mut changed = payload.clone();
        *changed.last_mut().unwrap() = 0;
        assert!(check_file_state(&file, Some(&changed)).is_err());
        assert!(file_fingerprint(&file, 1).is_err());
        assert!(atomic_write_new_with(&file, |_| panic!("existing target")).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn checked_read_validates_opened_path_before_payload() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-opened-path-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let file = root.join("file.txt");
        fs::write(&file, b"fixture")?;
        let canonical = file.canonicalize()?;
        assert!(
            read_bounded_validated(&file, 16, |path| {
                assert_eq!(path, canonical);
                bail!("denied by opened handle policy")
            })
            .is_err()
        );
        assert_eq!(
            read_bounded_validated(&file, 16, |path| {
                assert_eq!(path, canonical);
                Ok(())
            })?,
            b"fixture"
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn checked_write_rejects_changed_or_new_destination() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-checked-write-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("file");
        atomic_write_checked(&path, b"first", None)?;
        assert!(atomic_write_checked(&path, b"clobber", None).is_err());
        assert!(atomic_write_checked(&path, b"clobber", Some(b"stale")).is_err());
        assert!(delete_checked(&path, b"stale").is_err());
        assert_eq!(fs::read(&path)?, b"first");
        atomic_write_checked(&path, b"second", Some(b"first"))?;
        delete_checked(&path, b"second")?;
        assert!(!path.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn checked_replace_preserves_ntfs_streams_creation_and_protected_dacl() -> Result<()> {
        use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetFileSecurityW, GetSecurityDescriptorControl,
            SE_DACL_PROTECTED,
        };
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        fn descriptor(path: &Path) -> Result<(Vec<u8>, u16)> {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut size = 0;
            unsafe {
                GetFileSecurityW(
                    wide.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    0,
                    &mut size,
                );
            }
            let mut data = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
            let ptr = data.as_mut_ptr().cast();
            if unsafe {
                GetFileSecurityW(
                    wide.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    ptr,
                    size,
                    &mut size,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut control = 0;
            let mut revision = 0;
            assert_ne!(
                unsafe { GetSecurityDescriptorControl(ptr, &mut control, &mut revision) },
                0
            );
            let bytes =
                unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), size as usize) };
            Ok((bytes.to_vec(), control))
        }
        let root = std::env::temp_dir().join(format!("webjk-metadata-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("file.txt");
        let stream = root.join("file.txt:fixture");
        fs::write(&path, b"old")?;
        fs::write(&stream, b"named stream")?;
        let output = std::process::Command::new("icacls.exe")
            .arg(&path)
            .arg("/inheritance:d")
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let before = descriptor(&path)?;
        assert_ne!(before.1 & SE_DACL_PROTECTED, 0);
        let created = fs::metadata(&path)?.creation_time();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        assert_ne!(
            unsafe {
                windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                    wide.as_ptr(),
                    FILE_ATTRIBUTE_HIDDEN,
                )
            },
            0
        );
        atomic_write_checked(&path, b"updated", Some(b"old"))?;
        assert_eq!(fs::read(&path)?, b"updated");
        assert_eq!(fs::read(&stream)?, b"named stream");
        assert_eq!(fs::metadata(&path)?.creation_time(), created);
        assert_ne!(
            fs::metadata(&path)?.file_attributes() & FILE_ATTRIBUTE_HIDDEN,
            0
        );
        assert_eq!(descriptor(&path)?, before);
        let mut permissions = fs::metadata(&path)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions.clone())?;
        assert!(atomic_write_checked(&path, b"denied", Some(b"updated")).is_err());
        assert_eq!(fs::read(&path)?, b"updated");
        assert!(fs::metadata(&path)?.permissions().readonly());
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions)?;
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        fs::remove_dir_all(root)?;
        Ok(())
    }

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
