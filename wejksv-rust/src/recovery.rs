//! A single durable recovery slot for multi-file edits. Never auto-restore
//! user files at startup. The authenticated owner explicitly requests recovery.
use crate::{
    instructions,
    patch::restore_if_unchanged,
    state::now,
    storage::{
        atomic_write_new_with, bounded_json, check_file_state, delete_checked, file_fingerprint,
        file_state, sha256,
    },
    tools::{MAX_TEXT_BYTES, Paths},
};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"WJKTXN01";
const MAX_HEADER_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGES_BYTES: usize = 64 * 1024 * 1024;
const MAX_JOURNAL_BYTES: usize = MAX_HEADER_BYTES + MAX_IMAGES_BYTES + 44;
const MAX_ENTRIES: usize = 400;
pub type ImageChange<'a> = (&'a Path, Option<&'a [u8]>, Option<&'a [u8]>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Image {
    bytes: u64,
    sha256: String,
}
impl Image {
    fn of(payload: Option<&[u8]>) -> Option<Self> {
        payload.map(|bytes| Self {
            bytes: bytes.len() as u64,
            sha256: sha256(bytes),
        })
    }
    fn read(path: &Path) -> Result<Option<Self>> {
        Ok(file_fingerprint(path, MAX_TEXT_BYTES)?.map(|(bytes, sha256)| Self { bytes, sha256 }))
    }
    fn valid(&self) -> bool {
        self.bytes <= MAX_TEXT_BYTES as u64
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    canonical: PathBuf,
    before: Option<Image>,
    after: Option<Image>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Manifest {
    id: String,
    owner: String,
    kind: String,
    created_at: u64,
    instructions_digest: String,
    entries: Vec<Entry>,
}

struct Decoded {
    bytes: Vec<u8>,
    manifest: Manifest,
    ranges: Vec<Option<Range<usize>>>,
}
impl Decoded {
    fn before(&self, index: usize) -> Option<&[u8]> {
        self.ranges[index]
            .as_ref()
            .map(|range| &self.bytes[range.clone()])
    }
}

#[derive(Clone)]
struct Pending {
    id: String,
    owner: String,
    kind: String,
    created_at: u64,
    file_count: usize,
}
impl From<&Manifest> for Pending {
    fn from(value: &Manifest) -> Self {
        Self {
            id: value.id.clone(),
            owner: value.owner.clone(),
            kind: value.kind.clone(),
            created_at: value.created_at,
            file_count: value.entries.len(),
        }
    }
}

enum Slot {
    Clear,
    Pending(Pending),
    Unreadable,
}

pub(crate) struct Prepared {
    fingerprint: (u64, String),
    canonical: Vec<PathBuf>,
}
pub(crate) struct Recovery {
    path: PathBuf,
    slot: Mutex<Slot>,
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("recovery-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn identity(path: &Path) -> String {
    Paths::policy_path(path).to_string_lossy().to_lowercase()
}
fn validate_manifest(manifest: &Manifest, journal: &Path) -> Result<()> {
    if !valid_id(&manifest.id)
        || manifest.owner.len() > 128
        || !matches!(manifest.kind.as_str(), "patch" | "undo")
        || !(2..=MAX_ENTRIES).contains(&manifest.entries.len())
    {
        bail!("invalid interrupted-edit journal metadata");
    }
    let mut seen = HashSet::new();
    let mut bytes = 0u64;
    let journal_identity = identity(journal);
    for entry in &manifest.entries {
        if !entry.path.is_absolute()
            || !entry.canonical.is_absolute()
            || entry.before.is_none() && entry.after.is_none()
            || !seen.insert(entry.canonical.to_string_lossy().to_lowercase())
            || entry.canonical.to_string_lossy().to_lowercase() == journal_identity
            || entry.before.as_ref().is_some_and(|image| !image.valid())
            || entry.after.as_ref().is_some_and(|image| !image.valid())
        {
            bail!("invalid interrupted-edit journal entry");
        }
        bytes = bytes
            .saturating_add(entry.before.as_ref().map_or(0, |i| i.bytes))
            .saturating_add(entry.after.as_ref().map_or(0, |i| i.bytes));
    }
    if bytes > MAX_IMAGES_BYTES as u64 {
        bail!("interrupted-edit journal exceeds image limit");
    }
    Ok(())
}

fn decode(path: &Path, bytes: Vec<u8>) -> Result<Decoded> {
    if bytes.len() < 44 || &bytes[..8] != MAGIC {
        bail!("invalid interrupted-edit journal format");
    }
    let end = bytes.len() - 32;
    if Sha256::digest(&bytes[..end]).as_slice() != &bytes[end..] {
        bail!("interrupted-edit journal checksum mismatch");
    }
    let header_len = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    if header_len > MAX_HEADER_BYTES || 12 + header_len > end {
        bail!("invalid interrupted-edit header length");
    }
    let manifest: Manifest = serde_json::from_slice(&bytes[12..12 + header_len])?;
    validate_manifest(&manifest, path)?;
    let mut offset = 12 + header_len;
    let mut ranges = Vec::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        if let Some(before) = &entry.before {
            let next = offset
                .checked_add(before.bytes as usize)
                .context("journal offset overflow")?;
            if next > end || sha256(&bytes[offset..next]) != before.sha256 {
                bail!("interrupted-edit preimage checksum mismatch");
            }
            ranges.push(Some(offset..next));
            offset = next;
        } else {
            ranges.push(None);
        }
    }
    if offset != end {
        bail!("interrupted-edit journal has unexpected trailing bytes");
    }
    Ok(Decoded {
        bytes,
        manifest,
        ranges,
    })
}

impl Recovery {
    pub fn load(path: PathBuf) -> Self {
        let slot = match file_state(&path, MAX_JOURNAL_BYTES) {
            Ok(None) => Slot::Clear,
            Ok(Some(bytes)) => match decode(&path, bytes) {
                Ok(value) => Slot::Pending(Pending::from(&value.manifest)),
                Err(_) => Slot::Unreadable,
            },
            Err(_) => Slot::Unreadable,
        };
        if !matches!(slot, Slot::Clear) {
            eprintln!(
                "warning: interrupted-edit recovery data retained; explicit recovery required"
            );
        }
        Self {
            path,
            slot: Mutex::new(slot),
        }
    }

    pub fn status(&self, owner: Option<&str>) -> Value {
        match &*self.slot.lock() {
            Slot::Clear => json!({"pending":false,"storage_available":true}),
            Slot::Unreadable => json!({"pending":true,"storage_available":false}),
            Slot::Pending(pending) => {
                let mut value = json!({"pending":true,"storage_available":true});
                if owner == Some(pending.owner.as_str()) {
                    value["edit_id"] = json!(pending.id);
                    value["kind"] = json!(pending.kind);
                    value["created_at"] = json!(pending.created_at);
                    value["file_count"] = json!(pending.file_count);
                }
                value
            }
        }
    }

    pub(crate) fn require_not_reserved(&self, path: &Path) -> Result<()> {
        if identity(path) == identity(&self.path) {
            bail!("interrupted-edit journal is a reserved path");
        }
        Ok(())
    }

    pub fn require_clear(&self, owner: &str) -> Result<()> {
        let mut slot = self.slot.lock();
        if matches!(*slot, Slot::Clear) {
            match fs::symlink_metadata(&self.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                _ => *slot = Slot::Unreadable,
            }
        }
        if let Slot::Pending(pending) = &*slot
            && pending.owner == owner
        {
            bail!(
                "interrupted-edit recovery pending; inspect the files and explicitly call undo_edit with edit_id {} to restore the recorded preimages",
                pending.id
            );
        }
        if matches!(*slot, Slot::Unreadable) {
            bail!(
                "interrupted-edit recovery storage unavailable; original recovery data preserved; local inspection required"
            )
        }
        bail!(
            "interrupted-edit recovery pending; original recovery data preserved; authorized recovery or local inspection required"
        )
    }

    pub fn prepare(
        &self,
        paths: &Paths,
        owner: &str,
        kind: &str,
        changes: &[ImageChange<'_>],
    ) -> Result<Option<Prepared>> {
        self.require_clear(owner)?;
        for (path, before, _) in changes {
            paths.require_read(path)?;
            paths.require_write(path)?;
            if identity(path) == identity(&self.path) {
                bail!("interrupted-edit journal is a reserved path");
            }
            check_file_state(path, *before)?;
        }
        if changes.len() < 2 {
            return Ok(None);
        }
        let mut entries = Vec::with_capacity(changes.len());
        for (path, before, after) in changes {
            entries.push(Entry {
                path: path.to_path_buf(),
                canonical: Paths::policy_path(path),
                before: Image::of(*before),
                after: Image::of(*after),
            });
        }
        let references = entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        let manifest = Manifest {
            id: format!("recovery-{}", uuid::Uuid::new_v4().simple()),
            owner: owner.to_owned(),
            kind: kind.into(),
            created_at: now(),
            instructions_digest: instructions::context(&references)?["digest"]
                .as_str()
                .unwrap_or("")
                .into(),
            entries,
        };
        validate_manifest(&manifest, &self.path)?;
        let header = bounded_json(&manifest, MAX_HEADER_BYTES)?
            .context("interrupted-edit journal header exceeds limit")?;
        let mut hash = Sha256::new();
        let mut length = 0u64;
        let write_result = atomic_write_new_with(&self.path, |file| {
            fn write_part(
                file: &mut fs::File,
                hash: &mut Sha256,
                length: &mut u64,
                bytes: &[u8],
            ) -> Result<()> {
                file.write_all(bytes)?;
                hash.update(bytes);
                *length += bytes.len() as u64;
                Ok(())
            }
            write_part(file, &mut hash, &mut length, MAGIC)?;
            write_part(
                file,
                &mut hash,
                &mut length,
                &(header.len() as u32).to_le_bytes(),
            )?;
            write_part(file, &mut hash, &mut length, &header)?;
            for (_, before, _) in changes {
                if let Some(before) = before {
                    write_part(file, &mut hash, &mut length, before)?;
                }
            }
            let checksum = hash.clone().finalize();
            write_part(file, &mut hash, &mut length, &checksum)
        });
        let mut slot = self.slot.lock();
        if let Err(error) = write_result {
            if !matches!(fs::symlink_metadata(&self.path), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                *slot = Slot::Unreadable;
            }
            return Err(error)
                .context("could not publish interrupted-edit recovery journal; no edit started");
        }
        *slot = Slot::Pending(Pending::from(&manifest));
        Ok(Some(Prepared {
            fingerprint: (length, hex::encode(hash.finalize())),
            canonical: manifest
                .entries
                .into_iter()
                .map(|entry| entry.canonical)
                .collect(),
        }))
    }

    /// Called only after a verified commit or a verified rollback. Never
    /// delete a journal whose contents have changed since publication.
    pub fn finish(&self, prepared: Option<Prepared>) -> Result<()> {
        let Some(prepared) = prepared else {
            return Ok(());
        };
        if !matches!(file_fingerprint(&self.path, MAX_JOURNAL_BYTES), Ok(Some(fingerprint)) if fingerprint == prepared.fingerprint)
        {
            *self.slot.lock() = Slot::Unreadable;
            bail!("interrupted-edit journal changed; recovery data retained");
        }
        fs::remove_file(&self.path)?;
        *self.slot.lock() = Slot::Clear;
        Ok(())
    }

    // One implementation for patch and undo. The durable slot is published
    // before a multi-file effect. In-process rollback restores only writes
    // that succeeded; restart recovery instead checks all recorded images.
    pub fn commit(
        &self,
        paths: &Paths,
        owner: &str,
        kind: &str,
        changes: &[ImageChange<'_>],
    ) -> Result<Option<String>> {
        let label = if kind == "undo" { "Undo" } else { "Patch" };
        let initial_paths = changes
            .iter()
            .map(|(path, _, _)| Paths::policy_path(path))
            .collect::<Vec<_>>();
        let prepared = self.prepare(paths, owner, kind, changes)?;
        let canonical = prepared
            .as_ref()
            .map_or(initial_paths.as_slice(), |p| p.canonical.as_slice());
        let authorize = |index: usize| -> Result<()> {
            let path = changes[index].0;
            paths.require_read(path)?;
            paths.require_write(path)?;
            if identity(path) != canonical[index].to_string_lossy().to_lowercase()
                || canonical[index].to_string_lossy().to_lowercase()
                    != initial_paths[index].to_string_lossy().to_lowercase()
            {
                bail!("edit path identity changed: {}", path.display());
            }
            Ok(())
        };
        let mut applied = Vec::new();
        let result = (|| -> Result<()> {
            for (index, (path, before, after)) in changes.iter().enumerate() {
                authorize(index)?;
                if before == after {
                    check_file_state(path, *before)?;
                    continue;
                }
                restore_if_unchanged(path, *after, *before)?;
                applied.push(index);
            }
            Ok(())
        })();
        if let Err(error) = result {
            let no_effect = applied.is_empty();
            let mut rollback_errors = Vec::new();
            for index in applied.into_iter().rev() {
                let (path, before, after) = changes[index];
                let restored =
                    authorize(index).and_then(|_| restore_if_unchanged(path, before, after));
                if let Err(err) = restored {
                    rollback_errors.push(format!("{}: {err}", path.display()));
                }
            }
            if rollback_errors.is_empty() {
                // Do not remove the recovery image if a not-yet-applied path
                // changed, or if the filesystem result remains uncertain.
                let cleanup = if prepared.is_some() {
                    changes
                        .iter()
                        .enumerate()
                        .try_for_each(|(index, (path, before, _))| {
                            authorize(index).and_then(|_| check_file_state(path, *before))
                        })
                        .and_then(|_| self.finish(prepared))
                } else {
                    Ok(())
                };
                if let Err(err) = cleanup {
                    bail!("{label} failed: {error}; recovery journal retained: {err}");
                }
                if no_effect {
                    bail!("{label} failed before any files were changed: {error}");
                }
                bail!("{label} failed and original files were restored: {error}");
            }
            bail!(
                "{label} failed: {error}; rollback errors: {}",
                rollback_errors.join("; ")
            );
        }
        if prepared.is_some() {
            let cleanup = changes
                .iter()
                .enumerate()
                .try_for_each(|(index, (path, _, after))| {
                    authorize(index).and_then(|_| check_file_state(path, *after))
                })
                .and_then(|_| self.finish(prepared));
            if let Err(error) = cleanup {
                return Ok(Some(format!(
                    "{label} completed; recovery journal retained: {error}"
                )));
            }
        }
        Ok(None)
    }

    pub fn recover(
        &self,
        paths: &Paths,
        owner: &str,
        id: &str,
        digest: Option<&str>,
    ) -> Result<Value> {
        // Never interpret a recovery ID as "latest undo", nor allow another
        // OAuth grant to select it, even if that grant knows the identifier.
        if !valid_id(id) {
            bail!("invalid recovery edit_id");
        }
        {
            let slot = self.slot.lock();
            if !matches!(&*slot, Slot::Pending(p) if p.id == id && p.owner == owner) {
                bail!("unknown recovery edit_id");
            }
        }
        let decoded = decode(
            &self.path,
            file_state(&self.path, MAX_JOURNAL_BYTES)?.context("recovery journal missing")?,
        )?;
        let manifest = &decoded.manifest;
        if manifest.id != id || manifest.owner != owner {
            bail!("unknown recovery edit_id");
        }
        let references = manifest
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        let context = instructions::context(&references)?;
        if context["found"].as_bool() == Some(true)
            && context["digest"].as_str() != digest
            && context["digest"].as_str() != Some(manifest.instructions_digest.as_str())
        {
            bail!(
                "AGENTS.md changed after the interrupted edit; read new instructions before recovery"
            );
        }
        fn authorize(paths: &Paths, entry: &Entry) -> Result<()> {
            paths.require_read(&entry.path)?;
            paths.require_write(&entry.path)?;
            if identity(&entry.path) != entry.canonical.to_string_lossy().to_lowercase() {
                bail!("recovery path identity changed; journal preserved");
            }
            Ok(())
        }
        // Validate the ENTIRE transaction before changing any file.
        for entry in &manifest.entries {
            authorize(paths, entry)?;
            let current = Image::read(&entry.path)?;
            if current != entry.before && current != entry.after {
                bail!(
                    "recovery conflict: {} differs from both recorded images; journal preserved",
                    entry.path.display()
                );
            }
        }
        check_file_state(&self.path, Some(&decoded.bytes))?;
        // Undo in reverse publication order. If interrupted again, files
        // already restored match their before image and are skipped on retry.
        for (index, entry) in manifest.entries.iter().enumerate().rev() {
            authorize(paths, entry)?;
            let current = file_state(&entry.path, MAX_TEXT_BYTES)?;
            let image = Image::of(current.as_deref());
            if image == entry.before {
                continue;
            }
            if image != entry.after {
                bail!("recovery conflict during restore; journal preserved");
            }
            restore_if_unchanged(&entry.path, decoded.before(index), current.as_deref())?;
        }
        for entry in &manifest.entries {
            authorize(paths, entry)?;
            if Image::read(&entry.path)? != entry.before {
                bail!("recovery target changed during verification; journal preserved");
            }
        }
        delete_checked(&self.path, &decoded.bytes)?;
        *self.slot.lock() = Slot::Clear;
        Ok(
            json!({"undone":manifest.id, "created_at":manifest.created_at,
            "file_count":manifest.entries.len(), "files":references,
            "recovered_interrupted_edit":true}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (PathBuf, Paths, PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("wjk-recovery-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let journal = root.join("state").join("fixture-recovery.bin");
        fs::write(&a, b"before-a").unwrap();
        fs::write(&b, b"before-b").unwrap();
        (root, paths, a, b, journal)
    }

    #[test]
    fn partial_patch_recovery_is_explicit_owner_bound_and_restart_safe() -> Result<()> {
        let (root, paths, a, b, journal) = fixture();
        let recovery = Recovery::load(journal.clone());
        let prepared = recovery
            .prepare(
                &paths,
                "grant-a",
                "patch",
                &[
                    (&a, Some(b"before-a"), Some(b"after-a")),
                    (&b, Some(b"before-b"), None),
                ],
            )?
            .unwrap();
        let id = recovery.status(Some("grant-a"))["edit_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(recovery.status(None).get("edit_id").is_none());
        assert!(recovery.status(Some("grant-b")).get("edit_id").is_none());
        fs::write(&a, b"after-a")?;
        drop(recovery);
        let reopened = Recovery::load(journal.clone());
        assert!(reopened.require_clear("grant-a").is_err());
        assert_eq!(fs::read(&a)?, b"after-a");
        assert!(reopened.recover(&paths, "grant-b", &id, None).is_err());
        fs::write(&b, b"external")?;
        assert!(reopened.recover(&paths, "grant-a", &id, None).is_err());
        assert_eq!(fs::read(&a)?, b"after-a");
        assert_eq!(fs::read(&b)?, b"external");
        fs::write(&b, b"before-b")?;
        assert_eq!(
            reopened.recover(&paths, "grant-a", &id, None)?["file_count"],
            2
        );
        assert_eq!(fs::read(&a)?, b"before-a");
        assert_eq!(fs::read(&b)?, b"before-b");
        assert!(!journal.exists());
        reopened.require_clear("grant-a")?;
        let _ = prepared;
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn journal_corruption_is_preserved_and_blocks_changes() -> Result<()> {
        let (root, paths, a, b, journal) = fixture();
        let recovery = Recovery::load(journal.clone());
        let prepared = recovery.prepare(
            &paths,
            "",
            "undo",
            &[
                (&a, Some(b"before-a"), None),
                (&b, Some(b"before-b"), Some(b"after-b")),
            ],
        )?;
        let mut bytes = fs::read(&journal)?;
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&journal, &bytes)?;
        assert!(recovery.finish(prepared).is_err());
        let reopened = Recovery::load(journal.clone());
        assert_eq!(reopened.status(None)["storage_available"], false);
        assert!(reopened.require_clear("grant-a").is_err());
        assert_eq!(fs::read(&journal)?, bytes);
        assert_eq!(fs::read(&a)?, b"before-a");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn clean_commit_and_missing_before_image() -> Result<()> {
        let (root, paths, a, b, journal) = fixture();
        fs::remove_file(&b)?;
        let recovery = Recovery::load(journal.clone());
        let changes: &[ImageChange<'_>] = &[
            (&a, Some(b"before-a"), Some(b"after-a")),
            (&b, None, Some(b"")),
        ];
        let prepared = recovery.prepare(&paths, "", "patch", changes)?;
        fs::write(&a, b"after-a")?;
        fs::write(&b, b"")?;
        recovery.finish(prepared)?;
        assert!(!journal.exists());
        assert_eq!(fs::read(&a)?, b"after-a");
        assert!(b.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
