//! Opt-in reviewed verification. Discover only ancestors of declared
//! targets, not every project in a monorepo. No caller-supplied shell scripts.
use crate::{
    storage::sha256,
    tools::{Paths, project_analysis},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const MAX_DIRS: usize = 128;
const MAX_DIRECTORY_ENTRIES: usize = 20_000;
const MAX_INPUTS: usize = 256;
const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STEPS: usize = 8;
const MARKERS: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".cargo/config",
    ".cargo/config.toml",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    "pnpm-workspace.yaml",
    "pyproject.toml",
    "pytest.ini",
    "setup.cfg",
    "setup.py",
    "tox.ini",
    "requirements.txt",
    "uv.lock",
    "poetry.lock",
    "go.mod",
    "go.sum",
    "go.work",
    "go.work.sum",
    "pom.xml",
    "mvnw.cmd",
    "gradlew.bat",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "gradle.properties",
    "global.json",
    "NuGet.Config",
    "Directory.Build.props",
    "Directory.Build.targets",
    "Directory.Packages.props",
    "tsconfig.json",
    "Makefile",
    "CMakeLists.txt",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Step {
    pub cwd: PathBuf,
    pub command: String,
    pub kind: String,
    pub source: PathBuf,
    pub targets: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Plan {
    pub version: u32,
    pub kinds: Vec<String>,
    pub timeout_seconds: u64,
    pub steps: Vec<Step>,
    pub inputs: BTreeMap<PathBuf, String>,
    pub unmapped_targets: Vec<PathBuf>,
    pub instruction_digest: String,
}

fn invalid(message: impl Into<String>) -> anyhow::Error {
    crate::tool_error::user(crate::tool_error::ToolErrorKind::InvalidInput, message)
}

fn is_dotnet(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "sln" | "slnx" | "csproj" | "fsproj"
        )
    })
}

pub(super) fn is_control_input(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    is_dotnet(path)
        || name.eq_ignore_ascii_case("AGENTS.md")
        || MARKERS.iter().any(|marker| {
            marker
                .rsplit('/')
                .next()
                .is_some_and(|base| base.eq_ignore_ascii_case(name))
        })
}

impl Plan {
    pub fn options(args: &Value) -> Result<(Vec<String>, u64)> {
        let mut kinds = match args.get("verification_kinds") {
            None => vec!["test".to_string()],
            Some(value) => value
                .as_array()
                .ok_or_else(|| invalid("verification_kinds must be an array"))?
                .iter()
                .map(|v| {
                    v.as_str()
                        .filter(|v| matches!(*v, "test" | "check" | "lint" | "build"))
                        .map(str::to_string)
                        .ok_or_else(|| {
                            invalid("verification_kinds must contain test, check, lint or build")
                        })
                })
                .collect::<Result<Vec<_>>>()?,
        };
        if kinds.is_empty() || kinds.len() > 4 {
            return Err(invalid("verification_kinds must contain one to four kinds"));
        }
        kinds.sort();
        kinds.dedup();
        let timeout = match args.get("verification_timeout_seconds") {
            None => 120,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=300).contains(n))
                .ok_or_else(|| invalid("verification_timeout_seconds must be 1-300"))?,
        };
        Ok((kinds, timeout))
    }

    pub fn build(
        paths: &Paths,
        root: &Path,
        targets: &BTreeMap<PathBuf, Option<String>>,
        kinds: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<(Self, Value)> {
        let root = root.canonicalize()?;
        paths.require_read(&root)?;
        let mut dirs = BTreeSet::new();
        for target in targets.keys() {
            let mut current = target
                .parent()
                .context("verification target has no parent")?;
            loop {
                if !current.starts_with(&root) {
                    return Err(invalid("verification target escapes project root"));
                }
                if current.is_dir() {
                    dirs.insert(current.to_path_buf());
                }
                if current == root {
                    break;
                }
                current = current
                    .parent()
                    .context("verification target ancestor missing")?;
            }
        }
        if dirs.len() > MAX_DIRS {
            return Err(invalid(
                "reviewed verification has too many target ancestors; narrow the workflow",
            ));
        }
        let mut input_paths = BTreeSet::new();
        let mut visited = 0usize;
        for dir in &dirs {
            paths.require_read(dir)?;
            if dir.canonicalize()? != *dir {
                return Err(invalid("verification directory changed identity"));
            }
            for marker in MARKERS {
                let path = dir.join(marker);
                match fs::symlink_metadata(&path) {
                    Ok(_) => {
                        input_paths.insert(path);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            for entry in fs::read_dir(dir)? {
                visited += 1;
                if visited > MAX_DIRECTORY_ENTRIES {
                    return Err(invalid(
                        "reviewed verification directory scan exceeds limit; narrow the workflow",
                    ));
                }
                let path = entry?.path();
                if is_dotnet(&path) {
                    input_paths.insert(path);
                }
            }
        }
        if input_paths.len() > MAX_INPUTS {
            return Err(invalid("reviewed verification manifest limit exceeded"));
        }
        let mut bytes = 0usize;
        let mut inputs = BTreeMap::new();
        let mut manifests = Vec::new();
        let mut packages = BTreeMap::<PathBuf, Vec<u8>>::new();
        let mut package_bytes = 0usize;
        for path in input_paths {
            let relative = path
                .strip_prefix(&root)
                .context("verification input escaped root")?;
            let limit = MAX_FILE_BYTES.min(MAX_INPUT_BYTES.saturating_sub(bytes));
            if limit == 0 {
                return Err(invalid("reviewed verification input byte budget exceeded"));
            }
            let payload = project_analysis::read_source(paths, &root, &path, limit)?;
            bytes += payload.len();
            let relative = relative
                .to_str()
                .context("verification input path must be Unicode")?
                .replace('\\', "/");
            inputs.insert(path, sha256(&payload));
            if Path::new(&relative)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("package.json"))
            {
                if payload.len() > 256 * 1024
                    || package_bytes.saturating_add(payload.len()) > 2 * 1024 * 1024
                {
                    return Err(invalid(
                        "reviewed verification package manifest budget exceeded",
                    ));
                }
                package_bytes += payload.len();
                packages.insert(PathBuf::from(&relative), payload);
            }
            manifests.push(relative);
        }
        // Parse the same captured bytes that supplied the approval hash, not
        // a second read which could observe a different package script.
        let (candidates, errors) =
            project_analysis::detect_commands_with(&manifests, |path, limit| {
                let payload = packages
                    .remove(path)
                    .context("captured package manifest missing")?;
                if payload.len() > limit {
                    return Err(invalid("captured package manifest exceeds command budget"));
                }
                Ok(payload)
            });
        if errors > 0 {
            return Err(invalid(
                "could not completely inspect verification command sources",
            ));
        }
        let mut by_dir = BTreeMap::<PathBuf, Vec<Value>>::new();
        for row in candidates {
            let cwd = paths.scoped_path(&root, row["cwd"].as_str().context("candidate cwd")?)?;
            paths.require_read(&cwd)?;
            by_dir.entry(cwd).or_default().push(row);
        }
        let mut selected = BTreeMap::<(PathBuf, String, String), Step>::new();
        let mut unmapped_targets = Vec::new();
        for target in targets.keys() {
            let nearest = target
                .parent()
                .into_iter()
                .flat_map(Path::ancestors)
                .find_map(|dir| by_dir.get(dir));
            let mut matched = false;
            for row in nearest.into_iter().flatten() {
                let kind = row["kind"].as_str().context("candidate kind")?;
                if !kinds.iter().any(|v| v == kind) {
                    continue;
                }
                let cwd =
                    paths.scoped_path(&root, row["cwd"].as_str().context("candidate cwd")?)?;
                let command = row["command"]
                    .as_str()
                    .context("candidate command")?
                    .to_string();
                let source = paths
                    .scoped_path(&root, row["source"].as_str().context("candidate source")?)?;
                let key = (cwd.clone(), kind.to_string(), command.clone());
                selected
                    .entry(key)
                    .or_insert_with(|| Step {
                        cwd,
                        command,
                        kind: kind.to_string(),
                        source,
                        targets: Vec::new(),
                    })
                    .targets
                    .push(target.clone());
                matched = true;
            }
            if !matched {
                unmapped_targets.push(target.clone());
            }
        }
        if selected.len() > MAX_STEPS {
            return Err(invalid(
                "reviewed verification exceeds eight steps; narrow targets or kinds",
            ));
        }
        let mut steps = selected.into_values().collect::<Vec<_>>();
        // Checks precede expensive builds/tests. Stable order within kind.
        steps.sort_by(|a, b| {
            let rank = |kind: &str| match kind {
                "check" => 0,
                "lint" => 1,
                "test" => 2,
                _ => 3,
            };
            rank(&a.kind)
                .cmp(&rank(&b.kind))
                .then_with(|| a.cwd.cmp(&b.cwd))
                .then_with(|| a.command.cmp(&b.command))
        });
        let mut refs = steps
            .iter()
            .map(|s| s.cwd.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        refs.push(root.to_string_lossy().into_owned());
        refs.sort();
        refs.dedup();
        let instructions = paths.project_instructions(&refs, None)?;
        if instructions["truncated"] == true {
            return Err(invalid(
                "verification instructions are truncated; narrow the workflow",
            ));
        }
        for item in instructions["files"].as_array().into_iter().flatten() {
            paths.require_read(Path::new(
                item["path"].as_str().context("instruction path")?,
            ))?;
        }
        let instruction_digest = instructions["digest"]
            .as_str()
            .context("verification instructions digest")?
            .to_string();
        Ok((
            Self {
                version: 1,
                kinds,
                timeout_seconds,
                steps,
                inputs,
                unmapped_targets,
                instruction_digest,
            },
            instructions,
        ))
    }

    pub fn digest(&self) -> Result<String> {
        Ok(sha256(&serde_json::to_vec(self)?))
    }

    pub fn check(
        &self,
        paths: &Paths,
        root: &Path,
        targets: &BTreeMap<PathBuf, Option<String>>,
    ) -> Result<()> {
        let (fresh, _) = Self::build(
            paths,
            root,
            targets,
            self.kinds.clone(),
            self.timeout_seconds,
        )?;
        if &fresh != self {
            return Err(invalid(
                "reviewed verification plan changed; inspect again before running commands",
            ));
        }
        for step in &self.steps {
            paths.require_read(&step.cwd)?;
            paths.require_write(&step.cwd)?;
        }
        Ok(())
    }

    pub fn response(&self) -> Result<Value> {
        Ok(
            json!({"plan_sha256":self.digest()?,"steps":self.steps,"input_hashes":self.inputs,
            "unmapped_targets":self.unmapped_targets,"timeout_seconds":self.timeout_seconds,"kinds":self.kinds,
            "requires_approval":true,"discovery":"nearest_manifest_ancestor",
            "scope_note":"Review commands and cwd; scripts can execute project code. Input hashes cover selected known config files, not all dependencies or script bodies."}),
        )
    }
}
