mod reviewed;

use crate::{
    patch,
    state::now,
    storage::{atomic_write_checked, bounded_json, delete_checked, file_state, sha256},
    tools::{MAX_TEXT_BYTES, MAX_TOOL_OUTPUT, Paths, Processes},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const WORKFLOW_TTL_SECONDS: u64 = 24 * 60 * 60;
const MAX_CHANGED_PATHS: usize = 50;
const MAX_READ_PATHS: usize = 20;
const MAX_WORKFLOW_BYTES: usize = 8 * 1024 * 1024;
const MAX_WORKFLOW_LOAD_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKFLOW_STORE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_WORKFLOWS: usize = 2048;
const MAX_LIST_SCAN: usize = 128;
const MAX_LIST_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
struct ApplyRecord {
    request_id: String,
    patch_digest: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_is_warning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verify: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result_omitted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<Progress>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Progress {
    phase: String,
    started_at: u64,
    updated_at: u64,
    total_steps: usize,
    current_step: Option<usize>,
    patch_applied: bool,
    undo_id: Option<String>,
    verification: Vec<Value>,
    rollback: Option<String>,
}

impl Progress {
    fn new(total_steps: usize) -> Self {
        let time = now();
        Self {
            phase: "applying".into(),
            started_at: time,
            updated_at: time,
            total_steps,
            current_step: None,
            patch_applied: false,
            undo_id: None,
            verification: Vec::new(),
            rollback: None,
        }
    }
    fn phase(&mut self, phase: &str) {
        self.phase = phase.into();
        self.updated_at = now();
    }
}

fn verification_summary(value: &Value, index: usize, kind: Option<&str>) -> Value {
    json!({"step":index+1,"kind":kind,"command":value["command"],"cwd":value["cwd"],
        "return_code":value["return_code"],"timed_out":value["timed_out"],
        "duration_ms":value["duration_ms"],"stdout_chars":value["stdout_chars"],"stderr_chars":value["stderr_chars"],
        "output_truncated":value["output_truncated"],"stdout_artifact_path":value["stdout_artifact_path"],
        "stderr_artifact_path":value["stderr_artifact_path"],
        "passed":value["return_code"].as_i64()==Some(0)&&value["timed_out"]!=true})
}

#[derive(Clone, Serialize, Deserialize)]
struct Inspection {
    workflow_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner: String,
    created_at: u64,
    root: PathBuf,
    instruction_digest: String,
    files: BTreeMap<PathBuf, Option<String>>,
    verification_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed_plan: Option<reviewed::Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    apply: Option<ApplyRecord>,
}

pub struct Workflows {
    dir: PathBuf,
    lock: tokio::sync::Mutex<()>,
    active: parking_lot::Mutex<Option<String>>,
}

struct Active<'a>(&'a parking_lot::Mutex<Option<String>>);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

impl Workflows {
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        Self {
            dir,
            lock: tokio::sync::Mutex::new(()),
            active: parking_lot::Mutex::new(None),
        }
    }

    fn valid_id(value: &str) -> bool {
        (8..=80).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    }

    fn file(&self, id: &str) -> Result<PathBuf> {
        if !Self::valid_id(id) {
            bail!("invalid workflow or request identifier")
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn save(&self, inspection: &Inspection, previous: &mut Option<Vec<u8>>) -> Result<()> {
        let payload = bounded_json(inspection, MAX_WORKFLOW_BYTES)?
            .context("workflow record exceeds storage limit")?;
        atomic_write_checked(
            &self.file(&inspection.workflow_id)?,
            &payload,
            previous.as_deref(),
        )?;
        *previous = Some(payload);
        Ok(())
    }

    fn read_record(&self, id: &str) -> Result<(Inspection, Vec<u8>)> {
        self.read_record_bounded(id, MAX_WORKFLOW_LOAD_BYTES)
    }

    fn read_record_bounded(&self, id: &str, limit: usize) -> Result<(Inspection, Vec<u8>)> {
        let payload = file_state(&self.file(id)?, limit)
            .context("could not read workflow inspection")?
            .ok_or_else(|| {
                crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::NotFound,
                    "unknown workflow_id",
                )
            })?;
        let value: Inspection =
            serde_json::from_slice(&payload).context("could not parse workflow inspection")?;
        if value.workflow_id != id {
            bail!("workflow record identity mismatch");
        }
        Ok((value, payload))
    }

    fn load_record(&self, id: &str) -> Result<(Inspection, Vec<u8>)> {
        let (value, payload) = self.read_record(id)?;
        if now().saturating_sub(value.created_at) > WORKFLOW_TTL_SECONDS {
            if value
                .apply
                .as_ref()
                .is_some_and(|record| record.status == "pending")
            {
                bail!(
                    "expired workflow has a pending effect; inspect filesystem state before continuing"
                );
            }
            bail!("workflow inspection expired; inspect again")
        }
        Ok((value, payload))
    }

    #[cfg(test)]
    fn load(&self, id: &str) -> Result<Inspection> {
        self.load_record(id).map(|(record, _)| record)
    }

    // Expire only our recognizable records, never pending or corrupt state.
    // Reserve enough space for a terminal record before starting any patch.
    fn capacity(&self, reserve: u64, new_record: bool) -> Result<()> {
        let mut bytes = 0u64;
        let mut count = 0usize;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("json")
                || name.len() != 32
                || !name.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            let old = metadata
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|elapsed| elapsed.as_secs() > WORKFLOW_TTL_SECONDS);
            if old
                && let Ok(Some(payload)) = file_state(&path, MAX_WORKFLOW_LOAD_BYTES)
                && let Ok(record) = serde_json::from_slice::<Inspection>(&payload)
                && record.workflow_id == name
                && now().saturating_sub(record.created_at) > WORKFLOW_TTL_SECONDS
                && record
                    .apply
                    .as_ref()
                    .is_none_or(|r| matches!(r.status.as_str(), "completed" | "failed"))
                && delete_checked(&path, &payload).is_ok()
            {
                continue;
            }
            count = count.saturating_add(1);
            bytes = bytes.saturating_add(metadata.len());
        }
        if count.saturating_add(usize::from(new_record)) > MAX_WORKFLOWS
            || bytes.saturating_add(reserve) > MAX_WORKFLOW_STORE_BYTES
        {
            bail!("workflow storage capacity exhausted; pending or unrecognized records preserved")
        }
        Ok(())
    }

    pub async fn inspect(&self, owner: &str, paths: &Paths, args: &Value) -> Result<Value> {
        let _guard = self.lock.lock().await;
        let root = paths.resolve(args.get("path").and_then(Value::as_str))?;
        paths.require_read(&root)?;
        if !root.is_dir() {
            bail!("workflow path must be an existing directory")
        }
        let root = root.canonicalize()?;
        paths.require_read(&root)?;
        let changed = strings(args, "changed_paths", MAX_CHANGED_PATHS)?;
        if changed.is_empty() {
            bail!("changed_paths must contain at least one target file")
        }
        let reads = strings(args, "read_paths", MAX_READ_PATHS)?;
        let mut files = BTreeMap::new();
        let mut context_paths = Vec::new();
        for value in &changed {
            let target = paths.scoped_path(&root, value)?;
            paths.require_read(&target)?;
            paths.require_write(&target)?;
            files.insert(target.clone(), file_hash(&target)?);
            context_paths.push(target);
        }
        let references = context_paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        let instruction = paths.project_instructions(&references, None)?;
        let instruction_digest = instruction["digest"].as_str().unwrap_or("").to_string();
        let mode = match args.get("verification_mode") {
            None => "legacy",
            Some(value) => value
                .as_str()
                .filter(|s| matches!(*s, "legacy" | "reviewed"))
                .context("verification_mode must be legacy or reviewed")?,
        };
        let (reviewed_plan, verification_instructions) = if mode == "reviewed" {
            if instruction["truncated"] == true {
                bail!("target instructions are truncated; narrow the workflow");
            }
            let (kinds, timeout) = reviewed::Plan::options(args)?;
            let (plan, context) = reviewed::Plan::build(paths, &root, &files, kinds, timeout)?;
            (Some(plan), Some(context))
        } else {
            if args.get("verification_kinds").is_some()
                || args.get("verification_timeout_seconds").is_some()
            {
                bail!("verification_kinds and verification_timeout_seconds require reviewed mode");
            }
            (None, None)
        };
        let commands = if let Some(plan) = &reviewed_plan {
            plan.steps.iter().map(|step| step.command.clone()).collect()
        } else {
            verification_commands(&root, &files)
        };
        let workflow_id = uuid::Uuid::new_v4().simple().to_string();
        let inspection = Inspection {
            workflow_id: workflow_id.clone(),
            owner: owner.to_owned(),
            created_at: now(),
            root: root.clone(),
            instruction_digest: instruction_digest.clone(),
            files,
            verification_commands: commands.clone(),
            reviewed_plan,
            apply: None,
        };
        let max_total = args
            .get("max_total_chars")
            .and_then(Value::as_u64)
            .unwrap_or(40_000) as usize;
        let mut remaining = max_total.clamp(1_000, MAX_TOOL_OUTPUT);
        let mut evidence = Vec::new();
        for value in reads {
            if remaining < 1_000 {
                break;
            }
            let target = paths.scoped_path(&root, &value)?;
            paths.require_read(&target)?;
            let item = paths.read_text(
                &target.display().to_string(),
                1,
                2_000,
                remaining.min(20_000),
                0,
            )?;
            remaining = remaining.saturating_sub(item.to_string().chars().count());
            evidence.push(item);
        }
        let mut result = json!({
            "status":"READY", "workflow_id":workflow_id, "root":root,
            "instruction_digest":instruction_digest,
            "target_hashes":inspection.files,
            "verification_commands":commands, "evidence":evidence,
            "expires_in_seconds":WORKFLOW_TTL_SECONDS,"verification_mode":mode
        });
        if let Some(plan) = &inspection.reviewed_plan {
            result["verification_plan"] = plan.response()?;
            result["verification_instructions"] = json!(verification_instructions);
            result["target_instructions"] = instruction;
            // Keep review evidence and complete plan intact. Narrow the task
            // instead of silently dropping approval-relevant information.
            if result.to_string().chars().count() > MAX_TOOL_OUTPUT {
                bail!(
                    "reviewed workflow response exceeds output limit; narrow targets or evidence"
                );
            }
        }
        // Failed evidence collection must not leave an orphaned inspection.
        self.capacity(MAX_WORKFLOW_BYTES as u64, true)?;
        self.save(&inspection, &mut None)?;
        Ok(result)
    }

    /// Read the atomically published record without waiting on the apply lock.
    /// A pending record without a live apply is uncertain, never auto-replayed.
    pub fn status(
        &self,
        owner: &str,
        paths: &Paths,
        id: &str,
        include_plan: bool,
        include_output: bool,
    ) -> Result<Value> {
        let (inspection, _) = self.read_record(id)?;
        if inspection.owner != owner {
            bail!("unknown workflow_id");
        }
        paths.require_read(&inspection.root)?;
        for path in inspection.files.keys() {
            paths.require_read(path)?;
        }
        if let Some(plan) = &inspection.reviewed_plan {
            for path in plan.inputs.keys() {
                paths.require_read(path)?;
            }
            for step in &plan.steps {
                paths.require_read(&step.cwd)?;
            }
        }
        let age = now().saturating_sub(inspection.created_at);
        let expired = age > WORKFLOW_TTL_SECONDS;
        let record = inspection.apply.as_ref();
        let active = record.is_some_and(|r| r.status == "pending")
            && self.active.lock().as_deref() == Some(id);
        let raw_status = record.map(|r| r.status.as_str()).unwrap_or("ready");
        let status = match raw_status {
            "pending" if active => "running",
            "pending" => "interrupted",
            "ready" if expired => "expired",
            other => other,
        };
        let progress = record.and_then(|r| r.progress.as_ref());
        let result = record.and_then(|r| r.result.as_ref());
        let outputs = result.and_then(|r| r["verification"].as_array());
        let summaries = progress.map(|p| p.verification.clone()).unwrap_or_else(|| {
            outputs
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, row)| verification_summary(row, i, None))
                .collect()
        });
        let total_steps = progress.map(|p| p.total_steps).unwrap_or_else(|| {
            if record.and_then(|r| r.verify) == Some(false) {
                0
            } else {
                inspection.verification_commands.len()
            }
        });
        let passed_steps = summaries.iter().filter(|row| row["passed"] == true).count();
        let failed_steps = summaries
            .iter()
            .filter(|row| row["passed"] == false)
            .count();
        let mut response = json!({"workflow_id":id,"root":inspection.root,"status":status,
            "durable_status":raw_status,"active":active,"expired":expired,"expires_in_seconds":WORKFLOW_TTL_SECONDS.saturating_sub(age),
            "created_at":inspection.created_at,"target_count":inspection.files.len(),
            "verification_mode":if inspection.reviewed_plan.is_some(){"reviewed"}else{"legacy"},
            "phase":progress.map(|p|p.phase.as_str()).unwrap_or(status),
            "total_steps":total_steps,"completed_steps":summaries.len(),"verification_steps":summaries,
            "passed_steps":passed_steps,"failed_steps":failed_steps,
            "current_step":progress.and_then(|p|p.current_step),
            "patch_applied":progress.map(|p|p.patch_applied),
            "undo_id":progress.and_then(|p|p.undo_id.as_deref()).or_else(||result.and_then(|v|v["undo_id"].as_str())),
            "rollback":progress.and_then(|p|p.rollback.as_deref()),
            "started_at":progress.map(|p|p.started_at),"updated_at":progress.map(|p|p.updated_at),
            "requires_review":status=="interrupted",
            "error":record.and_then(|r|r.error.as_deref()).map(|e|e.chars().take(500).collect::<String>()),
            "result_omitted":record.and_then(|r|r.result_omitted).unwrap_or(false),
            "finished":matches!(status,"completed"|"failed"|"expired")});
        if let Some(plan) = &inspection.reviewed_plan {
            response["plan_sha256"] = json!(plan.digest()?);
            if include_plan {
                response["verification_plan"] = plan.response()?;
            }
        } else if include_plan {
            response["verification_commands"] = json!(inspection.verification_commands);
        }
        if include_output {
            response["verification_output_excerpts"]=json!(outputs.into_iter().flatten().enumerate().map(|(i,row)|{
                let excerpt=|key:&str|row[key].as_str().unwrap_or("").chars().take(2000).collect::<String>();
                json!({"step":i+1,"stdout_excerpt":excerpt("stdout"),"stderr_excerpt":excerpt("stderr"),"excerpt_limit_chars_per_stream":2000})
            }).collect::<Vec<_>>());
        }
        if response.to_string().chars().count() > MAX_TOOL_OUTPUT {
            bail!("workflow status exceeds output limit; omit plan and output excerpts");
        }
        Ok(response)
    }

    /// Enumerate recent records without deleting or advancing any workflow.
    /// Pagination hashes the listing order; never return another owner's rows.
    pub fn list(&self, owner: &str, paths: &Paths, args: &Value) -> Result<Value> {
        let integer = |key: &str, default: usize, max: usize| -> Result<usize> {
            match args.get(key) {
                None => Ok(default),
                Some(v) => v
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n <= max)
                    .with_context(|| format!("{key} must be a bounded nonnegative integer")),
            }
        };
        let cursor = integer("cursor", 0, MAX_WORKFLOWS)?;
        let page = integer("max_entries", 20, 100)?.max(1);
        let root = match args.get("path") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let root = paths
                    .resolve(Some(v.as_str().context("path must be a string")?))?
                    .canonicalize()?;
                paths.require_read(&root)?;
                Some(root)
            }
        };
        let mut rows = Vec::new();
        for (index, entry) in fs::read_dir(&self.dir)?.enumerate() {
            if index >= 16384 {
                bail!("workflow listing directory scan exceeds limit");
            }
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_stem().and_then(|v| v.to_str()) else {
                continue;
            };
            if path.extension().and_then(|v| v.to_str()) != Some("json")
                || name.len() != 32
                || !name.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                continue;
            }
            if rows.len() >= MAX_WORKFLOWS {
                bail!("workflow listing exceeds storage record limit");
            }
            rows.push((name.to_string(), metadata.modified().ok(), metadata.len()));
        }
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(owner.as_bytes());
        hash.update([0]);
        if let Some(root) = &root {
            hash.update(root.to_string_lossy().as_bytes());
        }
        hash.update([0]);
        for (id, modified, size) in &rows {
            hash.update(id.as_bytes());
            hash.update(size.to_le_bytes());
            let stamp = modified
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            hash.update(stamp.to_le_bytes());
        }
        let digest = hex::encode(hash.finalize());
        let expected = args.get("expected_listing_sha256").and_then(Value::as_str);
        if (cursor > 0 && expected.is_none()) || expected.is_some_and(|v| v != digest) {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "workflow listing changed or cursor lacks expected_listing_sha256; restart at cursor zero",
            ));
        }
        if cursor > rows.len() {
            bail!("workflow listing cursor exceeds record count");
        }
        let mut output = Vec::new();
        let mut output_chars = 512usize;
        let mut next = cursor;
        let mut read_bytes = 0u64;
        for (id, _, size) in rows.iter().skip(cursor).take(MAX_LIST_SCAN) {
            if output.len() >= page {
                break;
            }
            if *size > MAX_WORKFLOW_LOAD_BYTES as u64 {
                next += 1;
                continue;
            }
            if read_bytes.saturating_add(*size) > MAX_LIST_BYTES {
                break;
            }
            let limit = (MAX_LIST_BYTES - read_bytes).min(MAX_WORKFLOW_LOAD_BYTES as u64) as usize;
            // Corrupt or concurrently replaced records are not disclosed or
            // cleaned up here. Status by known ID reports the actual failure.
            let Ok((record, payload)) = self.read_record_bounded(id, limit) else {
                next += 1;
                continue;
            };
            read_bytes += payload.len() as u64;
            next += 1;
            if record.owner != owner
                || root.as_ref().is_some_and(|p| {
                    p != &record
                        .root
                        .canonicalize()
                        .unwrap_or_else(|_| record.root.clone())
                })
            {
                continue;
            }
            if paths.require_read(&record.root).is_err()
                || record.files.keys().any(|p| paths.require_read(p).is_err())
            {
                continue;
            }
            let raw = record
                .apply
                .as_ref()
                .map(|r| r.status.as_str())
                .unwrap_or("ready");
            let active = raw == "pending" && self.active.lock().as_deref() == Some(id);
            let expired = now().saturating_sub(record.created_at) > WORKFLOW_TTL_SECONDS;
            let status = match raw {
                "pending" if active => "running",
                "pending" => "interrupted",
                "ready" if expired => "expired",
                other => other,
            };
            let progress = record.apply.as_ref().and_then(|r| r.progress.as_ref());
            let row = json!({"workflow_id":id,"root":record.root,"status":status,
                "created_at":record.created_at,"updated_at":progress.map(|p|p.updated_at),
                "phase":progress.map(|p|p.phase.as_str()).unwrap_or(status),"active":active,
                "expired":expired,"target_count":record.files.len(),
                "total_steps":progress.map(|p|p.total_steps).unwrap_or(record.verification_commands.len()),
                "completed_steps":progress.map(|p|p.verification.len()).unwrap_or(0),
                "verification_mode":if record.reviewed_plan.is_some(){"reviewed"}else{"legacy"}});
            let chars = row.to_string().chars().count() + 1;
            if output_chars.saturating_add(chars) > MAX_TOOL_OUTPUT {
                if output.is_empty() {
                    bail!("workflow listing row exceeds output limit");
                }
                next -= 1;
                break;
            }
            output_chars += chars;
            output.push(row);
        }
        Ok(json!({"workflows":output,"listing_sha256":digest,
            "next_cursor":if next<rows.len(){Some(next)}else{None},"truncated":next<rows.len(),
            "order":"last_modified_desc","read_only":true}))
    }

    pub async fn apply(
        &self,
        owner: &str,
        paths: &Paths,
        processes: &Processes,
        args: &Value,
    ) -> Result<Value> {
        let _guard = self.lock.lock().await;
        let workflow_id = required(args, "workflow_id")?;
        let request_id = required(args, "request_id")?;
        if !Self::valid_id(request_id) {
            bail!("invalid request_id")
        }
        let patch_text = required(args, "patch")?;
        let patch_digest = sha256(patch_text.as_bytes());
        let (mut inspection, bytes) = self.load_record(workflow_id)?;
        let mut durable = Some(bytes);
        let verify = match args.get("verify") {
            None => true,
            Some(value) => value.as_bool().context("verify must be a boolean")?,
        };
        if inspection.owner != owner {
            bail!("unknown workflow_id");
        }
        if verify && let Some(plan) = &inspection.reviewed_plan {
            let digest = plan.digest()?;
            if args.get("approved_plan_sha256").and_then(Value::as_str) != Some(digest.as_str()) {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "reviewed verification requires the exact approved_plan_sha256 from workflow_inspect",
                ));
            }
        }
        if let Some(record) = &inspection.apply {
            if record.request_id != request_id
                || record.patch_digest != patch_digest
                || record.verify.is_some_and(|v| v != verify)
            {
                bail!("workflow was already applied with a different request")
            }
            return match record.status.as_str() {
                "completed" if record.result_omitted == Some(true) => bail!(
                    "workflow already completed; response was not retained; inspect target instead of reapplying"
                ),
                "completed" => {
                    let mut result = record.result.clone().unwrap_or_else(|| json!({}));
                    result
                        .as_object_mut()
                        .unwrap()
                        .insert("replayed".into(), json!(true));
                    Ok(result)
                }
                "failed" => Err(crate::tool_error::replay_failure(
                    format!(
                        "replayed failed workflow: {}",
                        record.error.as_deref().unwrap_or("unknown error")
                    ),
                    record.error_is_warning,
                )),
                _ => bail!(
                    "workflow apply is pending after an interrupted request; inspect filesystem state before continuing"
                ),
            };
        }

        let affected = patch::affected_paths(paths, patch_text)?;
        for path in &affected {
            // inspect() stores canonical scoped paths. Resolve affected paths the
            // same way: Windows temp roots may use an 8.3 spelling, whereas
            // canonicalize() expands it and returns a verbatim long path.
            // A final reparse point is different: patch replacement could change
            // the link itself instead of the inspected target.
            match fs::symlink_metadata(path) {
                Ok(metadata) => {
                    let link = metadata.file_type().is_symlink();
                    #[cfg(windows)]
                    let link = {
                        use std::os::windows::fs::MetadataExt;
                        link || metadata.file_attributes() & 0x400 != 0
                    };
                    if link {
                        bail!(
                            "workflow patch target is a reparse point: {}",
                            path.display()
                        );
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).context("could not inspect workflow patch target");
                }
            }
            let raw = path
                .to_str()
                .context("workflow path is not valid Unicode")?;
            let canonical = paths.scoped_path(&inspection.root, raw)?;
            if !inspection.files.contains_key(&canonical) {
                bail!("patch affects a path that was not declared during workflow_inspect")
            }
            if verify
                && inspection.reviewed_plan.is_some()
                && reviewed::is_control_input(&canonical)
            {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "reviewed verification cannot change its command/config/instruction inputs in the same patch; use verify=false then inspect a fresh plan",
                ));
            }
        }
        for (path, expected_hash) in &inspection.files {
            paths.require_read(path)?;
            paths.require_write(path)?;
            if &file_hash(path)? != expected_hash {
                bail!("target changed after inspection: {}", path.display())
            }
        }
        let references = inspection
            .files
            .keys()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        let current = paths.project_instructions(&references, None)?;
        if current["digest"].as_str().unwrap_or("") != inspection.instruction_digest {
            bail!("AGENTS.md instructions changed after inspection")
        }
        if verify {
            if let Some(plan) = &inspection.reviewed_plan {
                plan.check(paths, &inspection.root, &inspection.files)?;
            } else if !inspection.verification_commands.is_empty() {
                paths.require_read(&inspection.root)?;
                paths.require_write(&inspection.root)?;
            }
        }

        self.capacity(MAX_WORKFLOW_BYTES as u64, false)?;
        inspection.apply = Some(ApplyRecord {
            request_id: request_id.into(),
            patch_digest,
            status: "pending".into(),
            result: None,
            error: None,
            error_is_warning: None,
            verify: Some(verify),
            result_omitted: None,
            progress: Some(Progress::new(if verify {
                inspection.verification_commands.len()
            } else {
                0
            })),
        });
        *self.active.lock() = Some(workflow_id.to_owned());
        let _active = Active(&self.active);
        self.save(&inspection, &mut durable)?;
        let applied = paths.apply_patch_expected(
            owner,
            patch_text,
            Some(&inspection.instruction_digest),
            Some((&inspection.root, &inspection.files)),
        );
        let mut result = match applied {
            Ok(value) => value,
            Err(error) => return self.fail(&mut inspection, &mut durable, error),
        };
        let undo_id = result["undo_id"].as_str().map(str::to_string);
        {
            let progress = inspection
                .apply
                .as_mut()
                .unwrap()
                .progress
                .as_mut()
                .unwrap();
            progress.patch_applied = true;
            progress.undo_id = undo_id.clone();
            progress.phase(if verify && !inspection.verification_commands.is_empty() {
                "verifying"
            } else {
                "finalizing"
            });
        }
        self.save(&inspection,&mut durable).context("workflow checkpoint could not be persisted after patch; inspect target before retrying")?;
        let mut verification = Vec::new();
        let mut post_patch_hashes = None;
        if verify && inspection.reviewed_plan.is_some() {
            match checked_target_hashes(paths, &inspection.files) {
                Ok(hashes) => post_patch_hashes = Some(hashes),
                Err(error) => {
                    return self.rollback_failure(
                        paths,
                        &mut inspection,
                        &mut durable,
                        undo_id.as_deref(),
                        verification,
                        &format!(
                            "could not fingerprint patched targets before verification: {error:#}"
                        ),
                    );
                }
            }
        }
        if verify {
            let steps = if let Some(plan) = &inspection.reviewed_plan {
                plan.steps
                    .iter()
                    .map(|s| {
                        (
                            s.command.clone(),
                            s.cwd.clone(),
                            Some(s.kind.clone()),
                            plan.timeout_seconds,
                        )
                    })
                    .collect::<Vec<_>>()
            } else {
                inspection
                    .verification_commands
                    .iter()
                    .map(|command| (command.clone(), inspection.root.clone(), None, 300))
                    .collect()
            };
            let output_budget = if inspection.reviewed_plan.is_some() {
                (100_000 / steps.len().max(1)).clamp(1000, 20000)
            } else {
                100_000
            };
            for (index, (command, cwd, kind, timeout)) in steps.iter().enumerate() {
                // Recheck approval-relevant configuration and permissions
                // immediately before each command, including after the patch.
                let valid = if let Some(plan) = &inspection.reviewed_plan {
                    plan.check(paths, &inspection.root, &inspection.files)
                } else {
                    paths
                        .require_read(cwd)
                        .and_then(|_| paths.require_write(cwd))
                };
                if let Err(error) = valid {
                    return self.rollback_failure(
                        paths,
                        &mut inspection,
                        &mut durable,
                        undo_id.as_deref(),
                        verification,
                        &format!("verification plan or permissions changed: {error:#}"),
                    );
                }
                {
                    let progress = inspection
                        .apply
                        .as_mut()
                        .unwrap()
                        .progress
                        .as_mut()
                        .unwrap();
                    progress.current_step = Some(index + 1);
                    progress.phase("verifying");
                }
                self.save(&inspection, &mut durable)
                    .context("workflow checkpoint could not be persisted before verification")?;
                let output = processes.run(command, cwd, *timeout, output_budget).await;
                match output {
                    Ok(value)
                        if value["return_code"].as_i64() == Some(0)
                            && value["timed_out"] != true =>
                    {
                        inspection
                            .apply
                            .as_mut()
                            .unwrap()
                            .progress
                            .as_mut()
                            .unwrap()
                            .verification
                            .push(verification_summary(&value, index, kind.as_deref()));
                        verification.push(value);
                        let progress = inspection
                            .apply
                            .as_mut()
                            .unwrap()
                            .progress
                            .as_mut()
                            .unwrap();
                        progress.current_step = None;
                        progress.phase("verifying");
                        self.save(&inspection, &mut durable).context(
                            "workflow checkpoint could not be persisted after verification",
                        )?;
                    }
                    Ok(value) => {
                        inspection
                            .apply
                            .as_mut()
                            .unwrap()
                            .progress
                            .as_mut()
                            .unwrap()
                            .verification
                            .push(verification_summary(&value, index, kind.as_deref()));
                        verification.push(value);
                        return self.rollback_failure(
                            paths,
                            &mut inspection,
                            &mut durable,
                            undo_id.as_deref(),
                            verification,
                            "verification command failed",
                        );
                    }
                    Err(error) => {
                        inspection.apply.as_mut().unwrap().progress.as_mut().unwrap().verification.push(json!({
                            "step":index+1,"kind":kind,"command":command,"cwd":cwd,"passed":false,
                            "error":format!("{error:#}").chars().take(500).collect::<String>()
                        }));
                        return self.rollback_failure(
                            paths,
                            &mut inspection,
                            &mut durable,
                            undo_id.as_deref(),
                            verification,
                            &format!("verification could not run: {error:#}"),
                        );
                    }
                }
            }
        }
        if let Some(expected) = post_patch_hashes {
            if let Some(plan) = &inspection.reviewed_plan
                && let Err(error) = plan.check(paths, &inspection.root, &inspection.files)
            {
                return self.rollback_failure(
                    paths,
                    &mut inspection,
                    &mut durable,
                    undo_id.as_deref(),
                    verification,
                    &format!("verification inputs changed during execution: {error:#}"),
                );
            }
            match checked_target_hashes(paths,&inspection.files) {
                Ok(current) if current==expected=>{result["verification_targets_unchanged"]=json!(true);}
                Ok(_)=>return self.rollback_failure(paths,&mut inspection,&mut durable,undo_id.as_deref(),verification,
                    "verification changed an inspected target after the patch; guarded rollback may refuse"),
                Err(error)=>return self.rollback_failure(paths,&mut inspection,&mut durable,undo_id.as_deref(),verification,
                    &format!("could not recheck targets after verification: {error:#}")),
            }
        }
        result.as_object_mut().unwrap().extend([
            ("workflow_id".into(), json!(workflow_id)),
            ("request_id".into(), json!(request_id)),
            ("status".into(), json!("completed")),
            ("verification".into(), json!(verification)),
            (
                "verification_skipped".into(),
                json!(!verify || inspection.verification_commands.is_empty()),
            ),
            ("replayed".into(), json!(false)),
        ]);
        let record = inspection.apply.as_mut().unwrap();
        record.status = "completed".into();
        if let Some(progress) = record.progress.as_mut() {
            progress.current_step = None;
            progress.phase("completed");
            result["verification_summary"] = json!(progress.verification);
            result["verification_mode"] = json!(if inspection.reviewed_plan.is_some() {
                "reviewed"
            } else {
                "legacy"
            });
        }
        record.result = Some(result.clone());
        if bounded_json(&inspection, MAX_WORKFLOW_BYTES)?.is_none() {
            let record = inspection.apply.as_mut().unwrap();
            record.result = Some(json!({"workflow_result_unavailable":true}));
            record.result_omitted = Some(true);
        }
        self.save(&inspection, &mut durable)?;
        Ok(result)
    }

    fn fail(
        &self,
        inspection: &mut Inspection,
        durable: &mut Option<Vec<u8>>,
        error: anyhow::Error,
    ) -> Result<Value> {
        let message = format!("{error:#}");
        let is_warning = crate::tool_error::classify(&error) == "warning";
        let record = inspection.apply.as_mut().unwrap();
        record.status = "failed".into();
        if let Some(progress) = record.progress.as_mut() {
            progress.phase("failed");
        }
        record.error = Some(message.clone());
        record.error_is_warning = Some(is_warning);
        if bounded_json(inspection, MAX_WORKFLOW_BYTES)?.is_none() {
            inspection.apply.as_mut().unwrap().error =
                Some("workflow failed; error details exceeded storage limit".into());
        }
        self.save(inspection, durable)?;
        Err(crate::tool_error::replay_failure(message, Some(is_warning)))
    }

    fn rollback_failure(
        &self,
        paths: &Paths,
        inspection: &mut Inspection,
        durable: &mut Option<Vec<u8>>,
        undo_id: Option<&str>,
        verification: Vec<Value>,
        reason: &str,
    ) -> Result<Value> {
        if let Some(progress) = inspection.apply.as_mut().unwrap().progress.as_mut() {
            progress.phase("rolling_back");
            // Do not skip guarded rollback merely because checkpoint storage
            // is unavailable. The final save will report storage failure.
            let _ = self.save(inspection, durable);
        }
        let (message, rollback) = match undo_id {
            Some(id) => match paths.undo_edit(
                &inspection.owner,
                Some(id),
                Some(&inspection.instruction_digest),
            ) {
                Ok(_) => (
                    format!("{reason}; applied changes were rolled back"),
                    "completed",
                ),
                Err(error) => (
                    format!("{reason}; CRITICAL: rollback failed: {error:#}"),
                    "failed",
                ),
            },
            None => (
                format!(
                    "{reason}; CRITICAL: no durable undo record; applied changes were NOT rolled back; inspect target"
                ),
                "unavailable",
            ),
        };
        let record = inspection.apply.as_mut().unwrap();
        record.status = "failed".into();
        record.error = Some(message.clone());
        record.error_is_warning = Some(false);
        if let Some(progress) = record.progress.as_mut() {
            progress.current_step = None;
            progress.rollback = Some(rollback.into());
            progress.phase("failed");
        }
        record.result = Some(
            json!({"status":"verification_failed","verification":verification,"error":message}),
        );
        if bounded_json(inspection, MAX_WORKFLOW_BYTES)?.is_none() {
            let record = inspection.apply.as_mut().unwrap();
            record.result = None;
            if record.error.as_ref().is_some_and(|e| e.len() > 4096) {
                record.error = Some("workflow verification failed; inspect filesystem; details exceeded storage limit".into());
            }
        }
        self.save(inspection, durable)
            .with_context(|| format!("could not persist workflow failure: {message}"))?;
        Err(crate::tool_error::replay_failure(message, Some(false)))
    }
}

fn required<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args.get(name)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .with_context(|| format!("{name} is required"))
}

fn strings(args: &Value, name: &str, max: usize) -> Result<Vec<String>> {
    let values = args
        .get(name)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if values.len() > max {
        bail!("{name} supports at most {max} paths")
    }
    values
        .into_iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .with_context(|| format!("{name} must contain strings"))
        })
        .collect()
}

fn file_hash(path: &Path) -> Result<Option<String>> {
    Ok(crate::storage::file_fingerprint(path, MAX_TEXT_BYTES)?.map(|(_, hash)| hash))
}

fn checked_target_hashes(
    paths: &Paths,
    targets: &BTreeMap<PathBuf, Option<String>>,
) -> Result<BTreeMap<PathBuf, Option<String>>> {
    targets
        .keys()
        .map(|path| {
            paths.require_read(path)?;
            Ok((path.clone(), file_hash(path)?))
        })
        .collect()
}

fn verification_commands(root: &Path, files: &BTreeMap<PathBuf, Option<String>>) -> Vec<String> {
    let mut commands = Vec::new();
    if root.join("Cargo.toml").is_file() {
        commands.push("cargo test --workspace".into());
    }
    if root.join("package.json").is_file() {
        commands.push(if root.join("pnpm-lock.yaml").is_file() {
            "pnpm run --if-present test".into()
        } else if root.join("yarn.lock").is_file() {
            "yarn test".into()
        } else {
            "npm test --if-present".into()
        });
    }
    if root.join("pyproject.toml").is_file()
        || root.join("pytest.ini").is_file()
        || root.join("setup.cfg").is_file()
    {
        commands.push("python -m pytest -q".into());
    }
    if root.join("go.mod").is_file() {
        commands.push("go test ./...".into());
    }
    let dotnet_root = fs::read_dir(root).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            matches!(
                entry.path().extension().and_then(|value| value.to_str()),
                Some("sln" | "csproj")
            )
        })
    });
    if dotnet_root
        || files.keys().any(|path| {
            matches!(
                path.extension().and_then(|v| v.to_str()),
                Some("sln" | "csproj")
            )
        })
    {
        commands.push("dotnet test --nologo".into());
    }
    if root.join("gradlew.bat").is_file() {
        commands.push(".\\gradlew.bat test".into());
    } else if root.join("mvnw.cmd").is_file() {
        commands.push(".\\mvnw.cmd test".into());
    }
    commands.truncate(3);
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, Paths, Processes, Workflows) {
        let root = std::env::temp_dir().join(format!("webjk-workflow-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("note.txt"), "before\n").unwrap();
        let state = root.join("state");
        let paths = Paths::new(root.clone(), &root, state.clone());
        let processes = Processes::new(root.join("output"));
        let workflows = Workflows::new(state.join("workflows"));
        (root, paths, processes, workflows)
    }

    #[tokio::test]
    async fn reviewed_plan_maps_nearest_projects_and_rejects_drift_before_patch() -> Result<()> {
        let (root, paths, processes, workflows) = fixture();
        let rust = root.join("rust");
        let web = root.join("web");
        fs::create_dir_all(rust.join("src"))?;
        fs::create_dir_all(&web)?;
        fs::write(
            rust.join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='0.1.0'\n",
        )?;
        fs::write(rust.join("src/lib.rs"), "pub fn before() {}\n")?;
        let package = r#"{"scripts":{"test":"echo NEVER_EXECUTED","typecheck":"echo check"}}"#;
        fs::write(web.join("package.json"), package)?;
        fs::write(web.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'")?;
        fs::write(web.join("app.js"), "before\n")?;
        let inspected = workflows
            .inspect(
                "owner",
                &paths,
                &json!({"path":root,
            "changed_paths":["rust/src/lib.rs","web/app.js","note.txt"],
            "verification_mode":"reviewed","verification_kinds":["check","test"]}),
            )
            .await?;
        let plan = &inspected["verification_plan"];
        let steps = plan["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(plan["unmapped_targets"].as_array().unwrap().len(), 1);
        assert!(steps.iter().any(|row| row["command"] == "cargo check"
            && row["cwd"].as_str().unwrap().ends_with("\\rust")));
        assert!(steps.iter().any(|row| row["command"] == "pnpm run test"
            && row["cwd"].as_str().unwrap().ends_with("\\web")));
        assert!(!plan.to_string().contains("NEVER_EXECUTED"));
        let id = inspected["workflow_id"].as_str().unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+after\n*** End Patch",
            web.join("app.js").display()
        );
        let mut args = json!({"workflow_id":id,"request_id":"reviewed-drift","patch":patch});
        assert!(
            workflows
                .apply("owner", &paths, &processes, &args)
                .await
                .unwrap_err()
                .to_string()
                .contains("approved_plan_sha256")
        );
        args["approved_plan_sha256"] = plan["plan_sha256"].clone();
        let ready = workflows.status("owner", &paths, id, true, false)?;
        assert_eq!(ready["status"], "ready");
        assert_eq!(ready["verification_plan"], *plan);
        assert!(workflows.status("other", &paths, id, true, true).is_err());
        fs::write(
            web.join("package.json"),
            package.replace("NEVER_EXECUTED", "NEVER_EX3CUTED"),
        )?;
        assert!(
            workflows
                .apply("owner", &paths, &processes, &args)
                .await
                .unwrap_err()
                .to_string()
                .contains("plan changed")
        );
        assert_eq!(fs::read_to_string(web.join("app.js"))?, "before\n");
        assert_eq!(
            workflows.status("owner", &paths, id, false, false)?["status"],
            "ready"
        );
        fs::write(web.join("package.json"), package)?;
        // A newly appearing lock/config input also invalidates the reviewed plan.
        fs::write(web.join(".npmrc"), "ignore-scripts=true\n")?;
        assert!(
            workflows
                .apply("owner", &paths, &processes, &args)
                .await
                .is_err()
        );
        fs::remove_file(web.join(".npmrc"))?;
        args["verify"] = json!(false);
        let applied = workflows.apply("owner", &paths, &processes, &args).await?;
        assert_eq!(applied["verification_skipped"], true);
        assert_eq!(fs::read_to_string(web.join("app.js"))?, "after\n");
        assert_eq!(
            workflows.status("owner", &paths, id, false, false)?["status"],
            "completed"
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn reviewed_plan_does_not_approve_patch_to_command_inputs() -> Result<()> {
        let (root, paths, processes, workflows) = fixture();
        fs::write(
            root.join("package.json"),
            "{\"scripts\":{\"test\":\"echo before\"}}\n",
        )?;
        let inspected=workflows.inspect("",&paths,&json!({"path":root,"changed_paths":["package.json"],"verification_mode":"reviewed"})).await?;
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-{{\"scripts\":{{\"test\":\"echo before\"}}}}\n+{{\"scripts\":{{\"test\":\"echo after\"}}}}\n*** End Patch",
            root.join("package.json").display()
        );
        let mut args = json!({"workflow_id":inspected["workflow_id"],"request_id":"review-input-edit","patch":patch,
            "approved_plan_sha256":inspected["verification_plan"]["plan_sha256"]});
        let error = workflows
            .apply("", &paths, &processes, &args)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot change its command/config/instruction inputs")
        );
        assert!(fs::read_to_string(root.join("package.json"))?.contains("echo before"));
        args["verify"] = json!(false);
        assert_eq!(
            workflows.apply("", &paths, &processes, &args).await?["verification_skipped"],
            true
        );
        assert!(fs::read_to_string(root.join("package.json"))?.contains("echo after"));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workflow_status_observes_live_verification_and_retained_result() -> Result<()> {
        let (root, paths, processes, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "owner",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await?;
        let id = inspected["workflow_id"].as_str().unwrap();
        let (mut record, bytes) = workflows.load_record(id)?;
        record.verification_commands =
            vec!["Start-Sleep -Milliseconds 1200; Write-Output workflow-proof".into()];
        workflows.save(&record, &mut Some(bytes))?;
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+after\n*** End Patch",
            root.join("note.txt").display()
        );
        let args = json!({"workflow_id":id,"request_id":"workflow-live-status","patch":patch});
        let apply = workflows.apply("owner", &paths, &processes, &args);
        let monitor = async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                let row = workflows.status("owner", &paths, id, false, false)?;
                if row["active"] == true && row["phase"] == "verifying" && row["current_step"] == 1
                {
                    assert_eq!(row["status"], "running");
                    assert_eq!(row["patch_applied"], true);
                    assert!(row["undo_id"].is_string());
                    assert!(workflows.status("other", &paths, id, false, false).is_err());
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "{row}");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        };
        let (result, observed) = tokio::join!(apply, monitor);
        observed?;
        let result = result?;
        assert_eq!(result["verification_summary"][0]["passed"], true);
        let restored = Workflows::new(workflows.dir.clone());
        let status = restored.status("owner", &paths, id, true, true)?;
        assert_eq!(status["status"], "completed");
        assert_eq!(status["active"], false);
        assert_eq!(status["completed_steps"], 1);
        assert!(
            status["verification_output_excerpts"][0]["stdout_excerpt"]
                .as_str()
                .unwrap()
                .contains("workflow-proof")
        );
        assert_eq!(
            restored.apply("owner", &paths, &processes, &args).await?["replayed"],
            true
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_expired_workflow_status_does_not_replay_effect() -> Result<()> {
        let (root, paths, processes, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "owner",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await?;
        let id = inspected["workflow_id"].as_str().unwrap();
        let (mut record, bytes) = workflows.load_record(id)?;
        record.created_at = now().saturating_sub(WORKFLOW_TTL_SECONDS + 60);
        let mut progress = Progress::new(1);
        progress.patch_applied = true;
        progress.phase("verifying");
        record.apply = Some(ApplyRecord {
            request_id: "request-pending".into(),
            patch_digest: "fixture".into(),
            status: "pending".into(),
            result: None,
            error: None,
            error_is_warning: None,
            verify: Some(true),
            result_omitted: None,
            progress: Some(progress),
        });
        workflows.save(&record, &mut Some(bytes))?;
        let restarted = Workflows::new(workflows.dir.clone());
        let status = restarted.status("owner", &paths, id, false, false)?;
        assert_eq!(status["status"], "interrupted");
        assert_eq!(status["requires_review"], true);
        assert_eq!(status["expired"], true);
        assert_eq!(status["active"], false);
        assert!(
            restarted
                .apply(
                    "owner",
                    &paths,
                    &processes,
                    &json!({"workflow_id":id,"request_id":"request-pending","patch":"fixture"})
                )
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "before\n");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn workflow_listing_is_owner_scoped_paged_and_detects_drift() -> Result<()> {
        let (root, paths, _, workflows) = fixture();
        let mut owned = Vec::new();
        for owner in ["owner", "other", "owner"] {
            let row = workflows
                .inspect(
                    owner,
                    &paths,
                    &json!({"path":root,"changed_paths":["note.txt"]}),
                )
                .await?;
            if owner == "owner" {
                owned.push(row["workflow_id"].as_str().unwrap().to_string());
            }
        }
        let mut cursor = 0;
        let mut digest = None::<String>;
        let mut found = Vec::new();
        loop {
            let mut args = json!({"path":root,"max_entries":1,"cursor":cursor});
            if let Some(digest) = &digest {
                args["expected_listing_sha256"] = json!(digest);
            }
            let page = workflows.list("owner", &paths, &args)?;
            digest = Some(page["listing_sha256"].as_str().unwrap().to_string());
            for row in page["workflows"].as_array().unwrap() {
                assert_eq!(row["status"], "ready");
                found.push(row["workflow_id"].as_str().unwrap().to_string());
            }
            let Some(next) = page["next_cursor"].as_u64() else {
                break;
            };
            cursor = next;
        }
        owned.sort();
        found.sort();
        assert_eq!(owned, found);
        let first = workflows.list("owner", &paths, &json!({"path":root,"max_entries":1}))?;
        workflows
            .inspect(
                "owner",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await?;
        assert!(workflows.list("owner",&paths,&json!({"path":root,"cursor":first["next_cursor"],"expected_listing_sha256":first["listing_sha256"]})).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn reviewed_inspection_does_not_read_denied_instruction_content() -> Result<()> {
        let (root, _, _, workflows) = fixture();
        let private = root.join("AGENTS.md");
        fs::write(&private, "private instruction")?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("restricted-state"),
            vec![
                crate::config::PathRule {
                    path: root.clone(),
                    read: true,
                    write: true,
                },
                crate::config::PathRule {
                    path: private,
                    read: false,
                    write: false,
                },
            ],
        );
        let err = workflows
            .inspect(
                "owner",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"],"verification_mode":"reviewed"}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::tool_error::kind(&err),
            Some(crate::tool_error::ToolErrorKind::InvalidInput)
        );
        assert!(!err.to_string().contains("private instruction"));
        assert!(paths.open_workspace(root.to_str().unwrap(), None).is_err());
        assert!(
            paths
                .project_instructions(&[root.to_string_lossy().into_owned()], None)
                .is_err()
        );
        assert_eq!(fs::read_dir(&workflows.dir)?.count(), 0);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn missing_workflow_is_a_request_error_but_unreadable_or_corrupt_state_is_not() {
        let (root, _, _, workflows) = fixture();
        let id = "workflow-missing";
        let missing = workflows.load(id).err().unwrap();
        assert_eq!(
            crate::tool_error::kind(&missing),
            Some(crate::tool_error::ToolErrorKind::NotFound)
        );

        let path = workflows.file(id).unwrap();
        fs::create_dir(&path).unwrap();
        let unreadable = workflows.load(id).err().unwrap();
        assert!(
            unreadable
                .to_string()
                .contains("could not read workflow inspection")
        );
        assert!(!crate::tool_error::expected_user_message(&format!(
            "{unreadable:#}"
        )));
        fs::remove_dir(&path).unwrap();

        fs::write(&path, "invalid JSON").unwrap();
        let corrupt = workflows.load(id).err().unwrap();
        assert!(
            corrupt
                .to_string()
                .contains("could not parse workflow inspection")
        );
        assert!(!crate::tool_error::expected_user_message(&format!(
            "{corrupt:#}"
        )));
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn expired_workflow_cleanup_never_removes_pending_or_unrecognized_files() {
        let (root, paths, _, workflows) = fixture();
        let mut files = Vec::new();
        for pending in [false, true] {
            let inspected = workflows
                .inspect(
                    "",
                    &paths,
                    &json!({"path":root,"changed_paths":["note.txt"]}),
                )
                .await
                .unwrap();
            let id = inspected["workflow_id"].as_str().unwrap();
            let (mut record, bytes) = workflows.load_record(id).unwrap();
            record.created_at = now().saturating_sub(WORKFLOW_TTL_SECONDS + 60);
            if pending {
                record.apply = Some(ApplyRecord {
                    request_id: "pending-test".into(),
                    patch_digest: "fixture".into(),
                    status: "pending".into(),
                    result: None,
                    error: None,
                    error_is_warning: None,
                    verify: Some(true),
                    result_omitted: None,
                    progress: None,
                });
            }
            workflows.save(&record, &mut Some(bytes)).unwrap();
            let path = workflows.file(id).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(
                    std::time::SystemTime::now()
                        - std::time::Duration::from_secs(WORKFLOW_TTL_SECONDS + 60),
                )
                .unwrap();
            files.push(path);
        }
        let unrelated = workflows.dir.join("notes.json");
        fs::write(&unrelated, b"unrelated").unwrap();
        workflows.capacity(0, false).unwrap();
        assert!(!files[0].exists());
        assert!(files[1].exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated");
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn workflow_rejects_changed_verification_option_and_plan_hash() {
        let (root, paths, processes, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await
            .unwrap();
        let id = inspected["workflow_id"].as_str().unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+after\n*** End Patch",
            root.join("note.txt").display()
        );
        let record = workflows.load(id).unwrap();
        fs::write(root.join("note.txt"), "extra\nbefore\n").unwrap();
        assert!(
            paths
                .apply_patch_expected(
                    "",
                    &patch,
                    Some(&record.instruction_digest),
                    Some((&record.root, &record.files))
                )
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "extra\nbefore\n"
        );
        fs::write(root.join("note.txt"), "before\n").unwrap();
        let mut args =
            json!({"workflow_id":id,"request_id":"request-verify","patch":patch,"verify":false});
        workflows
            .apply("", &paths, &processes, &args)
            .await
            .unwrap();
        args["verify"] = json!(true);
        assert!(
            workflows
                .apply("", &paths, &processes, &args)
                .await
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "after\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn workflow_write_checks_previous_bytes_and_no_undo_is_not_rollback() {
        let (root, paths, _, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await
            .unwrap();
        let id = inspected["workflow_id"].as_str().unwrap();
        let (mut record, bytes) = workflows.load_record(id).unwrap();
        let mut durable = Some(bytes);
        record.apply = Some(ApplyRecord {
            request_id: "request-test".into(),
            patch_digest: "x".into(),
            status: "pending".into(),
            result: None,
            error: None,
            error_is_warning: None,
            verify: Some(true),
            result_omitted: None,
            progress: None,
        });
        workflows.save(&record, &mut durable).unwrap();
        let err = workflows
            .rollback_failure(&paths, &mut record, &mut durable, None, vec![], "failure")
            .unwrap_err();
        assert!(err.to_string().contains("NOT rolled back"));
        let path = workflows.file(id).unwrap();
        fs::write(&path, b"external").unwrap();
        assert!(workflows.save(&record, &mut durable).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"external");
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn inspect_apply_replays_and_blocks_drift() {
        let (root, paths, processes, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "",
                &paths,
                &json!({
                    "path":root, "changed_paths":["note.txt"], "read_paths":["note.txt"]
                }),
            )
            .await
            .unwrap();
        let id = inspected["workflow_id"].as_str().unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+after\n*** End Patch",
            root.join("note.txt").display()
        );
        let args =
            json!({"workflow_id":id,"request_id":"request-123","patch":patch,"verify":false});
        let applied = workflows
            .apply("", &paths, &processes, &args)
            .await
            .unwrap();
        assert_eq!(applied["status"], "completed");
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "after\n"
        );
        let replay = workflows
            .apply("", &paths, &processes, &args)
            .await
            .unwrap();
        assert_eq!(replay["replayed"], true);

        let second = workflows
            .inspect(
                "",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await
            .unwrap();
        fs::write(root.join("note.txt"), "external\n").unwrap();
        let drift_args = json!({"workflow_id":second["workflow_id"],"request_id":"request-456","patch":format!("*** Begin Patch\n*** Update File: {}\n@@\n-after\n+later\n*** End Patch", root.join("note.txt").display()),"verify":false});
        assert!(
            workflows
                .apply("", &paths, &processes, &drift_args)
                .await
                .is_err()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn canonical_workflow_scope_rejects_undeclared_file_with_same_content() {
        let (root, paths, processes, workflows) = fixture();
        fs::write(root.join("other.txt"), "before\n").unwrap();
        let inspected = workflows
            .inspect(
                "",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await
            .unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+bad\n*** End Patch",
            root.join("other.txt").display()
        );
        let result = workflows.apply("", &paths, &processes,
            &json!({"workflow_id":inspected["workflow_id"],"request_id":"request-undeclared","patch":patch,"verify":false})).await;
        assert!(result.unwrap_err().to_string().contains("not declared"));
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "before\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("other.txt")).unwrap(),
            "before\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn workflow_handle_and_replay_are_bound_to_grant() {
        let (root, paths, processes, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "grant-a",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await
            .unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+after\n*** End Patch",
            root.join("note.txt").display()
        );
        let args = json!({"workflow_id":inspected["workflow_id"],"request_id":"owner-test","patch":patch,"verify":false});
        assert!(
            workflows
                .apply("grant-b", &paths, &processes, &args)
                .await
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "before\n"
        );
        assert!(
            workflows
                .apply("grant-a", &paths, &processes, &args)
                .await
                .is_ok()
        );
        assert!(
            workflows
                .apply("grant-b", &paths, &processes, &args)
                .await
                .is_err()
        );
        assert_eq!(
            workflows
                .apply("grant-a", &paths, &processes, &args)
                .await
                .unwrap()["replayed"],
            true
        );
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn inspect_rejects_parent_escape() {
        let (root, paths, _, workflows) = fixture();
        let result = workflows
            .inspect(
                "",
                &paths,
                &json!({"path":root,"changed_paths":["..\\outside.txt"]}),
            )
            .await;
        assert!(result.is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn failed_verification_rolls_back_the_patch() {
        let (root, paths, processes, workflows) = fixture();
        let inspected = workflows
            .inspect(
                "",
                &paths,
                &json!({"path":root,"changed_paths":["note.txt"]}),
            )
            .await
            .unwrap();
        let id = inspected["workflow_id"].as_str().unwrap();
        let (mut stored, bytes) = workflows.load_record(id).unwrap();
        stored.verification_commands = vec!["exit 7".into()];
        workflows.save(&stored, &mut Some(bytes)).unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Update File: {}\n@@\n-before\n+bad\n*** End Patch",
            root.join("note.txt").display()
        );
        let result = workflows
            .apply(
                "",
                &paths,
                &processes,
                &json!({
                    "workflow_id":id,"request_id":"request-rollback","patch":patch,"verify":true
                }),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(root.join("note.txt")).unwrap(),
            "before\n"
        );
        let _ = fs::remove_dir_all(root);
    }
}
