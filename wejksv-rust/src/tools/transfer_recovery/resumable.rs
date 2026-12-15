//! Opt-in, non-overwriting regular-file copy with durable stage identity and
//! prefix validation. Existing native copy/move behavior is unchanged.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};

const CHUNK: usize = 1024 * 1024;
const CHECKPOINT: u64 = 16 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct ResumeState {
    source_size: u64,
    source_sha256: String,
    source_attributes: u32,
    source_creation_time: u64,
    source_write_time: u64,
    stage_id: Identity,
    payload_id: Identity,
    checkpoint_bytes: u64,
}
impl ResumeState {
    pub(super) fn valid(&self) -> bool {
        self.source_sha256.len() == 64
            && self.source_sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && self.stage_id.directory
            && !self.payload_id.directory
            && self.checkpoint_bytes <= self.source_size
    }
    pub(super) fn row(&self) -> Value {
        json!({"source_size":self.source_size,"checkpoint_bytes":self.checkpoint_bytes,
            "source_sha256":self.source_sha256,"copy_only":true,"overwrite":false})
    }
}
fn invalid(message: &str) -> anyhow::Error {
    user(ToolErrorKind::InvalidInput, message)
}
fn hash(file: &mut fs::File, expected: u64, check: &impl Fn() -> Result<()>) -> Result<String> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    let mut bytes = 0u64;
    loop {
        check()?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes = bytes.saturating_add(count as u64);
        if bytes > expected {
            bail!("resumable file length changed");
        }
        digest.update(&buffer[..count]);
    }
    if bytes != expected {
        bail!("resumable file length changed");
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(hex::encode(digest.finalize()))
}
#[cfg(windows)]
fn source_metadata(file: &fs::File, path: &Path) -> Result<(u64, u32, u64, u64)> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_SYSTEM,
    };
    let m = file.metadata()?;
    let allowed = FILE_ATTRIBUTE_ARCHIVE
        | FILE_ATTRIBUTE_NORMAL
        | FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    if !m.is_file() || super::is_reparse(&m) || m.file_attributes() & !allowed != 0 {
        return Err(invalid(
            "resumable copy supports only ordinary writable-attribute files; use native copy for read-only, sparse, compressed, encrypted or other special files",
        ));
    }
    if has_named_stream(path)? {
        return Err(invalid(
            "resumable copy does not support alternate data streams; use native copy",
        ));
    }
    Ok((
        m.len(),
        m.file_attributes(),
        m.creation_time(),
        m.last_write_time(),
    ))
}
#[cfg(windows)]
fn has_named_stream(path: &Path) -> Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard,
            WIN32_FIND_STREAM_DATA,
        },
    };
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let handle = unsafe {
        FindFirstStreamW(
            wide.as_ptr(),
            FindStreamInfoStandard,
            (&mut data as *mut WIN32_FIND_STREAM_DATA).cast(),
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = std::io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(1 | 38 | 50)) {
            return Ok(false);
        }
        return Err(error.into());
    }
    struct Guard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                FindClose(self.0);
            }
        }
    }
    let guard = Guard(handle);
    loop {
        let n = data
            .cStreamName
            .iter()
            .position(|&c| c == 0)
            .context("unterminated stream name")?;
        if String::from_utf16_lossy(&data.cStreamName[..n]) != "::$DATA" {
            return Ok(true);
        }
        if unsafe { FindNextStreamW(guard.0, (&mut data as *mut WIN32_FIND_STREAM_DATA).cast()) }
            == 0
        {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(38) {
                return Ok(false);
            }
            return Err(error.into());
        }
    }
}
#[cfg(windows)]
fn open(paths: &Paths, path: &Path, writable: bool, create: bool) -> Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    };
    if writable {
        paths.require_write(path)?;
    } else {
        paths.require_read(path)?;
    }
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(writable)
        .create_new(create)
        .share_mode(FILE_SHARE_READ | if writable { FILE_SHARE_DELETE } else { 0 })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path)?;
    let expected = path.canonicalize()?;
    let opened = crate::storage::opened_path(&file)?;
    if expected != opened || super::is_reparse(&file.metadata()?) || !file.metadata()?.is_file() {
        bail!("resumable file identity changed");
    }
    if writable {
        paths.require_write(&opened)?;
    } else {
        paths.require_read(&opened)?;
    }
    Ok(file)
}
#[cfg(windows)]
fn validate_paths(
    paths: &Paths,
    record: &Record,
    digest: Option<&str>,
    references: &[&str],
) -> Result<()> {
    record.parents_match()?;
    paths.require_read(&record.source)?;
    paths.require_write(&record.destination)?;
    paths.require_subtree(&record.stage(), true)?;
    paths.require_nonoverlapping_paths(&record.source, &record.destination)?;
    paths.require_context(
        references,
        &[record.source.clone(), record.destination.clone()],
        digest,
    )?;
    if identity(&record.source)?.as_ref() != Some(&record.source_id)
        || identity(&record.destination)?.is_some()
    {
        return Err(invalid(
            "source identity changed or destination exists; resumable copy never overwrites",
        ));
    }
    Ok(())
}
#[cfg(windows)]
fn apply_times_attributes(
    source: &fs::File,
    payload: &fs::File,
    path: &Path,
    attributes: u32,
) -> Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::FileTimesExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, SetFileAttributesW};
    let m = source.metadata()?;
    payload.set_times(
        fs::FileTimes::new()
            .set_created(m.created()?)
            .set_modified(m.modified()?)
            .set_accessed(m.accessed()?),
    )?;
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    if unsafe {
        SetFileAttributesW(
            wide.as_ptr(),
            if attributes == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                attributes
            },
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    payload.sync_all()?;
    Ok(())
}

impl Recovery {
    pub fn resumable_copy(
        &self,
        paths: &Paths,
        owner: &str,
        a: &Value,
        check: impl Fn() -> Result<()>,
    ) -> Result<Value> {
        let action = a["action"].as_str().unwrap_or("status");
        if action == "status" {
            return Ok(self.status(Some(owner)));
        }
        #[cfg(not(windows))]
        {
            let _ = (paths, a, check);
            bail!("resumable copy requires Windows");
        }
        #[cfg(windows)]
        {
            if a["confirm"].as_bool() != Some(true) {
                return Err(invalid(
                    "resumable start/resume requires confirm=true; destination must not exist",
                ));
            }
            let digest = a["instructions_digest"].as_str();
            check()?;
            if action == "start" {
                self.require_clear()?;
                let source_arg = a["path"].as_str().context("source path required")?;
                let destination_arg = a["destination"]
                    .as_str()
                    .context("destination path required")?;
                let source = paths.resolve(Some(source_arg))?;
                let destination = paths.resolve(Some(destination_arg))?;
                paths.require_read(&source)?;
                paths.require_write(&destination)?;
                paths.require_nonoverlapping_paths(&source, &destination)?;
                paths.require_context(
                    &[source_arg, destination_arg],
                    &[source.clone(), destination.clone()],
                    digest,
                )?;
                if identity(&destination)?.is_some() {
                    return Err(invalid("destination already exists"));
                }
                let source_id = existing(&source)?;
                let mut from = open(paths, &source, false, false)?;
                let (size, attrs, created, modified) = source_metadata(&from, &source)?;
                let sha = hash(&mut from, size, &check)?;
                if existing(&source)? != source_id {
                    bail!("source identity changed before staging");
                }
                let mut txn = self.begin(paths, owner, "copy", &source, &destination)?;
                let result = (|| -> Result<Value> {
                    validate_paths(paths, &txn.record, digest, &[source_arg, destination_arg])?;
                    let stage = txn.stage();
                    fs::create_dir(&stage)?;
                    let stage_id = existing(&stage)?;
                    let payload = stage.join("payload");
                    let to = open(paths, &payload, true, true)?;
                    let payload_id = existing(&payload)?;
                    to.sync_all()?;
                    txn.record.resume = Some(ResumeState {
                        source_size: size,
                        source_sha256: sha,
                        source_attributes: attrs,
                        source_creation_time: created,
                        source_write_time: modified,
                        stage_id,
                        payload_id,
                        checkpoint_bytes: 0,
                    });
                    txn.save()?;
                    #[cfg(test)]
                    super::fault("resume_stage");
                    txn.copy_from(
                        paths,
                        &mut from,
                        to,
                        digest,
                        &[source_arg, destination_arg],
                        &check,
                        false,
                    )
                })();
                return txn.finish(result);
            }
            if action != "resume" {
                return Err(invalid("action must be start, resume or status"));
            }
            let id = a["recovery_id"].as_str().context("recovery_id required")?;
            let record = {
                let mut slot = self.slot.lock();
                if slot.active {
                    bail!("transfer recovery is busy");
                }
                self.store.verify()?;
                let record = slot
                    .record
                    .as_ref()
                    .filter(|r| {
                        r.owner == owner
                            && r.id == id
                            && r.phase == "preparing"
                            && r.resume.is_some()
                    })
                    .cloned()
                    .ok_or_else(|| {
                        user(
                            ToolErrorKind::NotFound,
                            "no resumable copy with that owned ID",
                        )
                    })?;
                slot.active = true;
                record
            };
            let mut txn = Transaction {
                recovery: self,
                record,
            };
            let result = (|| -> Result<Value> {
                validate_paths(paths, &txn.record, digest, &[])?;
                let resume = txn.record.resume.as_ref().context("missing resume state")?;
                let stage = txn.stage();
                let payload = stage.join("payload");
                if existing(&stage)? != resume.stage_id || existing(&payload)? != resume.payload_id
                {
                    bail!("resumable stage identity changed; artifacts retained");
                }
                let entries = fs::read_dir(&stage)?
                    .take(2)
                    .map(|e| e.map(|e| e.file_name()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                if entries.len() != 1 || entries[0] != "payload" {
                    bail!("resumable stage contents changed; artifacts retained");
                }
                let mut from = open(paths, &txn.record.source, false, false)?;
                let source = source_metadata(&from, &txn.record.source)?;
                if source
                    != (
                        resume.source_size,
                        resume.source_attributes,
                        resume.source_creation_time,
                        resume.source_write_time,
                    )
                    || hash(&mut from, resume.source_size, &check)? != resume.source_sha256
                {
                    return Err(invalid(
                        "resumable source changed; original and stage retained",
                    ));
                }
                let to = open(paths, &payload, true, false)?;
                if existing(&payload)? != resume.payload_id {
                    bail!("resumable payload identity changed");
                }
                txn.copy_from(paths, &mut from, to, digest, &[], &check, true)
            })();
            txn.finish(result)
        }
    }
}
#[cfg(windows)]
impl Transaction<'_> {
    fn copy_from(
        &mut self,
        paths: &Paths,
        from: &mut fs::File,
        mut to: fs::File,
        digest: Option<&str>,
        references: &[&str],
        check: &impl Fn() -> Result<()>,
        resumed: bool,
    ) -> Result<Value> {
        let resume = self
            .record
            .resume
            .clone()
            .context("missing resume checkpoint")?;
        let stage = self.stage();
        let payload = stage.join("payload");
        let length = to.metadata()?.len();
        source_metadata(&to, &payload)?;
        if length < resume.checkpoint_bytes || length > resume.source_size {
            bail!("resumable payload length inconsistent with checkpoint");
        }
        let mut buffer = vec![0u8; CHUNK];
        if length > 0 {
            // Verify every existing staged byte, including bytes written
            // after the last flushed journal checkpoint.
            let mut compare = vec![0u8; CHUNK];
            let mut remaining = length;
            from.seek(SeekFrom::Start(0))?;
            to.seek(SeekFrom::Start(0))?;
            while remaining > 0 {
                check()?;
                let n = remaining.min(CHUNK as u64) as usize;
                from.read_exact(&mut buffer[..n])?;
                to.read_exact(&mut compare[..n])?;
                if buffer[..n] != compare[..n] {
                    return Err(invalid(
                        "resumable prefix does not match source; artifacts retained",
                    ));
                }
                remaining -= n as u64;
            }
        }
        from.seek(SeekFrom::Start(length))?;
        to.seek(SeekFrom::Start(length))?;
        let mut copied = length;
        let mut checkpoint = resume.checkpoint_bytes;
        while copied < resume.source_size {
            check()?;
            let n = (resume.source_size - copied).min(CHUNK as u64) as usize;
            from.read_exact(&mut buffer[..n])?;
            to.write_all(&buffer[..n])?;
            copied += n as u64;
            if copied.saturating_sub(checkpoint) >= CHECKPOINT || copied == resume.source_size {
                to.sync_all()?;
                self.record.resume.as_mut().unwrap().checkpoint_bytes = copied;
                self.save()?;
                checkpoint = copied;
                #[cfg(test)]
                super::fault("resume_checkpoint");
            }
        }
        check()?;
        to.sync_all()?;
        if hash(&mut to, resume.source_size, check)? != resume.source_sha256 {
            bail!("resumable completed payload SHA256 mismatch");
        }
        source_metadata(&to, &payload)?;
        if source_metadata(from, &self.record.source)?
            != (
                resume.source_size,
                resume.source_attributes,
                resume.source_creation_time,
                resume.source_write_time,
            )
        {
            bail!("source metadata changed; stage retained");
        }
        validate_paths(paths, &self.record, digest, references)?;
        if existing(&stage)? != resume.stage_id || existing(&payload)? != resume.payload_id {
            bail!("stage identity changed before publication");
        }
        apply_times_attributes(from, &to, &payload, resume.source_attributes)?;
        check()?;
        // The open payload handle denies writes while allowing the native
        // no-replace rename. Source remains open and untouched.
        let backup = self.prepare_publish(&payload, false)?;
        if backup.is_some() {
            bail!("unexpected resumable copy backup");
        }
        self.publish(&payload)?;
        drop(to);
        let mut result = json!({"source":self.record.source,"destination":self.record.destination,"copied":true,
            "resumed":resumed,"reused_prefix_bytes":length,"bytes":resume.source_size,"sha256":resume.source_sha256,
            "security_mode":"inherit","source_deleted":false});
        if existing(&stage)? != resume.stage_id || fs::remove_dir(&stage).is_err() {
            result["warning"] = json!("copy published; empty staging directory cleanup deferred");
        }
        Ok(result)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn resumable_prefix_reuses_verified_bytes_and_refuses_tampering() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-resume-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let source = root.join("source");
        let destination = root.join("destination");
        let data = vec![0x5a; 3 * CHUNK];
        fs::write(&source, &data)?;
        let mut from = open(&paths, &source, false, false)?;
        let (size, attrs, created, modified) = source_metadata(&from, &source)?;
        let sha = hash(&mut from, size, &|| Ok(()))?;
        drop(from);
        let mut txn =
            paths
                .transfer_recovery
                .begin(&paths, "owner", "copy", &source, &destination)?;
        let stage = txn.stage();
        fs::create_dir(&stage)?;
        let payload = stage.join("payload");
        fs::write(&payload, &data[..CHUNK])?;
        txn.record.resume = Some(ResumeState {
            source_size: size,
            source_sha256: sha,
            source_attributes: attrs,
            source_creation_time: created,
            source_write_time: modified,
            stage_id: existing(&stage)?,
            payload_id: existing(&payload)?,
            checkpoint_bytes: CHUNK as u64,
        });
        txn.save()?;
        let id = txn.record.id.clone();
        drop(txn);
        let args = json!({"action":"resume","recovery_id":id,"confirm":true});
        assert!(
            paths
                .transfer_recovery
                .resumable_copy(&paths, "other", &args, || Ok(()))
                .is_err()
        );
        fs::write(&payload, vec![0x11; CHUNK])?;
        assert!(
            paths
                .transfer_recovery
                .resumable_copy(&paths, "owner", &args, || Ok(()))
                .is_err()
        );
        assert!(!destination.exists());
        assert_eq!(fs::read(&source)?, data);
        fs::write(&payload, &data[..CHUNK])?;
        let row = paths
            .transfer_recovery
            .resumable_copy(&paths, "owner", &args, || Ok(()))?;
        assert_eq!(row["reused_prefix_bytes"], CHUNK as u64);
        assert_eq!(row["copied"], true);
        assert_eq!(fs::read(&destination)?, data);
        assert!(!stage.exists());
        assert_eq!(
            paths.transfer_recovery.status(Some("owner"))["pending"],
            false
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
