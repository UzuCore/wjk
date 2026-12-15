mod config;
mod instructions;
mod mcp;
mod oauth;
mod patch;
mod receipts;
mod recovery;
mod replay;
mod state;
mod storage;
mod tool_error;
mod tools;
mod translation_workflow;
mod workflow;

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use clap::Parser;
use config::Config;
use serde_json::json;
use std::{
    env, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use storage::sha256_file;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(name = "wejksv", about = "Local MCP server for the WebJku Windows app")]
struct Args {
    #[arg(long, hide = true)]
    headless: bool,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    port: Option<u16>,
}

pub(crate) struct AppState {
    pub config: Config,
    pub diagnostics: state::Diagnostics,
    pub connections: state::Connections,
    pub mcp_sessions: state::McpSessions,
    pub replay: replay::ReplayStore,
    pub chats: state::ChatSessions,
    pub browser: state::BrowserClients,
    pub browser_control: tools::browser_control::Sessions,
    pub desktop_control_enabled: bool,
    pub system_control_enabled: bool,
    pub paths: tools::Paths,
    pub receipts: receipts::MutationReceipts,
    pub workflows: workflow::Workflows,
    pub mutation_lane: tokio::sync::Mutex<()>,
    pub processes: tools::Processes,
    pub tool_mode: String,
    tool_catalog: mcp::ToolCatalog,
    pub oauth: Option<oauth::OAuth>,
    pub shutdown: tokio::sync::Notify,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    if tools::desktop::maybe_run_helper() {
        return;
    }
    if tools::document_operations::maybe_run_helper() {
        return;
    }
    let args = Args::parse();
    let error_data_dir = args
        .data_dir
        .clone()
        .or_else(|| env::var_os("WEBJK_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(default_data_dir);
    // Own the data directory before Config::load (which persists settings)
    // or any journal/receipt initialization. An alternate --port must not
    // allow a second writer to the same durable state.
    let _instance = match lock_instance(&error_data_dir) {
        Ok(guard) => guard,
        Err(error) => {
            // Do not replace the running instance's diagnostic log.
            eprintln!("{error:#}");
            std::process::exit(1);
        }
    };
    if let Err(error) = run(args).await {
        let data_dir = error_data_dir;
        let _ = fs::create_dir_all(&data_dir);
        let _ = fs::write(data_dir.join("wejksv-error.log"), format!("{error:#}\n"));
        std::process::exit(1);
    }
}

fn lock_instance(data_dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(data_dir)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Other instances can open the file and test the lock but cannot
        // unlink/rename it while this handle lives (no FILE_SHARE_DELETE).
        options.share_mode(1 | 2);
    }
    let file = options.open(data_dir.join("wejksv.instance.lock"))?;
    file.try_lock()
        .context("WebJK data directory is already in use")?;
    Ok(file)
}

async fn run(args: Args) -> Result<()> {
    let data_dir = args
        .data_dir
        .or_else(|| env::var_os("WEBJK_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(default_data_dir);
    let base_path = env::var_os("WEBJK_ROOT")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or(env::current_dir()?);
    let config = Config::load(data_dir.clone(), base_path, args.port)?;
    let port = config.server.port;
    // Fail before loading/recovering durable stores if a different data
    // directory already owns this port.
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .context("서버 포트를 열 수 없습니다")?;
    let extensions = config.effective_extensions()?;
    let tool_mode = extensions.tool_mode.clone();
    let exe_dir = env::current_exe()?
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .to_path_buf();
    let paths = tools::Paths::new_with_rules(
        config.base_path.clone(),
        &exe_dir,
        config.data_dir.join("state"),
        config.path_rules.clone(),
    );
    let oauth = if config.oauth.enabled {
        Some(oauth::OAuth::load(&config)?)
    } else {
        None
    };
    let processes = tools::Processes::new(data_dir.join("tool-output"));
    let tool_catalog = mcp::ToolCatalog::new(&tool_mode, config.work_profile)?;
    let app_state = Arc::new(AppState {
        config,
        diagnostics: state::Diagnostics::load(data_dir.join("state").join("diagnostics.json")),
        connections: Default::default(),
        mcp_sessions: Default::default(),
        replay: Default::default(),
        chats: Default::default(),
        browser: Default::default(),
        browser_control: tools::browser_control::Sessions::new(
            data_dir.join("browser-sessions"),
            extensions.browser_control,
        ),
        desktop_control_enabled: extensions.desktop_control,
        system_control_enabled: extensions.system_control,
        paths,
        receipts: receipts::MutationReceipts::load(
            data_dir.join("state").join("mutation-receipts.json"),
        ),
        workflows: workflow::Workflows::new(data_dir.join("state").join("workflows")),
        mutation_lane: tokio::sync::Mutex::new(()),
        processes,
        tool_mode,
        tool_catalog,
        oauth,
        shutdown: tokio::sync::Notify::new(),
    });
    let weak_state = Arc::downgrade(&app_state);
    let replay_cleanup = tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            let Some(state) = weak_state.upgrade() else {
                break;
            };
            state.replay.prune();
        }
    });
    let weak_state = Arc::downgrade(&app_state);
    let process_maintenance = tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let Some(state) = weak_state.upgrade() else {
                break;
            };
            state.processes.maintain().await;
            state.paths.maintain_searches();
        }
    });
    let app = Router::new()
        .route("/healthz", get(health))
        .route("/admin/state", get(admin_state))
        .route("/admin/diagnostics", get(admin_diagnostics))
        .route("/admin/diagnostics/clear", post(admin_clear))
        .route("/admin/process/stop", post(admin_process_stop))
        .route("/admin/shutdown", post(admin_shutdown))
        .route("/browser/heartbeat", post(browser_heartbeat))
        .route("/browser/state", get(browser_state))
        .route("/browser/disconnect", post(browser_disconnect))
        .route(
            "/.well-known/oauth-protected-resource/wjk",
            get(oauth::protected),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::metadata),
        )
        .route("/register", post(oauth::register))
        .route("/authorize", get(oauth::authorize))
        .route(
            "/approve",
            get(oauth::approve_get).post(oauth::approve_post),
        )
        .route("/token", post(oauth::token_endpoint))
        .route("/revoke", post(oauth::revoke))
        .route(
            "/wjk",
            get(mcp::get_endpoint)
                .post(mcp::endpoint)
                .delete(mcp::delete_endpoint),
        )
        .with_state(app_state.clone());
    fs::write(
        data_dir.join("wejksv.pid"),
        serde_json::to_vec(&json!({"pid":std::process::id(),"started_at":state::now()}))?,
    )?;
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown(app_state.clone()))
        .await;
    app_state.mcp_sessions.wait_idle().await;
    replay_cleanup.abort();
    process_maintenance.abort();
    app_state
        .browser_control
        .shutdown(&app_state.processes)
        .await;
    app_state.processes.shutdown().await;
    app_state.paths.cancel_searches();
    while app_state.paths.transfers.count() != 0 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let _ = fs::remove_file(data_dir.join("wejksv.pid"));
    result?;
    Ok(())
}

async fn health(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> axum::Json<serde_json::Value> {
    axum::Json(state.status())
}

impl AppState {
    pub fn status(&self) -> serde_json::Value {
        let (diagnostic_errors, diagnostic_warnings) = self.diagnostics.counts();
        let work_limits = self.config.work_profile.limits();
        let browser = self.browser.snapshot();
        let (mcp_session_records, active_mcp_sse_connections, session_pressure) =
            self.mcp_sessions.snapshot();
        json!({
            "ok": true,
            "name": "wejksv",
            "version": VERSION,
            "tool_mode": self.tool_mode,
            "tool_count": self.tool_catalog.descriptors().len(),
            "work_profile": self.config.work_profile.as_str(),
            "path_policy": self.paths.policy_state(),
            "session_pressure": session_pressure,
            "update_shutdown_guard": "session_idle_v2",
            "idle_session_restart_supported": true,
            "server_pid": std::process::id(),
            "mutation_receipts": self.receipts.stats(),
            "interrupted_edit": self.paths.recovery.status(None),
            "interrupted_transfer": self.paths.transfer_recovery.status(None),
            "limits": {
                "max_text_bytes": tools::MAX_TEXT_BYTES,
                "max_tool_output_chars": tools::MAX_TOOL_OUTPUT,
                "max_read_chars": tools::MAX_READ_CHARS,
                "batch_max_items": work_limits.batch_max_items,
                "batch_default_chars": work_limits.batch_default_chars,
                "batch_max_chars": work_limits.batch_max_chars,
                "batch_concurrency": work_limits.batch_concurrency,
                "diagnostic_max_records": state::MAX_DIAGNOSTIC_RECORDS,
                "browser_heartbeat_ttl_seconds": state::BROWSER_HEARTBEAT_TTL_SECONDS,
                "mcp_idle_session_ttl_seconds": state::MCP_IDLE_SESSION_TTL_SECONDS
            },
            "durable_state": {
                "workspaces": true,
                "undo": true,
                "diagnostics": true,
                "task_plans": self.paths.task_plans.available(),
                "workspace_ttl_seconds": tools::WORKSPACE_TTL_SECONDS,
                "undo_ttl_seconds": tools::UNDO_TTL_SECONDS
            },
            "process_isolation": tools::process_isolation_mode(),
            "conpty_available": tools::terminal_available(),
            "desktop_control_enabled": self.desktop_control_enabled,
            "browser_control_enabled": self.browser_control.enabled(),
            "system_control_enabled": self.system_control_enabled,
            "extension_settings_supported": true,
            "extension_settings_source": if self.config.extensions.is_some() { "config" } else { "legacy_environment" },
            "configured_extensions": self.config.extensions,
            "extension_capabilities": {
                "task_plan": self.paths.task_plans.available(),
                "syntax_cache": true,
                "inspect_document": true,
                "resumable_copy": self.paths.transfer_recovery.status(None)["storage_available"],
                "desktop_control": self.desktop_control_enabled,
                "browser_control": self.browser_control.enabled(),
                "desktop_uia_capture": cfg!(windows),
                "browser_ax_capture": cfg!(windows)
                ,"document_operations":true,"project_review":true,"system_control":self.system_control_enabled
            },
            "child_environment": "sanitized",
            "running_processes": self.processes.count() + self.paths.active_searches() + self.paths.transfers.count(),
            "active_searches": self.paths.active_searches(),
            "active_transfers": self.paths.transfers.count(),
            "mcp_sessions": active_mcp_sse_connections,
            "mcp_session_records": mcp_session_records,
            "active_mcp_sse_connections": active_mcp_sse_connections,
            "oauth_enabled": self.config.oauth.enabled,
            "diagnostic_errors": diagnostic_errors,
            "diagnostic_warnings": diagnostic_warnings,
            "browser_connected": browser.connected,
            "browser_state": browser
        })
    }
}

async fn browser_heartbeat(
    State(state): State<Arc<AppState>>,
    axum::Json(body): axum::Json<state::BrowserHeartbeat>,
) -> impl axum::response::IntoResponse {
    match state.browser.heartbeat(body) {
        Ok(browser) => {
            let open_conversations = state.browser.open_conversation_ids();
            let removed_chat_sessions = state
                .chats
                .remove_closed_browser_sessions(&open_conversations);
            (
                StatusCode::OK,
                axum::Json(json!({
                    "ok":true,
                    "browser":browser,
                    "removed_chat_sessions":removed_chat_sessions
                })),
            )
        }
        Err(error) => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"ok":false,"error":error})),
        ),
    }
}

async fn browser_state(State(state): State<Arc<AppState>>) -> axum::Json<serde_json::Value> {
    let browser = state.browser.snapshot();
    axum::Json(json!({"ok":true,"connected":browser.connected,"browser":browser}))
}

async fn browser_disconnect(
    State(state): State<Arc<AppState>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    match body.get("instance_id").and_then(serde_json::Value::as_str) {
        Some(instance_id) if !instance_id.trim().is_empty() => (
            StatusCode::OK,
            axum::Json(json!({"ok":true,"removed":state.browser.disconnect(instance_id)})),
        ),
        _ => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"ok":false,"error":"instance_id is required"})),
        ),
    }
}

async fn admin_state(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> axum::Json<serde_json::Value> {
    let open_conversations = state.browser.open_conversation_ids();
    state
        .chats
        .remove_closed_browser_sessions(&open_conversations);
    let mut value = state.status();
    let object = value.as_object_mut().unwrap();
    object.insert(
        "active_connections".into(),
        json!(state.connections.active_count()),
    );
    object.insert(
        "active_chat_sessions".into(),
        json!(state.chats.active_count()),
    );
    object.insert("chat_sessions".into(), json!(state.chats.rows()));
    object.insert("connections".into(), json!(state.connections.rows()));
    object.insert(
        "processes".into(),
        state.processes.list(None).await["processes"].clone(),
    );
    let known = headers
        .get("x-webjk-diagnostics-revision")
        .and_then(|v| v.to_str().ok());
    let (revision, rows, errors, warnings) = state.diagnostics.conditional_rows(known);
    object.insert("diagnostic_revision".into(), json!(revision));
    object.insert("diagnostic_errors".into(), json!(errors));
    object.insert("diagnostic_warnings".into(), json!(warnings));
    if let Some(rows) = rows {
        object.insert("diagnostic_events".into(), json!(rows));
    }
    object.insert(
        "oauth_clients".into(),
        state
            .oauth
            .as_ref()
            .map(|o| o.stats()["clients"].clone())
            .unwrap_or(json!(0)),
    );
    axum::Json(value)
}

async fn admin_clear(State(state): State<Arc<AppState>>) -> impl axum::response::IntoResponse {
    match tokio::task::spawn_blocking(move || state.diagnostics.clear()).await {
        Ok(Ok(())) => (StatusCode::OK, axum::Json(json!({"ok":true}))),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"ok":false,"error":"diagnostic history could not be cleared"})),
        ),
    }
}
async fn admin_shutdown(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> StatusCode {
    let idle = query.get("idle").is_some_and(|v| v == "1");
    let allow_idle_sessions = query.get("allow_idle_sessions").is_some_and(|v| v == "1");
    if allow_idle_sessions
        && (!idle
            || query.get("pid").and_then(|v| v.parse::<u32>().ok()) != Some(std::process::id()))
    {
        return StatusCode::CONFLICT;
    }
    if query
        .get("pid")
        .is_some_and(|v| v.parse::<u32>().ok() != Some(std::process::id()))
    {
        return StatusCode::CONFLICT;
    }
    if !state
        .mcp_sessions
        .begin_shutdown_with_policy(idle, allow_idle_sessions, || {
            state.processes.count() == 0
                && state.paths.active_searches() == 0
                && state.paths.transfers.count() == 0
        })
    {
        return StatusCode::CONFLICT;
    }
    state.shutdown.notify_one();
    StatusCode::OK
}
async fn admin_process_stop(
    State(state): State<Arc<AppState>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    match body.get("process_id").and_then(serde_json::Value::as_str) {
        Some(id) => match state.processes.stop(None, id).await {
            Ok(v) => (StatusCode::OK, axum::Json(v)),
            Err(e) => (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({"ok":false,"error":e.to_string()})),
            ),
        },
        None => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"ok":false,"error":"process_id is required"})),
        ),
    }
}

async fn admin_diagnostics(State(state): State<Arc<AppState>>) -> axum::Json<serde_json::Value> {
    let mut checks = Vec::new();
    let mut add = |name: &str, ok: bool, detail: String| {
        checks.push(json!({"name":name,"status":if ok{"ok"}else{"error"},"detail":state::trunc(&detail,500)}))
    };
    let exe = env::current_exe().unwrap_or_default();
    let exe_dir = exe.parent().unwrap_or(Path::new("."));
    add(
        "서버 실행 파일",
        exe.is_file()
            && exe
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("wejksv.exe")),
        format!("{} · 버전 {}", exe.display(), VERSION),
    );
    let ui = exe
        .ancestors()
        .take(6)
        .flat_map(|p| [p.join("webjku.exe"), p.join("webjku").join("webjku.exe")])
        .find(|p| p.is_file());
    add(
        "UI 실행 파일",
        ui.is_some(),
        ui.map(|p| p.display().to_string())
            .unwrap_or_else(|| "webjku.exe를 찾을 수 없습니다".into()),
    );
    let schema = fs::read(&state.config.path)
        .ok()
        .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok())
        .is_some_and(|v| {
            v["server"]["port"].is_u64()
                && v["oauth"].is_object()
                && matches!(
                    v["work_profile"].as_str(),
                    Some("fast" | "balanced" | "safe")
                )
        });
    add("설정 파일", schema, state.config.path.display().to_string());
    add(
        "작업 모드",
        true,
        format!(
            "{} · batch 최대 {}개/{}자 · 동시 {}개",
            state.config.work_profile.as_str(),
            state.config.work_profile.limits().batch_max_items,
            state.config.work_profile.limits().batch_max_chars,
            state.config.work_profile.limits().batch_concurrency
        ),
    );
    add(
        "개인 설정 분리",
        !state.config.path.starts_with(exe_dir),
        format!(
            "설정: {} · 프로그램: {}",
            state.config.path.display(),
            exe_dir.display()
        ),
    );
    add(
        "기준 경로",
        state.paths.base.is_dir(),
        state.paths.base.display().to_string(),
    );
    let probe = state
        .config
        .data_dir
        .join(format!(".webjk-selfcheck-{}.tmp", std::process::id()));
    let atomic_ok = storage::atomic_write(&probe, b"webjk-self-check")
        .and_then(|_| Ok(fs::read(&probe)? == b"webjk-self-check"))
        .unwrap_or(false);
    let _ = fs::remove_file(&probe);
    add(
        "원자적 저장",
        atomic_ok,
        state.config.data_dir.display().to_string(),
    );
    add(
        "포트 설정",
        state.config.server.port >= 1024,
        format!("127.0.0.1:{}", state.config.server.port),
    );
    let port_ok = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tokio::net::TcpStream::connect(("127.0.0.1", state.config.server.port)),
    )
    .await
    .is_ok_and(|r| r.is_ok());
    add(
        "서버 포트 응답",
        port_ok,
        format!("127.0.0.1:{}", state.config.server.port),
    );
    let oauth_ok = !state.config.oauth.enabled
        || (state.config.oauth.public_endpoint.ends_with("/wjk")
            && !state.config.issuer().is_empty()
            && state.config.oauth.owner_token.len() >= 20);
    add(
        "OAuth 설정",
        oauth_ok,
        if state.config.oauth.enabled {
            format!(
                "endpoint={} · issuer={}",
                state.config.oauth.public_endpoint,
                state.config.issuer()
            )
        } else {
            "사용 안 함".into()
        },
    );
    if let Some(oauth) = &state.oauth {
        let (ok, detail) = oauth.store_check();
        add("OAuth 저장소", ok, detail)
    }
    add(
        "자식 프로세스 환경 보호",
        tools::environment_self_check(),
        "실행 도구에서 민감 변수와 시작 주입 변수를 제거".into(),
    );
    let rg_result = if let Some(rg) = &state.paths.rg {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::process::Command::new(rg).arg("--version").output(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(|o| {
            (
                o.status.success(),
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string(),
            )
        })
    } else {
        None
    };
    add(
        "ripgrep",
        rg_result.as_ref().is_some_and(|r| r.0),
        rg_result
            .map(|r| format!("{} · {}", r.1, state.paths.rg.as_ref().unwrap().display()))
            .unwrap_or_else(|| "rg 실행 파일을 찾을 수 없습니다".into()),
    );
    add("서버 런타임", true, "Rust 단일 네이티브 실행 파일".into());
    let checksum = exe_dir.join("SHA256SUMS.txt");
    if checksum.is_file() {
        let (ok, detail) = verify_checksums(exe_dir, &checksum);
        add("실행 파일 무결성", ok, detail);
        let assets = [
            exe_dir.join("README.md"),
            exe_dir.join("AI_INSTALL_GUIDE.md"),
            exe_dir.join("third_party/ripgrep/LICENSE-MIT"),
            exe_dir.join("third_party/ripgrep/UNLICENSE"),
            exe_dir.join("browser-extension/webjk-chrome-plugin/manifest.json"),
            exe_dir.join("browser-extension/webjk-chrome-plugin/background.js"),
        ];
        let missing: Vec<_> = assets
            .iter()
            .filter(|p| !p.is_file())
            .filter_map(|p| p.file_name())
            .map(|v| v.to_string_lossy().to_string())
            .collect();
        add(
            "배포 구성",
            missing.is_empty(),
            if missing.is_empty() {
                "필수 문서·라이선스 정상".into()
            } else {
                format!("누락: {}", missing.join(", "))
            },
        );
    } else {
        add(
            "실행 파일 무결성",
            true,
            "개발 배치: SHA256SUMS.txt 없음".into(),
        )
    }
    let descriptors = state.tool_catalog.descriptors();
    let plain = descriptors.iter().all(|tool| {
        tool.get("_meta").is_none()
            && tool.get("execution").is_none()
            && tool["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty())
            && tool["outputSchema"]["type"] == "object"
    });
    add(
        "일반 MCP 도구",
        plain,
        format!(
            "{}개 · Apps UI/execution 메타데이터 없음 · 제목·출력 스키마 명시",
            descriptors.len()
        ),
    );
    let failed = checks.iter().filter(|c| c["status"] != "ok").count();
    if failed > 0 {
        state
            .diagnostics
            .record("error", "환경 점검", "self_check", "환경 점검 실패")
    }
    axum::Json(
        json!({"ok":failed==0,"checked_at":state::now(),"passed":checks.len()-failed,"failed":failed,"checks":checks,"version":VERSION,"platform":"windows","runtime":"rust"}),
    )
}

fn verify_checksums(dir: &Path, list: &Path) -> (bool, String) {
    if fs::metadata(list).is_ok_and(|metadata| metadata.len() > 64 * 1024) {
        return (false, "SHA256SUMS.txt is unexpectedly large".into());
    }
    let text = match fs::read_to_string(list) {
        Ok(v) => v,
        Err(e) => return (false, e.to_string()),
    };
    let mut expected = std::collections::HashMap::new();
    let mut malformed = false;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let digest = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if digest.len() != 64
            || name.is_empty()
            || parts.next().is_some()
            || Path::new(name).file_name().is_none_or(|v| v != name)
            || expected
                .insert(name.to_string(), digest.to_lowercase())
                .is_some()
        {
            malformed = true
        }
    }
    let required = expected.len() == 2
        && expected.contains_key("webjku.exe")
        && expected.contains_key("wejksv.exe");
    let mut bad = Vec::new();
    for (name, want) in &expected {
        let got = sha256_file(&dir.join(name))
            .ok()
            .unwrap_or_else(|| "missing".into());
        if &got != want {
            bad.push(name.clone())
        }
    }
    let ok = !malformed && required && bad.is_empty();
    (
        ok,
        if ok {
            "SHA-256 정상 · UI/서버 2개".into()
        } else {
            format!(
                "오류: {}",
                if bad.is_empty() {
                    "목록 형식/구성".into()
                } else {
                    bad.join(", ")
                }
            )
        },
    )
}

fn default_data_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
        .join("webjk")
}

async fn shutdown(state: Arc<AppState>) {
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = state.shutdown.notified() => {},
    }
    state.mcp_sessions.begin_shutdown(false, || true);
}

#[cfg(test)]
mod instance_tests {
    use super::*;
    #[test]
    fn same_data_directory_cannot_have_two_state_writers() -> Result<()> {
        let dir = env::temp_dir().join(format!("webjk-instance-{}", uuid::Uuid::new_v4()));
        let first = lock_instance(&dir)?;
        assert!(lock_instance(&dir).is_err());
        drop(first);
        // The persistent lock filename is not a stale-PID sentinel.
        let second = lock_instance(&dir)?;
        drop(second);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
