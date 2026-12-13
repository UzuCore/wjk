use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolErrorKind {
    NotFound,
    InvalidInput,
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
    kind(error).map(|_| "warning")
}

pub fn expected_user_message(message: &str) -> bool {
    let value = message.to_lowercase();
    if value.contains("rollback errors")
        || value.contains("rollback failed")
        || value.contains("could not read workflow inspection")
        || value.contains("could not parse workflow inspection")
        || value.contains("could not persist")
        || value.contains("receipt could not be persisted")
    {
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
        "translation workflow",
        "translation line",
        "translations must",
        "translations contain",
        "review verdict",
        "review corrections",
        "corrections contain",
        "batch_id",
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
    let Some((_, detail)) = tool_error.split_once(": ") else {
        return false;
    };
    let detail = detail.trim();
    let bytes = detail.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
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
