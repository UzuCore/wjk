//! Bounded, read-only specialist operations shared by the Full catalog and
//! Compact mixed inspections. Git operations require a readable repository
//! subtree, use literal pathspecs and never intentionally update the index.
use super::{MAX_TOOL_OUTPUT, Paths, command_limited, is_reparse, path_within};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::PathBuf, time::SystemTime};

const MAX_HASH_BYTES: u64 = 128 * 1024 * 1024;
const MAX_STATUS_CHARS: usize = 200_000;

fn invalid(message: &str) -> anyhow::Error {
    crate::tool_error::user(crate::tool_error::ToolErrorKind::InvalidInput, message)
}

fn seconds(value: std::io::Result<SystemTime>) -> Option<u64> {
    value
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

pub(crate) fn file_info(paths: &Paths, path: &str, hash: bool) -> Result<Value> {
    let requested = paths.resolve(Some(path))?;
    paths.require_read(&requested)?;
    let metadata = fs::symlink_metadata(&requested)?;
    let reparse = is_reparse(&metadata);
    let mut result = json!({
        "path":requested,"type":if reparse {"reparse"} else if metadata.is_file() {"file"} else if metadata.is_dir() {"directory"} else {"other"},
        "size":if metadata.is_file() && !reparse {Some(metadata.len())} else {None},
        "modified_at":seconds(metadata.modified()),"created_at":seconds(metadata.created()),
        "readonly":metadata.permissions().readonly(),"reparse":reparse,
        "sha256":null,"hash_bytes":0
    });
    if hash {
        if reparse || !metadata.is_file() {
            return Err(invalid("SHA256 requires a regular non-reparse file"));
        }
        let canonical = requested.canonicalize()?;
        paths.require_read(&canonical)?;
        #[cfg(windows)]
        let mut file = crate::storage::open_validated_file(&requested, |opened| {
            paths.require_read(opened)?;
            if opened != canonical {
                bail!("file changed before hashing");
            }
            Ok(())
        })?;
        #[cfg(not(windows))]
        let mut file = fs::File::open(&canonical)?;
        let before = file.metadata()?;
        if !before.is_file() || before.len() > MAX_HASH_BYTES {
            return Err(invalid("SHA256 is limited to regular files up to 128 MiB"));
        }
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            total += count as u64;
            if total > MAX_HASH_BYTES {
                bail!("file grew beyond SHA256 limit");
            }
            hasher.update(&buffer[..count]);
        }
        let after = file.metadata()?;
        if total != before.len()
            || before.len() != after.len()
            || before.modified()? != after.modified()?
            || requested.canonicalize()? != canonical
        {
            bail!("file changed during hashing; retry when stable");
        }
        result["sha256"] = json!(hex::encode(hasher.finalize()));
        result["hash_bytes"] = json!(total);
        result["size"] = json!(total);
        result["modified_at"] = json!(seconds(after.modified()));
        result["created_at"] = json!(seconds(after.created()));
        result["readonly"] = json!(after.permissions().readonly());
    }
    Ok(result)
}

pub(crate) fn workspace_doctor(paths: &Paths, path: &str) -> Result<Value> {
    let root = paths.resolve(Some(path))?;
    paths.require_read(&root)?;
    if !root.is_dir() {
        bail!("workspace doctor requires a directory");
    }
    let root = root.canonicalize()?;
    paths.require_read(&root)?;
    let instructions = paths.project_instructions(&[path.to_string()], None)?;
    Ok(json!({
        "root":root,"read_allowed":true,"write_policy_allowed":paths.require_write(&root).is_ok(),
        "instruction_digest":instructions["digest"],"instructions_found":instructions["found"],
        "instructions_truncated":instructions["truncated"],
        "git_on_path":super::find_in_path(if cfg!(windows) {"git.exe"} else {"git"}).is_some(),
        "conpty_available":super::terminal_available(),
        "checks_are_read_only":true,
        "write_check_is_policy_only":true
    }))
}

struct GitScope {
    repo: String,
    relative: String,
}

async fn git_scope(paths: &Paths, path: &str) -> Result<GitScope> {
    let target = paths.resolve(Some(path))?;
    paths.require_read(&target)?;
    let mut cwd = target.clone();
    while !cwd.is_dir() {
        cwd = cwd
            .parent()
            .context("Git scope has no existing parent directory")?
            .to_path_buf();
    }
    paths.require_read(&cwd)?;
    let cwd_text = cwd.to_string_lossy();
    let result = command_limited(
        "git",
        &["-C", &cwd_text, "rev-parse", "--show-toplevel"],
        20_000,
        15,
    )
    .await?;
    if result.code != 0 || result.truncated || result.timed_out {
        bail!("Path is not inside a Git repository: {}", target.display());
    }
    let repo = result.stdout.trim_end_matches(['\r', '\n']).to_string();
    let canonical = PathBuf::from(&repo).canonicalize()?;
    paths.require_subtree(&canonical, false)?;
    let target = Paths::policy_path(&target);
    if !path_within(&target, &canonical) {
        bail!("Git scope escapes repository");
    }
    let relative = target
        .strip_prefix(&canonical)
        .context("Git scope path prefix mismatch")?;
    let relative = if relative.as_os_str().is_empty() {
        ".".to_string()
    } else {
        relative
            .to_str()
            .context("Git scope must be Unicode")?
            .replace('\\', "/")
    };
    Ok(GitScope { repo, relative })
}

fn parse_status(text: &str) -> Result<Vec<Value>> {
    let mut fields = text.split_terminator('\0');
    let mut rows = Vec::new();
    while let Some(record) = fields.next() {
        let bytes = record.as_bytes();
        if bytes.len() < 4 || !bytes[0].is_ascii() || !bytes[1].is_ascii() || bytes[2] != b' ' {
            bail!("unexpected Git porcelain status record");
        }
        let index = bytes[0] as char;
        let worktree = bytes[1] as char;
        let renamed = matches!(index, 'R' | 'C') || matches!(worktree, 'R' | 'C');
        let old_path = if renamed {
            Some(fields.next().context("incomplete Git rename record")?)
        } else {
            None
        };
        let untracked = index == '?' && worktree == '?';
        let conflicted =
            index == 'U' || worktree == 'U' || matches!((index, worktree), ('A', 'A') | ('D', 'D'));
        rows.push(json!({
            "path":&record[3..],"old_path":old_path,"index":index.to_string(),"worktree":worktree.to_string(),
            "staged":!untracked && !matches!(index, ' ' | '!'),
            "unstaged":!untracked && !matches!(worktree, ' ' | '!'),
            "untracked":untracked,"conflicted":conflicted
        }));
    }
    Ok(rows)
}

pub(crate) async fn git_status(
    paths: &Paths,
    path: &str,
    cursor: usize,
    page_size: usize,
    max_chars: usize,
    expected: Option<&str>,
) -> Result<Value> {
    if cursor > 0 && expected.is_none() {
        return Err(invalid(
            "Git status pagination requires expected_status_sha256 from the preceding page",
        ));
    }
    let scope = git_scope(paths, path).await?;
    let result = command_limited(
        "git",
        &[
            "--literal-pathspecs",
            "-C",
            &scope.repo,
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--renames",
            "--ignore-submodules=all",
            "--",
            &scope.relative,
        ],
        MAX_STATUS_CHARS,
        30,
    )
    .await?;
    if result.timed_out {
        bail!("Git status timed out");
    }
    if result.truncated {
        return Err(invalid("Git status exceeds scan limit; narrow the path"));
    }
    if result.code != 0 {
        bail!("Git status failed: {}", result.stderr.trim());
    }
    if !result.stdout.is_empty() && !result.stdout.ends_with('\0') {
        bail!("incomplete Git status output");
    }
    // Git on Windows emits UTF-8 paths; refuse lossy decoding instead of
    // silently presenting a different path to the caller.
    if result.stdout.contains('\u{fffd}') {
        bail!("Git status contains an unsupported path encoding");
    }
    let mut hasher = Sha256::new();
    hasher.update(scope.repo.as_bytes());
    hasher.update([0]);
    hasher.update(scope.relative.as_bytes());
    hasher.update([0]);
    hasher.update(result.stdout.as_bytes());
    let digest = hex::encode(hasher.finalize());
    if expected.is_some_and(|value| value != digest) {
        return Err(invalid("Git status changed; restart from cursor zero"));
    }
    let rows = parse_status(&result.stdout)?;
    let count = |key: &str| rows.iter().filter(|row| row[key] == true).count();
    if cursor > rows.len() {
        return Err(invalid("Git status cursor exceeds row count"));
    }
    let max_chars = max_chars.clamp(1000, 50000);
    let mut response = json!({
        "repo_root":scope.repo,"scope":scope.relative,"status_sha256":digest,"total":rows.len(),
        "staged":count("staged"),"unstaged":count("unstaged"),"untracked":count("untracked"),"conflicted":count("conflicted"),
        "cursor":cursor,"next_cursor":null,"entries":[],"truncated":false,"submodules_ignored":true
    });
    let mut next = cursor;
    let mut used = response.to_string().chars().count() + 32;
    for row in rows.into_iter().skip(cursor).take(page_size.clamp(1, 1000)) {
        let cost = row.to_string().chars().count() + 1;
        if used + cost > max_chars {
            break;
        }
        response["entries"].as_array_mut().unwrap().push(row);
        next += 1;
        used += cost;
    }
    let total = response["total"].as_u64().unwrap_or(0) as usize;
    if next == cursor && cursor < total {
        return Err(invalid(
            "Git status entry exceeds output budget; increase max_chars or narrow path",
        ));
    }
    if next < total {
        response["next_cursor"] = json!(next);
        response["truncated"] = json!(true);
    }
    Ok(response)
}

pub(crate) async fn git_diff(
    paths: &Paths,
    path: &str,
    mode: &str,
    max_chars: usize,
) -> Result<Value> {
    if !matches!(mode, "staged" | "unstaged" | "both") {
        return Err(invalid("diff_mode must be staged, unstaged, or both"));
    }
    let scope = git_scope(paths, path).await?;
    let limit = max_chars.clamp(1000, MAX_TOOL_OUTPUT);
    // Budget serialized output, not just raw diff characters: JSON escaping
    // can expand a diff. A conservative factor also preserves batch budgets.
    let cap = (limit.saturating_sub(512) / if mode == "both" { 4 } else { 2 }).max(100);
    let run = async |cached: bool| {
        let mut args = vec![
            "--literal-pathspecs",
            "-C",
            &scope.repo,
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
        ];
        if cached {
            args.push("--cached");
        }
        args.extend(["--", &scope.relative]);
        let result = command_limited("git", &args, cap, 30).await?;
        if result.timed_out {
            bail!("Git diff timed out");
        }
        if result.code != 0 && !result.truncated {
            bail!("Git diff failed: {}", result.stderr.trim());
        }
        Ok::<_, anyhow::Error>((result.stdout, result.truncated))
    };
    let ((staged, staged_truncated), (unstaged, unstaged_truncated)) = match mode {
        "staged" => (run(true).await?, (String::new(), false)),
        "unstaged" => ((String::new(), false), run(false).await?),
        _ => tokio::try_join!(run(true), run(false))?,
    };
    let mut response = json!({"repo_root":scope.repo,"scope":scope.relative,"diff_mode":mode,"staged_diff":staged,
        "unstaged_diff":unstaged,"staged_truncated":staged_truncated,"unstaged_truncated":unstaged_truncated,
        "truncated":staged_truncated||unstaged_truncated,"untracked_included":false,"submodules_ignored":true});
    while response.to_string().chars().count() > limit {
        let key = if response["staged_diff"].as_str().unwrap_or("").len()
            >= response["unstaged_diff"].as_str().unwrap_or("").len()
        {
            "staged_diff"
        } else {
            "unstaged_diff"
        };
        let value = response[key].as_str().unwrap_or("");
        if value.is_empty() {
            bail!("Git diff summary exceeds output budget");
        }
        let shortened: String = value.chars().take(value.chars().count() / 2).collect();
        response[key] = json!(shortened);
        response[if key == "staged_diff" {
            "staged_truncated"
        } else {
            "unstaged_truncated"
        }] = json!(true);
        response["truncated"] = json!(true);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_renames_conflicts_and_literal_paths() -> Result<()> {
        let rows =
            parse_status("R  new name.rs\0old name.rs\0 M a[1].txt\0?? new.txt\0UU conflict\0")?;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["old_path"], "old name.rs");
        assert_eq!(rows[0]["path"], "new name.rs");
        assert_eq!(rows[0]["staged"], true);
        assert_eq!(rows[1]["unstaged"], true);
        assert_eq!(rows[2]["untracked"], true);
        assert_eq!(rows[3]["conflicted"], true);
        assert!(parse_status("R  name\0").is_err());
        assert!(parse_status("bad").is_err());
        Ok(())
    }

    #[test]
    fn file_hash_and_doctor_obey_path_policy() -> Result<()> {
        use crate::config::PathRule;
        let root =
            std::env::temp_dir().join(format!("webjk-professional-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("denied"))?;
        fs::write(root.join("file.txt"), b"fixture")?;
        fs::write(root.join("denied/private.txt"), b"private")?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("state"),
            vec![
                PathRule {
                    path: root.clone(),
                    read: true,
                    write: false,
                },
                PathRule {
                    path: root.join("denied"),
                    read: false,
                    write: false,
                },
            ],
        );
        let row = file_info(&paths, root.join("file.txt").to_str().unwrap(), true)?;
        assert_eq!(row["size"], 7);
        assert_eq!(row["sha256"], crate::storage::sha256(b"fixture"));
        assert!(
            file_info(
                &paths,
                root.join("denied/private.txt").to_str().unwrap(),
                true
            )
            .is_err()
        );
        assert!(file_info(&paths, root.to_str().unwrap(), true).is_err());
        let doctor = workspace_doctor(&paths, root.to_str().unwrap())?;
        assert_eq!(doctor["read_allowed"], true);
        assert_eq!(doctor["write_policy_allowed"], false);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
