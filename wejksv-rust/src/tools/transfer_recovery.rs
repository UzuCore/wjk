//! Write-ahead journal for copy/move rename boundaries. Recovery is explicit,
//! owner-scoped and never deletes or overwrites user files.
use super::{Paths, is_reparse, path_within, publish_new_path, remove_path_if_exists};
use crate::{
    state::now,
    storage::{JsonStore, sha256},
    tool_error::{ToolErrorKind, user},
};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;
mod resumable;

const LIMIT: usize = 512 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Identity {
    volume: u64,
    index: u64,
    directory: bool,
}

pub(super) fn identity(path: &Path) -> Result<Option<Identity>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if is_reparse(&meta) || !(meta.is_file() || meta.is_dir()) {
        bail!(
            "transfer journal requires an ordinary file or directory: {}",
            path.display()
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            GetFileInformationByHandle,
        };
        let expected = path.canonicalize()?;
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let opened = file.metadata()?;
        if is_reparse(&opened) || crate::storage::opened_path(&file)? != expected {
            bail!("transfer journal path identity changed: {}", path.display());
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        if index == 0 {
            bail!(
                "filesystem does not provide a stable transfer file identity: {}",
                path.display()
            );
        }
        Ok(Some(Identity {
            volume: u64::from(info.dwVolumeSerialNumber),
            index,
            directory: opened.is_dir(),
        }))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some(Identity {
            volume: meta.dev(),
            index: meta.ino(),
            directory: meta.is_dir(),
        }))
    }
    #[cfg(not(any(windows, unix)))]
    bail!("stable file identities unavailable")
}

fn existing(path: &Path) -> Result<Identity> {
    identity(path)?.context("transfer journal expected an existing path")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    id: String,
    owner: String,
    operation: String,
    created_at: u64,
    source: PathBuf,
    destination: PathBuf,
    source_id: Identity,
    source_parent: Identity,
    destination_parent: Identity,
    phase: String,
    previous_destination: Option<Identity>,
    published_id: Option<Identity>,
    staged: bool,
    source_cleanup_started: bool,
    backup_cleanup_started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<resumable::ResumeState>,
}
impl Record {
    fn stage(&self) -> PathBuf {
        self.destination
            .with_file_name(format!(".webjk-copy-{}", self.id))
    }
    fn backup(&self) -> PathBuf {
        self.destination
            .with_file_name(format!(".webjk-backup-{}", self.id))
    }
    fn quarantine(&self) -> PathBuf {
        self.source
            .with_file_name(format!(".webjk-move-{}", self.id))
    }
    fn validate(&self) -> Result<()> {
        if self.id.len() != 32
            || !self.id.bytes().all(|b| b.is_ascii_hexdigit())
            || self.owner.len() > 128
            || !matches!(self.operation.as_str(), "copy" | "move")
            || !matches!(
                self.phase.as_str(),
                "preparing" | "publishing" | "quarantining" | "source_cleanup" | "backup_cleanup"
            )
            || !self.source.is_absolute()
            || !self.destination.is_absolute()
            || self.source.file_name().is_none()
            || self.destination.file_name().is_none()
            || path_within(&self.source, &self.destination)
            || path_within(&self.destination, &self.source)
            || !self.source_parent.directory
            || !self.destination_parent.directory
        {
            bail!("invalid interrupted-transfer journal metadata");
        }
        if self.phase != "preparing" && self.published_id.is_none() {
            bail!("invalid interrupted-transfer publication metadata");
        }
        if let Some(resume) = &self.resume {
            if self.operation != "copy" || !resume.valid() {
                bail!("invalid resumable copy journal metadata");
            }
        }
        Ok(())
    }
    fn parents_match(&self) -> Result<()> {
        if existing(self.source.parent().context("source parent missing")?)? != self.source_parent
            || existing(
                self.destination
                    .parent()
                    .context("destination parent missing")?,
            )? != self.destination_parent
        {
            bail!("transfer recovery parent identity changed; all artifacts preserved");
        }
        Ok(())
    }
    fn row(&self) -> Value {
        let mut row = json!({
            "recovery_id":self.id, "operation":self.operation, "created_at":self.created_at,
            "phase":self.phase, "source":self.source, "destination":self.destination,
            "stage_path":self.stage(), "backup_path":self.backup(), "quarantine_path":self.quarantine(),
            "source_cleanup_started":self.source_cleanup_started,
            "backup_cleanup_started":self.backup_cleanup_started,
        });
        if let Some(resume) = &self.resume {
            row["resumable"] = json!(self.phase == "preparing");
            row["resume"] = resume.row();
        }
        row
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    record: Option<Record>,
    checksum: String,
}
impl Envelope {
    fn new(record: Option<Record>) -> Result<Self> {
        let checksum = sha256(&serde_json::to_vec(&record)?);
        Ok(Self {
            version: 1,
            record,
            checksum,
        })
    }
    fn validate(&self) -> Result<()> {
        if self.version != 1 || sha256(&serde_json::to_vec(&self.record)?) != self.checksum {
            bail!("interrupted-transfer journal checksum mismatch");
        }
        if let Some(record) = &self.record {
            record.validate()?;
        }
        Ok(())
    }
}
struct Slot {
    record: Option<Record>,
    active: bool,
}
pub(crate) struct Recovery {
    path: PathBuf,
    store: JsonStore,
    slot: Mutex<Slot>,
}
impl Recovery {
    pub fn load(path: PathBuf) -> Self {
        let (store, loaded) = JsonStore::load::<Envelope>(path.clone(), LIMIT);
        let record = match loaded {
            Some(envelope) if envelope.validate().is_ok() => envelope.record,
            Some(_) => {
                store.invalidate();
                None
            }
            None => None,
        };
        Self {
            path,
            store,
            slot: Mutex::new(Slot {
                record,
                active: false,
            }),
        }
    }
    pub fn status(&self, owner: Option<&str>) -> Value {
        let slot = self.slot.lock();
        let available = self.store.available();
        let mut value = json!({"pending":!available || slot.record.is_some(),"storage_available":available,"active":slot.active});
        if let Some(record) = &slot.record
            && owner == Some(record.owner.as_str())
        {
            value["record"] = record.row();
        }
        value
    }
    pub fn require_not_reserved(&self, path: &Path) -> Result<()> {
        let path = Paths::policy_path(path);
        let reserved = Paths::policy_path(&self.path);
        if path_within(&path, &reserved) {
            return Err(user(
                ToolErrorKind::InvalidInput,
                "interrupted-transfer journal is a reserved path",
            ));
        }
        Ok(())
    }
    pub fn require_subtree_not_reserved(&self, path: &Path) -> Result<()> {
        if path_within(&Paths::policy_path(&self.path), &Paths::policy_path(path)) {
            return Err(user(
                ToolErrorKind::InvalidInput,
                "recursive write would include the interrupted-transfer journal",
            ));
        }
        Ok(())
    }
    pub fn require_clear(&self) -> Result<()> {
        let slot = self.slot.lock();
        self.store.verify()?;
        if slot.record.is_some() {
            return Err(user(
                ToolErrorKind::InvalidInput,
                "interrupted-transfer recovery pending; inspect transfer_action=recovery_status before changing files",
            ));
        }
        Ok(())
    }
    fn save(&self, record: Option<Record>) -> Result<()> {
        let mut slot = self.slot.lock();
        self.store.save(&Envelope::new(record.clone())?)?;
        slot.record = record;
        Ok(())
    }
    pub(super) fn begin<'a>(
        &'a self,
        paths: &Paths,
        owner: &str,
        operation: &str,
        source: &Path,
        destination: &Path,
    ) -> Result<Transaction<'a>> {
        self.require_clear()?;
        let record = Record {
            id: Uuid::new_v4().simple().to_string(),
            owner: owner.into(),
            operation: operation.into(),
            created_at: now(),
            source: source.into(),
            destination: destination.into(),
            source_id: existing(source)?,
            source_parent: existing(
                source
                    .parent()
                    .context("transfer source cannot be a filesystem root")?,
            )?,
            destination_parent: existing(
                destination
                    .parent()
                    .context("transfer destination cannot be a filesystem root")?,
            )?,
            phase: "preparing".into(),
            previous_destination: None,
            published_id: None,
            staged: false,
            source_cleanup_started: false,
            backup_cleanup_started: false,
            resume: None,
        };
        record.validate()?;
        for artifact in [record.stage(), record.backup(), record.quarantine()] {
            // Copy never writes the source-side quarantine path.
            if operation == "copy" && artifact == record.quarantine() {
                continue;
            }
            paths.require_subtree(&artifact, true)?;
            if identity(&artifact)?.is_some() {
                bail!("transfer journal artifact already exists");
            }
        }
        self.save(Some(record.clone()))?;
        self.slot.lock().active = true;
        Ok(Transaction {
            recovery: self,
            record,
        })
    }
    pub fn recover(
        &self,
        paths: &Paths,
        owner: &str,
        id: &str,
        digest: Option<&str>,
        acknowledge: bool,
    ) -> Result<Value> {
        let record = {
            let slot = self.slot.lock();
            if slot.active {
                bail!("transfer recovery is busy");
            }
            self.store.verify()?;
            slot.record
                .as_ref()
                .filter(|r| r.owner == owner && r.id == id)
                .cloned()
                .ok_or_else(|| user(ToolErrorKind::NotFound, "unknown transfer recovery ID"))?
        };
        record.validate()?;
        record.parents_match()?;
        paths.require_read(&record.source)?;
        paths.require_write(&record.destination)?;
        if record.operation == "move" {
            paths.require_write(&record.source)?;
        }
        let mut affected = vec![record.destination.clone(), record.stage(), record.backup()];
        if record.operation == "move" {
            affected.extend([record.source.clone(), record.quarantine()]);
        }
        for path in &affected {
            paths.require_subtree(path, true)?;
        }
        affected.push(record.source.clone());
        paths.require_context(&[], &affected, digest)?;
        let mut restored = Vec::new();
        if !acknowledge {
            let quarantine = record.quarantine();
            if record.operation == "move"
                && !record.source_cleanup_started
                && identity(&record.source)?.is_none()
                && identity(&quarantine)?.as_ref() == Some(&record.source_id)
            {
                record.parents_match()?;
                publish_new_path(&quarantine, &record.source)?;
                restored.push(record.source.clone());
            }
            let backup = record.backup();
            if !record.backup_cleanup_started
                && identity(&record.destination)?.is_none()
                && let Some(expected) = &record.previous_destination
                && identity(&backup)?.as_ref() == Some(expected)
            {
                record.parents_match()?;
                publish_new_path(&backup, &record.destination)?;
                restored.push(record.destination.clone());
            }
        }
        let artifacts = [record.stage(), record.backup(), record.quarantine()]
            .into_iter()
            .filter(|p| super::path_lexists(p))
            .collect::<Vec<_>>();
        let source = identity(&record.source)?;
        let destination = identity(&record.destination)?;
        // Never discard an ambiguous record automatically. The user can
        // explicitly acknowledge it after reviewing the preserved paths.
        let original_intact = source.as_ref() == Some(&record.source_id)
            && (record.phase == "preparing" || destination == record.previous_destination);
        let committed = record.published_id.is_some()
            && destination == record.published_id
            && (record.operation == "copy" || source.is_none());
        let clear = acknowledge || (artifacts.is_empty() && (original_intact || committed));
        if clear {
            self.save(None)?;
        }
        Ok(
            json!({"pending":!clear,"storage_available":true,"acknowledged":acknowledge,
            "record":record.row(),"restored_paths":restored,"retained_artifacts":artifacts,
            "source_present":source.is_some(),"destination_present":destination.is_some(),
            "original_identity_intact":original_intact,"published_identity_present":committed,
            "automatic_deletion":false}),
        )
    }
}

pub(super) struct Transaction<'a> {
    recovery: &'a Recovery,
    record: Record,
}
impl Transaction<'_> {
    pub fn stage(&self) -> PathBuf {
        self.record.stage()
    }
    pub fn quarantine(&self) -> PathBuf {
        self.record.quarantine()
    }
    fn save(&self) -> Result<()> {
        self.recovery.save(Some(self.record.clone()))
    }
    pub fn prepare_publish(&mut self, payload: &Path, overwrite: bool) -> Result<Option<PathBuf>> {
        self.record.parents_match()?;
        if existing(&self.record.source)? != self.record.source_id {
            bail!("transfer source identity changed");
        }
        self.record.previous_destination = identity(&self.record.destination)?;
        if self.record.previous_destination.is_some() && !overwrite {
            bail!("destination already exists");
        }
        self.record.published_id = Some(existing(payload)?);
        self.record.staged = payload != self.record.source;
        self.record.phase = "publishing".into();
        self.save()?;
        if let Some(expected) = &self.record.previous_destination {
            let backup = self.record.backup();
            if identity(&self.record.destination)?.as_ref() != Some(expected) {
                bail!("transfer destination identity changed");
            }
            publish_new_path(&self.record.destination, &backup)?;
            if identity(&backup)?.as_ref() != Some(expected) {
                bail!(
                    "transfer backup identity changed; original retained at {}",
                    backup.display()
                );
            }
            #[cfg(test)]
            fault("after_backup");
            Ok(Some(backup))
        } else {
            Ok(None)
        }
    }
    pub fn publish(&self, payload: &Path) -> Result<()> {
        self.record.parents_match()?;
        if identity(payload)? != self.record.published_id {
            bail!("transfer payload identity changed");
        }
        publish_new_path(payload, &self.record.destination)?;
        #[cfg(test)]
        fault("after_publish");
        Ok(())
    }
    pub fn restore_backup(&self, backup: Option<&Path>) -> Result<()> {
        if let Some(backup) = backup {
            self.record.parents_match()?;
            if backup != self.record.backup()
                || identity(backup)? != self.record.previous_destination
            {
                bail!(
                    "transfer backup identity changed; retained at {}",
                    backup.display()
                );
            }
            publish_new_path(backup, &self.record.destination).with_context(|| {
                format!(
                    "destination changed; previous data preserved at {}",
                    backup.display()
                )
            })?;
        }
        Ok(())
    }
    pub fn reset(&mut self) -> Result<()> {
        self.record.phase = "preparing".into();
        self.record.previous_destination = None;
        self.record.published_id = None;
        self.record.staged = false;
        self.save()
    }
    pub fn before_quarantine(&mut self) -> Result<()> {
        self.record.parents_match()?;
        if existing(&self.record.source)? != self.record.source_id
            || identity(&self.record.destination)? != self.record.published_id
        {
            bail!("transfer identity changed before source quarantine");
        }
        self.record.phase = "quarantining".into();
        self.save()
    }
    pub fn before_source_cleanup(&mut self) -> Result<()> {
        self.record.parents_match()?;
        if identity(&self.record.quarantine())?.as_ref() != Some(&self.record.source_id)
            || identity(&self.record.destination)? != self.record.published_id
        {
            bail!("transfer identity changed before source cleanup");
        }
        self.record.phase = "source_cleanup".into();
        self.record.source_cleanup_started = true;
        self.save()
    }
    pub fn finish_backup(&mut self, result: &mut Value, backup: Option<&Path>) {
        if let Some(backup) = backup {
            let cleanup = (|| -> Result<()> {
                self.record.parents_match()?;
                if identity(backup)? != self.record.previous_destination
                    || identity(&self.record.destination)? != self.record.published_id
                {
                    bail!("transfer backup or published destination identity changed");
                }
                self.record.phase = "backup_cleanup".into();
                self.record.backup_cleanup_started = true;
                self.save()?;
                #[cfg(test)]
                fault("before_backup_cleanup");
                remove_path_if_exists(backup)
            })();
            if let Err(error) = cleanup {
                result["warning"] = json!(format!(
                    "operation published; backup cleanup deferred: {error}"
                ));
                result["preserved_backup"] = json!(backup);
            }
        }
    }
    pub fn finish(self, mut result: Result<Value>) -> Result<Value> {
        let assessment = (|| -> Result<bool> {
            self.record.parents_match()?;
            let artifacts_absent = [
                self.record.stage(),
                self.record.backup(),
                self.record.quarantine(),
            ]
            .iter()
            .all(|path| matches!(identity(path), Ok(None)));
            if !artifacts_absent {
                return Ok(false);
            }
            if let Ok(value) = &result
                && value.get("warning").is_none()
                && value
                    .get("copied")
                    .or(value.get("moved"))
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                return Ok(true);
            }
            if self.record.phase == "preparing" {
                return Ok(true);
            }
            Ok(
                identity(&self.record.source)?.as_ref() == Some(&self.record.source_id)
                    && identity(&self.record.destination)? == self.record.previous_destination,
            )
        })();
        let clear = matches!(assessment, Ok(true)) && self.recovery.save(None).is_ok();
        if !clear {
            match &mut result {
                Ok(value) => {
                    value["recovery_id"] = json!(self.record.id);
                    value["recovery_pending"] = json!(true);
                }
                Err(_) => {
                    return result.with_context(|| {
                        format!(
                            "interrupted-transfer recovery pending; ID {}",
                            self.record.id
                        )
                    });
                }
            }
        }
        result
    }
}
impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        self.recovery.slot.lock().active = false;
    }
}

#[cfg(test)]
pub(super) fn fault(phase: &str) {
    if std::env::var("WEBJK_TEST_TRANSFER_CRASH").as_deref() == Ok(phase) {
        std::process::exit(77);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn unauthenticated_local_owner_can_create_and_finish_journal() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-local-transfer-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, b"local")?;
        let txn = paths
            .transfer_recovery
            .begin(&paths, "", "copy", &source, &destination)?;
        assert!(paths.transfer_recovery.status(Some(""))["record"].is_object());
        assert!(paths.transfer_recovery.status(Some("other"))["record"].is_null());
        drop(txn);
        let row = paths.transfer_recovery.status(Some(""));
        let id = row["record"]["recovery_id"]
            .as_str()
            .context("recovery ID")?;
        let result = paths
            .transfer_recovery
            .recover(&paths, "", id, None, false)?;
        assert_eq!(result["pending"], false);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn crash_child() -> Result<()> {
        let Some(root) = std::env::var_os("WEBJK_TEST_TRANSFER_ROOT").map(PathBuf::from) else {
            return Ok(());
        };
        let phase = std::env::var("WEBJK_TEST_TRANSFER_CRASH")?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let source = root.join("source");
        let destination = root.join("destination");
        if matches!(phase.as_str(), "after_quarantine" | "during_source_cleanup") {
            // Exercise actual rename and durable deletion boundaries even on
            // CI hosts with only one volume. Cross-volume I/O is tested separately.
            let mut txn = paths.transfer_recovery.begin(
                &paths,
                "test-owner",
                "move",
                &source,
                &destination,
            )?;
            let stage = txn.stage();
            fs::create_dir(&stage)?;
            let payload = stage.join("payload");
            fs::create_dir(&payload)?;
            fs::write(payload.join("one"), b"first")?;
            fs::write(payload.join("two"), b"second")?;
            txn.prepare_publish(&payload, true)?;
            txn.publish(&payload)?;
            txn.before_quarantine()?;
            publish_new_path(&source, &txn.quarantine())?;
            fault("after_quarantine");
            txn.before_source_cleanup()?;
            fs::remove_file(txn.quarantine().join("one"))?;
            fault("during_source_cleanup");
        } else {
            paths.copy(
                source.to_str().unwrap(),
                destination.to_str().unwrap(),
                true,
                None,
            )?;
        }
        bail!("expected injected process exit")
    }

    #[test]
    fn interrupted_transfer_recovery_preserves_user_data_across_process_exit() -> Result<()> {
        for (phase, conflict) in [
            ("after_stage_created", false),
            ("after_backup", false),
            ("after_backup", true),
            ("after_publish", false),
            ("before_backup_cleanup", false),
            ("after_quarantine", false),
            ("during_source_cleanup", false),
        ] {
            let root =
                std::env::temp_dir().join(format!("webjk-transfer-crash-{}", Uuid::new_v4()));
            fs::create_dir_all(&root)?;
            let source = root.join("source");
            let destination = root.join("destination");
            let move_test = matches!(phase, "after_quarantine" | "during_source_cleanup");
            if move_test {
                fs::create_dir(&source)?;
                fs::write(source.join("one"), b"first")?;
                fs::write(source.join("two"), b"second")?;
            } else {
                fs::write(&source, b"new source")?;
            }
            fs::write(&destination, b"old destination")?;
            let exit = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "tools::transfer_recovery::tests::crash_child",
                    "--nocapture",
                ])
                .env("WEBJK_TEST_TRANSFER_ROOT", &root)
                .env("WEBJK_TEST_TRANSFER_CRASH", phase)
                .status()?;
            assert_eq!(exit.code(), Some(77), "{phase}");
            let paths = Paths::new(root.clone(), &root, root.join("state"));
            assert!(paths.transfer_recovery.require_clear().is_err());
            let public = paths.transfer_recovery.status(None);
            assert_eq!(public["pending"], true);
            assert!(public.get("record").is_none());
            let status = paths.transfer_recovery.status(Some("test-owner"));
            let row = &status["record"];
            let id = row["recovery_id"].as_str().context("missing recovery id")?;
            let backup = PathBuf::from(row["backup_path"].as_str().unwrap());
            let quarantine = PathBuf::from(row["quarantine_path"].as_str().unwrap());
            assert!(
                paths
                    .transfer_recovery
                    .recover(&paths, "other-owner", id, None, false)
                    .is_err()
            );
            if conflict {
                fs::write(&destination, b"external destination")?;
            }
            let recovered =
                paths
                    .transfer_recovery
                    .recover(&paths, "test-owner", id, None, false)?;
            assert_eq!(recovered["automatic_deletion"], false);
            match phase {
                "after_stage_created" => assert_eq!(fs::read(&destination)?, b"old destination"),
                "after_backup" if conflict => {
                    assert_eq!(fs::read(&destination)?, b"external destination");
                    assert_eq!(fs::read(&backup)?, b"old destination");
                }
                "after_backup" => {
                    assert_eq!(fs::read(&destination)?, b"old destination");
                    assert!(!backup.exists());
                }
                "after_publish" | "before_backup_cleanup" => {
                    assert_eq!(fs::read(&destination)?, b"new source");
                    assert_eq!(fs::read(&backup)?, b"old destination");
                }
                "after_quarantine" => {
                    assert_eq!(fs::read(source.join("one"))?, b"first");
                    assert_eq!(fs::read(source.join("two"))?, b"second");
                    assert!(!quarantine.exists());
                    assert_eq!(fs::read(destination.join("one"))?, b"first");
                }
                "during_source_cleanup" => {
                    assert!(!source.exists());
                    assert!(!quarantine.join("one").exists());
                    assert_eq!(fs::read(quarantine.join("two"))?, b"second");
                    assert_eq!(fs::read(destination.join("one"))?, b"first");
                }
                _ => unreachable!(),
            }
            assert_eq!(recovered["pending"], true, "{phase}");
            let retained = recovered["retained_artifacts"].as_array().unwrap().clone();
            let ack = paths
                .transfer_recovery
                .recover(&paths, "test-owner", id, None, true)?;
            assert_eq!(ack["pending"], false);
            assert_eq!(ack["retained_artifacts"], json!(retained));
            paths.transfer_recovery.require_clear()?;
            for item in retained {
                assert!(Path::new(item.as_str().unwrap()).exists());
            }
            drop(paths);
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn corrupted_transfer_journal_fails_closed() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-transfer-corrupt-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let journal = root.join("interrupted-transfer.json");
        let original = b"{\"version\":1,\"record\":null,\"checksum\":\"invalid\"}";
        fs::write(&journal, original)?;
        let recovery = Recovery::load(journal.clone());
        assert_eq!(
            recovery.status(Some("test-owner"))["storage_available"],
            false
        );
        assert!(recovery.require_clear().is_err());
        assert_eq!(fs::read(&journal)?, original);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
