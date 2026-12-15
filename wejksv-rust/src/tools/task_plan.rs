//! Durable, owner-scoped manual task plans. Never executes a step.
use super::{Paths, path_within};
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
    collections::HashSet,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const LIMIT: usize = 4 * 1024 * 1024;
const MAX_PLANS: usize = 128;
const MAX_OWNER_PLANS: usize = 24;
const MAX_STEPS: usize = 32;
const MAX_CHECKPOINTS: usize = 12;

#[derive(Clone, Serialize, Deserialize)]
struct Step {
    title: String,
    state: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Checkpoint {
    revision: u64,
    at: u64,
    note: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Plan {
    id: String,
    owner: String,
    request_id: String,
    creation_hash: String,
    root: PathBuf,
    title: String,
    steps: Vec<Step>,
    revision: u64,
    created_at: u64,
    updated_at: u64,
    instruction_digest: String,
    checkpoints: Vec<Checkpoint>,
}
fn bounded(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.contains('\0')
}
fn valid_state(state: &str) -> bool {
    matches!(
        state,
        "pending" | "running" | "done" | "blocked" | "skipped"
    )
}
fn valid(p: &Plan) -> bool {
    p.id.len() == 32
        && p.id.bytes().all(|b| b.is_ascii_hexdigit())
        && p.root.is_absolute()
        && p.root.to_str().is_some_and(|s| s.len() <= 4096)
        && p.owner.len() <= 128
        && bounded(&p.request_id, 128)
        && p.creation_hash.len() == 64
        && p.revision > 0
        && bounded(&p.title, 160)
        && !p.steps.is_empty()
        && p.steps.len() <= MAX_STEPS
        && p.steps
            .iter()
            .all(|s| bounded(&s.title, 240) && valid_state(&s.state))
        && p.steps.iter().filter(|s| s.state == "running").count() <= 1
        && p.checkpoints.len() <= MAX_CHECKPOINTS
        && p.checkpoints
            .iter()
            .all(|c| c.revision <= p.revision && bounded(&c.note, 1000))
}
fn invalid(message: &str) -> anyhow::Error {
    user(ToolErrorKind::InvalidInput, message)
}
fn text<'a>(a: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    a.get(key)
        .and_then(Value::as_str)
        .filter(|s| bounded(s, max))
        .ok_or_else(|| {
            invalid(&format!(
                "{key} must be nonempty text of at most {max} characters"
            ))
        })
}
fn id(a: &Value) -> Result<&str> {
    text(a, "plan_id", 32)
}
fn finished(p: &Plan) -> bool {
    p.steps
        .iter()
        .all(|s| matches!(s.state.as_str(), "done" | "skipped"))
}
impl Plan {
    fn summary(&self) -> Value {
        json!({"plan_id":self.id,"path":self.root,"title":self.title,"revision":self.revision,
            "created_at":self.created_at,"updated_at":self.updated_at,"steps_total":self.steps.len(),
            "steps_done":self.steps.iter().filter(|s|matches!(s.state.as_str(),"done"|"skipped")).count(),
            "complete":finished(self)})
    }
    fn row(&self, paths: &Paths) -> Result<Value> {
        paths.require_read(&self.root)?;
        let context = paths.instruction_context(std::slice::from_ref(&self.root))?;
        let mut v = self.summary();
        v["steps"] = json!(self.steps);
        v["checkpoints"] = json!(self.checkpoints);
        v["instruction_digest"] = json!(self.instruction_digest);
        v["instructions_changed"] =
            json!(context["digest"].as_str().unwrap_or("") != self.instruction_digest);
        v["execution_automatic"] = json!(false);
        Ok(v)
    }
}
pub(crate) struct Plans {
    path: PathBuf,
    store: JsonStore,
    rows: Mutex<Vec<Plan>>,
}
impl Plans {
    pub fn load(path: PathBuf) -> Self {
        let (store, loaded) = JsonStore::load::<Vec<Plan>>(path.clone(), LIMIT);
        let rows = loaded.unwrap_or_default();
        let mut ids = HashSet::new();
        let mut requests = HashSet::new();
        if rows.len() > MAX_PLANS
            || rows.iter().any(|p| {
                !valid(p) || !ids.insert(&p.id) || !requests.insert((&p.owner, &p.request_id))
            })
        {
            store.invalidate();
        }
        Self {
            path,
            store,
            rows: Mutex::new(rows),
        }
    }
    pub fn available(&self) -> bool {
        self.store.available()
    }
    fn persist(&self, rows: &[Plan]) -> Result<()> {
        if crate::storage::bounded_json(rows, LIMIT)?.is_none() {
            return Err(invalid(
                "task plan storage capacity exceeded; delete a completed plan",
            ));
        }
        self.store.save(rows)
    }
    pub fn require_not_reserved(&self, path: &Path, subtree: bool) -> Result<()> {
        let reserved = Paths::policy_path(&self.path);
        let candidate = Paths::policy_path(path);
        if path_within(&candidate, &reserved) || (subtree && path_within(&reserved, &candidate)) {
            return Err(invalid("task plan storage is reserved"));
        }
        Ok(())
    }
    pub fn call(&self, paths: &Paths, owner: &str, a: &Value) -> Result<Value> {
        let action = text(a, "action", 16)?;
        let mut rows = self.rows.lock();
        self.store.verify()?;
        match action {
            "create" => {
                let root = paths
                    .resolve(Some(text(a, "path", 4096)?))?
                    .canonicalize()?;
                paths.require_read(&root)?;
                if !root.is_dir() || root.to_str().is_none_or(|s| s.len() > 4096) {
                    return Err(invalid("task plan path must be a directory"));
                }
                let title = text(a, "title", 160)?.to_owned();
                let request_id = text(a, "request_id", 128)?.to_owned();
                let steps = a["steps"]
                    .as_array()
                    .filter(|s| !s.is_empty() && s.len() <= MAX_STEPS)
                    .context("steps must contain 1..32 titles")?
                    .iter()
                    .map(|s| {
                        s.as_str()
                            .filter(|s| bounded(s, 240))
                            .map(|title| Step {
                                title: title.to_owned(),
                                state: "pending".into(),
                            })
                            .context("invalid step title")
                    })
                    .collect::<Result<Vec<_>>>()?;
                let creation_hash = sha256(&serde_json::to_vec(&json!([root, title, steps]))?);
                if let Some(plan) = rows
                    .iter()
                    .find(|p| p.owner == owner && p.request_id == request_id)
                {
                    if plan.creation_hash != creation_hash {
                        return Err(invalid("request_id already used for a different plan"));
                    }
                    let mut row = plan.row(paths)?;
                    row["replayed"] = json!(true);
                    return Ok(row);
                }
                if rows.len() >= MAX_PLANS
                    || rows.iter().filter(|p| p.owner == owner).count() >= MAX_OWNER_PLANS
                {
                    return Err(invalid(
                        "task plan capacity reached; delete a completed plan explicitly",
                    ));
                }
                let digest = paths.instruction_context(std::slice::from_ref(&root))?["digest"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                let p = Plan {
                    id: Uuid::new_v4().simple().to_string(),
                    owner: owner.to_owned(),
                    request_id,
                    creation_hash,
                    root,
                    title,
                    steps,
                    revision: 1,
                    created_at: now(),
                    updated_at: now(),
                    instruction_digest: digest,
                    checkpoints: Vec::new(),
                };
                let response = p.row(paths)?;
                let mut next = rows.clone();
                next.push(p);
                self.persist(&next)?;
                *rows = next;
                Ok(response)
            }
            "list" => {
                let filter = a
                    .get("path")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        v.as_str()
                            .context("path must be text")
                            .and_then(|v| paths.resolve(Some(v)))
                            .and_then(|p| Ok(p.canonicalize()?))
                    })
                    .transpose()?;
                if let Some(root) = &filter {
                    paths.require_read(root)?;
                }
                let mut list = rows
                    .iter()
                    .filter(|p| {
                        p.owner == owner
                            && filter.as_ref().is_none_or(|r| &p.root == r)
                            && paths.require_read(&p.root).is_ok()
                    })
                    .collect::<Vec<_>>();
                list.sort_by(|a, b| {
                    b.updated_at
                        .cmp(&a.updated_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
                let items = list.iter().map(|p| p.summary()).collect::<Vec<_>>();
                Ok(json!({"plans":items,"total":items.len(),"execution_automatic":false}))
            }
            "get" | "update" | "checkpoint" | "delete" => {
                let id = id(a)?;
                let index = rows
                    .iter()
                    .position(|p| p.id == id && p.owner == owner)
                    .ok_or_else(|| user(ToolErrorKind::NotFound, "unknown task plan"))?;
                let plan = &rows[index];
                paths.require_read(&plan.root)?;
                if action == "get" {
                    return plan.row(paths);
                }
                if a["expected_revision"].as_u64() != Some(plan.revision) {
                    return Err(invalid(
                        "task plan revision changed; get the latest plan before retrying",
                    ));
                }
                let mut next = rows.clone();
                if action == "delete" {
                    if !finished(plan) || a["confirm"].as_bool() != Some(true) {
                        return Err(invalid(
                            "only a completed plan may be deleted with confirm=true",
                        ));
                    }
                    next.remove(index);
                    self.persist(&next)?;
                    *rows = next;
                    return Ok(json!({"plan_id":id,"deleted":true}));
                }
                let plan = &mut next[index];
                if action == "update" {
                    let step = a["step_index"]
                        .as_u64()
                        .filter(|n| *n < plan.steps.len() as u64)
                        .context("invalid zero-based step_index")?
                        as usize;
                    let state = text(a, "step_state", 16)?;
                    if !valid_state(state) {
                        return Err(invalid("invalid step_state"));
                    }
                    if state == "running"
                        && plan
                            .steps
                            .iter()
                            .enumerate()
                            .any(|(i, s)| i != step && s.state == "running")
                    {
                        return Err(invalid("finish or block the current running step first"));
                    }
                    plan.steps[step].state = state.to_owned();
                }
                plan.revision = plan.revision.checked_add(1).context("revision overflow")?;
                plan.updated_at = now();
                if action == "checkpoint" || a.get("note").is_some_and(|v| !v.is_null()) {
                    let note = text(a, "note", 1000)?.to_owned();
                    if plan.checkpoints.len() == MAX_CHECKPOINTS {
                        plan.checkpoints.remove(0);
                    }
                    plan.checkpoints.push(Checkpoint {
                        revision: plan.revision,
                        at: now(),
                        note,
                    });
                }
                let result = plan.row(paths)?;
                self.persist(&next)?;
                *rows = next;
                Ok(result)
            }
            _ => bail!("unknown task plan action"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_plan_revision_owner_replay_and_completion() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-plan-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("project"))?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let store = root.join("state/task-plans.json");
        let plans = Plans::load(store.clone());
        let args = json!({"action":"create","path":root.join("project"),"title":"verify","request_id":"one","steps":["build","test"]});
        let first = plans.call(&paths, "owner", &args)?;
        let id = first["plan_id"].as_str().unwrap();
        assert_eq!(plans.call(&paths, "owner", &args)?["replayed"], true);
        assert!(
            plans
                .call(&paths, "other", &json!({"action":"get","plan_id":id}))
                .is_err()
        );
        let second=plans.call(&paths,"owner",&json!({"action":"update","plan_id":id,"expected_revision":1,"step_index":0,"step_state":"running","note":"start"}))?;
        assert_eq!(second["revision"], 2);
        assert!(plans.call(&paths,"owner",&json!({"action":"update","plan_id":id,"expected_revision":1,"step_index":0,"step_state":"done"})).is_err());
        drop(plans);
        let plans = Plans::load(store);
        let current = plans.call(&paths, "owner", &json!({"action":"get","plan_id":id}))?;
        assert_eq!(current["checkpoints"][0]["note"], "start");
        assert_eq!(current["steps"][0]["state"], "running");
        let done=plans.call(&paths,"owner",&json!({"action":"update","plan_id":id,"expected_revision":2,"step_index":0,"step_state":"done"}))?;
        assert_eq!(done["revision"], 3);
        let done=plans.call(&paths,"owner",&json!({"action":"update","plan_id":id,"expected_revision":3,"step_index":1,"step_state":"done"}))?;
        assert_eq!(done["complete"], true);
        assert_eq!(
            plans.call(
                &paths,
                "owner",
                &json!({"action":"delete","plan_id":id,"expected_revision":4,"confirm":true})
            )?["deleted"],
            true
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
