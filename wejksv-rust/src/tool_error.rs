use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolErrorKind {
    NotFound,
    InvalidInput,
    Internal,
}

#[derive(Debug)]
pub struct ToolError {
    pub kind: ToolErrorKind,
    message: String,
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for ToolError {}

pub fn user(kind: ToolErrorKind, message: impl Into<String>) -> anyhow::Error {
    ToolError {
        kind,
        message: message.into(),
    }
    .into()
}

pub fn kind(error: &anyhow::Error) -> Option<ToolErrorKind> {
    error.downcast_ref::<ToolError>().map(|error| error.kind)
}

pub fn diagnostic_level(error: &anyhow::Error) -> Option<&'static str> {
    kind(error).map(|kind| {
        if kind == ToolErrorKind::Internal {
            "error"
        } else {
            "warning"
        }
    })
}

// A refusal can contain a genuine failure as its cause. Always preserve
// storage, integrity, rollback and worker failures before input heuristics.
fn system_failure(value: &str) -> bool {
    [
        "rollback errors",
        "rollback failed",
        "rollback incomplete",
        "not rolled back",
        "no durable undo record",
        "could not read workflow inspection",
        "could not parse workflow inspection",
        "could not inspect workflow patch target",
        "could not persist",
        "failed to persist",
        "receipt could not be persisted",
        "storage unavailable",
        "history unavailable",
        "storage capacity exhausted",
        "could not publish",
        "journal retained:",
        "checksum mismatch",
        "backup hash mismatch",
        "recovery backup missing",
        "journal is invalid",
        "ledger is invalid",
        "ledger missing",
        "ledger schema is not supported",
        "transaction backup paths are invalid",
        "journal format",
        "journal checksum",
        "record identity mismatch",
        "receipt store",
        "receipt file changed externally",
        "pending after an interrupted request",
        "capacity is full of pending",
        "ripgrep is not available",
        "rg exited with code",
        "could not isolate",
        "could not resume",
        "worker failed",
        "process did not exit after termination",
        "verification could not run",
        "verification command failed",
        "legacy translation journal lacks",
        "failed to create",
        "disk full",
        "not enough space",
        "i/o error",
        "input/output error",
        "os error 112",
        "os error 1117",
    ]
    .iter()
    .any(|item| value.contains(item))
}

// Classify the complete error chain before UI/message truncation. Typed
// rejections keep their type across storage layers; unknown failures stay errors.
pub fn classify(error: &anyhow::Error) -> &'static str {
    let message = format!("{error:#}");
    if system_failure(&message.to_lowercase()) {
        return "error";
    }
    if let Some(level) = diagnostic_level(error) {
        return level;
    }
    if expected_user_message(&message) {
        "warning"
    } else {
        "error"
    }
}

pub fn replay_failure(message: String, is_warning: Option<bool>) -> anyhow::Error {
    match is_warning {
        Some(true) => user(ToolErrorKind::InvalidInput, message),
        Some(false) => user(ToolErrorKind::Internal, message),
        None => anyhow::anyhow!(message),
    }
}

pub fn expected_user_message(message: &str) -> bool {
    let value = message.to_lowercase();
    if system_failure(&value) {
        return false;
    }
    let known_rejection = [
        "not found",
        "does not exist",
        "not a directory",
        "not a git repository",
        "path is not inside a git repository",
        "is not a file",
        "already exists",
        "instructions have not been read",
        "patch context was not found",
        "patch contains no file operations",
        "update hunk has no changes",
        "update file needs a hunk or move to",
        "empty update hunk",
        "patch contains only context assertions",
        "patch would make no file changes",
        "patch contains more than",
        "patch destination changed after inspection",
        "nul byte found in provided data",
        "contains a nul character",
        "must not contain a nul character",
        "drive-relative paths are ambiguous",
        "workspace path escapes its root",
        "unknown or expired workspace",
        "webjk-workspace-escape-",
        "webjk-unknown-workspace-",
        "is not allowed in a regex",
        "os error 123)",
        "파일 이름, 디렉터리 이름 또는 볼륨 레이블 구문이 잘못되었습니다",
        "source and destination must not overlap",
        "would include a restricted path",
        "request_id belongs to a different authorization grant",
        "request_id must be 8-80",
        "invalid recovery edit_id",
        "unknown recovery edit_id",
        "recovery path identity changed",
        "recovery conflict:",
        "recovery conflict during restore",
        "recovery target changed during verification",
        "interrupted-edit journal is a reserved path",
        "interrupted-edit recovery pending; inspect the files",
        "interrupted-edit recovery pending; original recovery data preserved",
        "file changed after validation",
        "file changed after replacement validation",
        "background process capacity reached",
        "update hunk must start with '@@'",
        "invalid update line in ",
        "every added-file line must start with '+'",
        "delete file does not accept a body",
        "patch path is empty",
        "move destination is empty",
        "'*** end of file' must finish the last hunk",
        "patch path is used more than once",
        "patch transaction exceeds",
        "confirm_path",
        "recursive=true",
        "refusing to delete",
        "is larger than",
        "binary files",
        "unknown process_id",
        "unknown tool",
        "unknown path operation",
        "requests must contain",
        "requests cannot contain",
        "translation workflow action must be",
        "translation workflow source, target, and ledger paths must be different",
        "translation journal path overlaps an input file",
        "translation review requires an existing target file",
        "start_line is outside the translation workflow range",
        "translation line",
        "translations must",
        "translations contain",
        "review verdict",
        "review corrections",
        "corrections contain",
        "batch_id is stale or does not match",
        "source file changed",
        "target file changed",
        "ledger belongs",
        "ledger source_path",
        "regex parse error",
        "invalid utf-8",
        "not valid utf-8",
        "permission denied",
        "access is denied",
        "patch must start with",
        "expected a patch file header",
        "unknown or expired edit_id",
        "cursor must be a non-negative integer string",
        "cursor is past the end of the directory",
        "request_id was already used with different tool arguments",
        "invalid request_id",
        "invalid workflow or request identifier",
        "unknown workflow_id",
        "workflow inspection expired; inspect again",
        "workflow path must be an existing directory",
        "workflow target must be a file",
        "workflow target exceeds the maximum snapshot size",
        "changed_paths must contain at least one target file",
        "path escapes the workflow root",
        "patch affects a path that was not declared during workflow_inspect",
        "target changed after inspection",
        "agents.md instructions changed after inspection",
        "workflow was already applied with a different request",
        "refusing undo because the file changed",
        "파일 이름이나 확장명이 너무 깁니다",
        "지정된 파일을 찾을 수 없습니다",
        "지정된 경로를 찾을 수 없습니다",
        "시스템에서 파일에 액세스할 수 없습니다",
        "다른 프로세스가 파일을 사용 중",
        "액세스가 거부되었습니다",
        "must be different",
        "is required",
        "timed out",
    ]
    .iter()
    .any(|item| value.contains(item));
    known_rejection || tool_path_rejection(&value)
}

fn tool_path_rejection(message: &str) -> bool {
    let Some(tool_error) = message.strip_prefix("error executing tool ") else {
        return false;
    };
    let Some((tool, detail)) = tool_error.split_once(": ") else {
        return false;
    };
    // Old patch/translation builds returned only the rejected path. Do
    // not interpret arbitrary internal error contexts as path rejections.
    if !matches!(
        tool,
        "apply_patch" | "translation_batch" | "translation_review_batch"
    ) {
        return false;
    }
    let detail = detail.trim();
    let bytes = detail.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || detail.starts_with("\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_user_errors_keep_machine_readable_kind() {
        let error = user(ToolErrorKind::NotFound, "missing");
        assert_eq!(kind(&error), Some(ToolErrorKind::NotFound));
        assert_eq!(diagnostic_level(&error), Some("warning"));
    }

    #[test]
    fn diagnostic_classification_preserves_real_failure_context() {
        for detail in [
            "Update File needs a hunk or Move to: D:\\fixture.txt",
            "nul byte found in provided data",
            "rg: the literal \\n is not allowed in a regex",
            "파일 이름, 디렉터리 이름 또는 볼륨 레이블 구문이 잘못되었습니다. (os error 123)",
            "NUL:\\webjk-workspace-escape-123",
            "D:relative.txt",
        ] {
            assert!(
                expected_user_message(&format!("Error executing tool apply_patch: {detail}")),
                "{detail}"
            );
        }
        for detail in [
            "translation workflow ledger is invalid: invalid UTF-8",
            "translation workflow transaction journal is invalid: batch_id is required",
            "verification command failed; applied changes were NOT rolled back",
            "Patch failed: file not found; recovery journal retained: access is denied",
            "could not publish interrupted-edit recovery journal; permission denied",
            "workspace history unavailable; use an explicit path",
            "mutation receipt file changed externally: file changed after validation",
        ] {
            let error = anyhow::anyhow!(detail);
            assert_eq!(classify(&error), "error", "{detail}");
        }
        let typed = user(ToolErrorKind::InvalidInput, "invalid request");
        assert_eq!(classify(&typed), "warning");
        assert_eq!(
            classify(&typed.context("could not persist pending mutation receipt")),
            "error"
        );
        assert_eq!(
            classify(&replay_failure("invalid path".into(), Some(true))),
            "warning"
        );
        assert_eq!(
            classify(&replay_failure("file not found".into(), Some(false))),
            "error"
        );
    }

    #[test]
    fn expected_input_rejections_do_not_become_server_errors() {
        assert!(expected_user_message(
            "Error executing tool apply_patch: Patch contains no file operations"
        ));
        assert!(expected_user_message(
            "Error executing tool apply_patch: C:\\Users\\tester\\existing.txt"
        ));
        assert!(expected_user_message(
            "Error executing tool translation_review_batch: C:\\Users\\tester\\missing.txt"
        ));
        assert!(!expected_user_message(
            "Error executing tool apply_patch: rollback failed after an I/O fault"
        ));
        assert!(expected_user_message(
            "Error executing tool apply_patch: Patch must start with '*** Begin Patch'"
        ));
        assert!(expected_user_message(
            "Error executing tool undo_edit: unknown or expired edit_id"
        ));
        assert!(expected_user_message(
            "Error executing tool undo_edit: Refusing undo because the file changed after the recorded edit"
        ));
        assert!(expected_user_message(
            "Error executing tool search_files: 지정된 파일을 찾을 수 없습니다. (os error 2)"
        ));
        assert!(expected_user_message(
            "Error executing tool search_files: 시스템에서 파일에 액세스할 수 없습니다. (os error 1920)"
        ));
        assert!(!expected_user_message(
            "Error executing tool apply_patch: Patch failed; rollback errors: 액세스가 거부되었습니다"
        ));
    }

    #[test]
    fn recorded_validation_failures_are_warnings_but_system_failures_remain_errors() {
        for detail in [
            "cursor is past the end of the directory",
            "cursor must be a non-negative integer string",
            "Invalid update line in sample.txt: unprefixed line",
            "request_id was already used with different tool arguments",
            "unknown workflow_id",
            "workflow inspection expired; inspect again",
            "workflow path must be an existing directory",
            "workflow target must be a file: sample",
            "workflow target exceeds the maximum snapshot size: sample.bin",
            "path escapes the workflow root: sample.txt",
            "patch affects a path that was not declared during workflow_inspect",
            "workflow was already applied with a different request",
            "target changed after inspection: sample.txt",
            "AGENTS.md instructions changed after inspection",
        ] {
            assert!(
                expected_user_message(&format!("Error executing tool test: {detail}")),
                "{detail}"
            );
        }
        for detail in [
            "ripgrep is not available",
            "rg exited with code Some(-1073741502)",
            "Patch failed; rollback errors: Invalid update line in sample.txt",
            "could not read workflow inspection: permission denied",
            "could not parse workflow inspection: unknown workflow_id",
            "mutation failed and its receipt could not be persisted: permission denied",
            "mutation receipt is pending after an interrupted request",
            "workflow apply is pending after an interrupted request",
        ] {
            assert!(
                !expected_user_message(&format!("Error executing tool test: {detail}")),
                "{detail}"
            );
        }
    }
}
