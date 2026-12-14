use crate::{
    patch,
    state::now,
    storage::{atomic_write, read_bounded, sha256},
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

#[derive(Clone, Serialize, Deserialize)]
struct ApplyRecord {
    request_id: String,
    patch_digest: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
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
    apply: Option<ApplyRecord>,
}

pub struct Workflows {
    dir: PathBuf,
    lock: tokio::sync::Mutex<()>,
}

impl Workflows {
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        Self {
            dir,
            lock: tokio::sync::Mutex::new(()),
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

    fn save(&self, inspection: &Inspection) -> Result<()> {
        atomic_write(
            &self.file(&inspection.workflow_id)?,
            &serde_json::to_vec_pretty(inspection)?,
        )
    }

    fn load(&self, id: &str) -> Result<Inspection> {
        let payload = fs::read(self.file(id)?).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::NotFound,
                    "unknown workflow_id",
                )
            } else {
                anyhow::Error::new(error).context("could not read workflow inspection")
            }
        })?;
        let value: Inspection =
            serde_json::from_slice(&payload).context("could not parse workflow inspection")?;
        if now().saturating_sub(value.created_at) > WORKFLOW_TTL_SECONDS {
            bail!("workflow inspection expired; inspect again")
        }
        Ok(value)
    }

    pub async fn inspect(&self, owner: &str, paths: &Paths, args: &Value) -> Result<Value> {
        let _guard = self.lock.lock().await;
        let root = paths.resolve(args.get("path").and_then(Value::as_str));
        paths.require_read(&root)?;
        if !root.is_dir() {
            bail!("workflow path must be an existing directory")
        }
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
        let commands = verification_commands(&root, &files);
        let workflow_id = uuid::Uuid::new_v4().simple().to_string();
        let inspection = Inspection {
            workflow_id: workflow_id.clone(),
            owner: owner.to_owned(),
            created_at: now(),
            root: root.clone(),
            instruction_digest: instruction_digest.clone(),
            files,
            verification_commands: commands.clone(),
            apply: None,
        };
        self.save(&inspection)?;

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
        Ok(json!({
            "status":"READY", "workflow_id":workflow_id, "root":root,
            "instruction_digest":instruction_digest,
            "target_hashes":inspection.files,
            "verification_commands":commands, "evidence":evidence,
            "expires_in_seconds":WORKFLOW_TTL_SECONDS
        }))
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
        let mut inspection = self.load(workflow_id)?;
        if inspection.owner != owner {
            bail!("unknown workflow_id");
        }
        if let Some(record) = &inspection.apply {
            if record.request_id != request_id || record.patch_digest != patch_digest {
                bail!("workflow was already applied with a different request")
            }
            return match record.status.as_str() {
                "completed" => {
                    let mut result = record.result.clone().unwrap_or_else(|| json!({}));
                    result
                        .as_object_mut()
                        .unwrap()
                        .insert("replayed".into(), json!(true));
                    Ok(result)
                }
                "failed" => bail!(
                    "replayed failed workflow: {}",
                    record.error.as_deref().unwrap_or("unknown error")
                ),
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

        inspection.apply = Some(ApplyRecord {
            request_id: request_id.into(),
            patch_digest,
            status: "pending".into(),
            result: None,
            error: None,
        });
        self.save(&inspection)?;
        let applied = paths.apply_patch(patch_text, Some(&inspection.instruction_digest));
        let mut result = match applied {
            Ok(value) => value,
            Err(error) => return self.fail(&mut inspection, format!("{error:#}")),
        };
        let undo_id = result["undo_id"].as_str().map(str::to_string);
        let verify = args.get("verify").and_then(Value::as_bool).unwrap_or(true);
        let mut verification = Vec::new();
        if verify {
            for command in &inspection.verification_commands {
                let output = processes.run(command, &inspection.root, 300, 100_000).await;
                match output {
                    Ok(value)
                        if value["return_code"].as_i64() == Some(0)
                            && value["timed_out"] != true =>
                    {
                        verification.push(value)
                    }
                    Ok(value) => {
                        verification.push(value);
                        return self.rollback_failure(
                            paths,
                            &mut inspection,
                            undo_id.as_deref(),
                            verification,
                            "verification command failed",
                        );
                    }
                    Err(error) => {
                        return self.rollback_failure(
                            paths,
                            &mut inspection,
                            undo_id.as_deref(),
                            verification,
                            &format!("verification could not run: {error:#}"),
                        );
                    }
                }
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
        record.result = Some(result.clone());
        self.save(&inspection)?;
        Ok(result)
    }

    fn fail(&self, inspection: &mut Inspection, message: String) -> Result<Value> {
        let record = inspection.apply.as_mut().unwrap();
        record.status = "failed".into();
        record.error = Some(message.clone());
        self.save(inspection)?;
        bail!(message)
    }

    fn rollback_failure(
        &self,
        paths: &Paths,
        inspection: &mut Inspection,
        undo_id: Option<&str>,
        verification: Vec<Value>,
        reason: &str,
    ) -> Result<Value> {
        let rollback = undo_id
            .map(|id| paths.undo_edit(Some(id), Some(&inspection.instruction_digest)))
            .transpose();
        let message = match rollback {
            Ok(_) => format!("{reason}; applied changes were rolled back"),
            Err(error) => format!("{reason}; CRITICAL: rollback failed: {error:#}"),
        };
        let record = inspection.apply.as_mut().unwrap();
        record.status = "failed".into();
        record.error = Some(message.clone());
        record.result = Some(
            json!({"status":"verification_failed","verification":verification,"error":message}),
        );
        self.save(inspection)?;
        bail!(message)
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
    if !path.exists() {
        return Ok(None);
    }
    if !path.is_file() {
        bail!("workflow target must be a file: {}", path.display())
    }
    Ok(Some(sha256(&read_bounded(path, MAX_TEXT_BYTES)?)))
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
        let mut stored = workflows.load(id).unwrap();
        stored.verification_commands = vec!["exit 7".into()];
        workflows.save(&stored).unwrap();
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
