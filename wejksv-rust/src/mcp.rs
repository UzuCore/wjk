use crate::{
    AppState, instructions,
    state::trunc,
    translation_workflow::{self, WorkflowKind},
};

struct McpCallGuard {
    state: Arc<AppState>,
    session_id: String,
    request: String,
    replay_id: Option<String>,
}

impl Drop for McpCallGuard {
    fn drop(&mut self) {
        if let Some(id) = &self.replay_id {
            self.state.replay.finish(id, None);
        }
        self.state
            .mcp_sessions
            .end_call(&self.session_id, &self.request);
    }
}
use crate::replay::{Lease, ReplayBody, ResumeError};
use crate::state::SessionError;
use anyhow::{Context, Result, bail};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    convert::Infallible,
    fmt::Write as _,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];

fn json_error(status: StatusCode, code: i64, message: &str) -> Response {
    (
        status,
        Json(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {"code": code, "message": message}
        })),
    )
        .into_response()
}

#[derive(Clone)]
struct AuthContext {
    owner: String,
    token_hash: Option<String>,
}

impl AuthContext {
    fn active(&self, state: &AppState) -> bool {
        match (&self.token_hash, &state.oauth) {
            (Some(hash), Some(oauth)) => oauth.access_owner(hash).as_ref() == Some(&self.owner),
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(Clone)]
struct CallContext {
    auth: AuthContext,
    cancelled: Arc<AtomicBool>,
}

impl CallContext {
    fn active(&self, state: &AppState) -> bool {
        !self.cancelled.load(Ordering::Acquire) && self.auth.active(state)
    }
    fn check(&self, state: &AppState) -> Result<()> {
        if !self.active(state) {
            bail!("request cancelled or authorization expired");
        }
        Ok(())
    }
}

fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<AuthContext, Response> {
    let Some(oauth) = state.oauth.as_ref() else {
        return Ok(AuthContext {
            owner: String::new(),
            token_hash: None,
        });
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !oauth.allowed_host(host) {
        return Err(StatusCode::MISDIRECTED_REQUEST.into_response());
    }
    let access = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if let Some(access) = access {
        let digest = crate::storage::sha256(access.as_bytes());
        if let Some(owner) = oauth.access_owner(&digest) {
            return Ok(AuthContext {
                owner,
                token_hash: Some(digest),
            });
        }
    }
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    let metadata = format!("{}/.well-known/oauth-protected-resource/wjk", oauth.issuer);
    if let Ok(value) = format!("Bearer resource_metadata=\"{metadata}\"").parse() {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    Err(response)
}

fn session_error(error: SessionError) -> Response {
    match error {
        SessionError::Missing => json_error(StatusCode::NOT_FOUND, -32001, "Session not found"),
        SessionError::Protocol => json_error(
            StatusCode::BAD_REQUEST,
            -32000,
            "Mcp-Protocol-Version does not match initialized session",
        ),
        SessionError::Conflict => {
            json_error(StatusCode::CONFLICT, -32000, "Request ID is already active")
        }
        SessionError::Capacity | SessionError::Draining => json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            -32002,
            "MCP session or call capacity unavailable",
        ),
    }
}

fn protocol_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("mcp-protocol-version")
        .and_then(|value| value.to_str().ok())
}

fn request_key(id: &Value) -> Option<String> {
    if !id.is_string() && !id.is_number() {
        return None;
    }
    let key = id.to_string();
    (key.len() <= 1024).then_some(key)
}

fn header_contains(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|part| part.eq_ignore_ascii_case(expected))
        })
}

fn validate_post_headers(headers: &HeaderMap) -> Option<Response> {
    if !header_contains(headers, header::ACCEPT, "application/json")
        || !header_contains(headers, header::ACCEPT, "text/event-stream")
    {
        return Some(json_error(
            StatusCode::NOT_ACCEPTABLE,
            -32000,
            "Not Acceptable: client must accept application/json and text/event-stream",
        ));
    }
    None
}

fn validate_protocol_header(headers: &HeaderMap) -> Option<Response> {
    if headers.contains_key("mcp-protocol-version") && protocol_header(headers).is_none() {
        return Some(json_error(
            StatusCode::BAD_REQUEST,
            -32000,
            "Invalid MCP protocol header",
        ));
    }
    let protocol = protocol_header(headers)?;
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&protocol) {
        return None;
    }
    Some(json_error(
        StatusCode::BAD_REQUEST,
        -32000,
        &format!("Bad Request: unsupported MCP protocol version: {protocol}"),
    ))
}

fn requested_protocol(params: &Value) -> &'static str {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .copied()
        .find(|version| Some(*version) == requested)
        .unwrap_or(LATEST_PROTOCOL_VERSION)
}

fn sse_response(
    receiver: mpsc::Receiver<Result<Bytes, Infallible>>,
    session_id: Option<&str>,
) -> Response {
    sse_response_with_lease(receiver, session_id, None)
}

fn sse_response_with_lease(
    receiver: mpsc::Receiver<Result<Bytes, Infallible>>,
    session_id: Option<&str>,
    lease: Option<Lease>,
) -> Response {
    let mut response = Response::new(Body::from_stream(ReplayBody::new(receiver, lease)));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    if let Some(session_id) = session_id {
        headers.insert("mcp-session-id", session_id.parse().unwrap());
    }
    response
}

fn sse_event(value: &impl Serialize) -> Bytes {
    let mut event = b"event: message\ndata: ".to_vec();
    serde_json::to_writer(&mut event, value).expect("serializing MCP response into memory");
    event.extend_from_slice(b"\n\n");
    Bytes::from(event)
}

#[derive(Serialize)]
struct ToolListResponse<'a> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: &'a RawValue,
}

pub(crate) struct ToolCatalog {
    descriptors: Vec<Value>,
    list_result: Box<RawValue>,
}

impl ToolCatalog {
    pub fn new(mode: &str, profile: crate::config::WorkProfile) -> Result<Self> {
        let descriptors = tool_descriptors(mode, profile);
        #[derive(Serialize)]
        struct List<'a> {
            tools: &'a [Value],
        }
        let list_result = serde_json::value::to_raw_value(&List {
            tools: &descriptors,
        })?;
        Ok(Self {
            descriptors,
            list_result,
        })
    }

    pub fn descriptors(&self) -> &[Value] {
        &self.descriptors
    }

    fn list_event(&self, id: &Value) -> Bytes {
        sse_event(&ToolListResponse {
            jsonrpc: "2.0",
            id,
            result: &self.list_result,
        })
    }
}

pub async fn get_endpoint(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let auth = match authenticate(&state, &headers) {
        Ok(auth) => auth,
        Err(response) => return response,
    };
    if !header_contains(&headers, header::ACCEPT, "text/event-stream") {
        return json_error(
            StatusCode::NOT_ACCEPTABLE,
            -32000,
            "Not Acceptable: client must accept text/event-stream",
        );
    }
    if let Some(response) = validate_protocol_header(&headers) {
        return response;
    }
    let Some(session_id) = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            -32000,
            "Bad Request: Mcp-Session-Id header is required",
        );
    };
    if let Some(cursor) = headers.get("last-event-id") {
        let version =
            match state
                .mcp_sessions
                .touch(session_id, &auth.owner, protocol_header(&headers))
            {
                Ok(version) => version,
                Err(error) => return session_error(error),
            };
        if version != LATEST_PROTOCOL_VERSION {
            return json_error(
                StatusCode::NOT_FOUND,
                -32001,
                "SSE resume cursor unavailable",
            );
        }
        let Some(cursor) = cursor.to_str().ok() else {
            return json_error(StatusCode::BAD_REQUEST, -32600, "Invalid SSE resume cursor");
        };
        let (sender, receiver) = mpsc::channel(2);
        return match state.replay.resume(session_id, &auth.owner, cursor, sender) {
            Ok(lease) => sse_response_with_lease(receiver, Some(session_id), Some(lease)),
            Err(ResumeError::Missing) => json_error(
                StatusCode::NOT_FOUND,
                -32001,
                "SSE resume cursor unavailable; inspect request outcome before retrying",
            ),
            Err(ResumeError::Conflict) => json_error(
                StatusCode::CONFLICT,
                -32000,
                "SSE response stream is still connected",
            ),
        };
    }
    let (sender, receiver) = mpsc::channel(8);
    match state.mcp_sessions.attach_sse(
        session_id,
        &auth.owner,
        protocol_header(&headers),
        sender.clone(),
    ) {
        crate::state::AttachSseResult::Attached(mut lifetime) => {
            let stream_session = session_id.to_owned();
            tokio::spawn(async move {
                let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
                heartbeat.tick().await; // do not send an initial event to old clients
                loop {
                    tokio::select! {
                        _ = sender.closed() => break,
                        _ = lifetime.changed() => break,
                        _ = heartbeat.tick() => {
                            if !auth.active(&state) { break; }
                            let _ = sender.try_send(Ok(Bytes::from_static(b": keep-alive\n\n")));
                        }
                    }
                }
                state.mcp_sessions.detach_sse(&stream_session, &sender);
            });
            sse_response(receiver, Some(session_id))
        }
        crate::state::AttachSseResult::Conflict => json_error(
            StatusCode::CONFLICT,
            -32000,
            "Conflict: session already has an active SSE stream",
        ),
        crate::state::AttachSseResult::Missing => session_error(SessionError::Missing),
        crate::state::AttachSseResult::Protocol => session_error(SessionError::Protocol),
        crate::state::AttachSseResult::Draining => session_error(SessionError::Draining),
    }
}

pub async fn endpoint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let auth = match authenticate(&state, &headers) {
        Ok(auth) => auth,
        Err(response) => return response,
    };
    if let Some(response) = validate_post_headers(&headers) {
        return response;
    }
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    state.connections.record("127.0.0.1", agent);
    let Some(object) = body.as_object() else {
        return json_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request");
    };
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str).unwrap_or("");
    if method.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request");
    }
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    let is_initialize = method == "initialize";
    let mut response_session = None;
    let negotiated_protocol;
    if is_initialize {
        if headers.contains_key("mcp-session-id") {
            return json_error(
                StatusCode::BAD_REQUEST,
                -32000,
                "Bad Request: initialize must not include Mcp-Session-Id",
            );
        }
        negotiated_protocol = requested_protocol(&params);
    } else {
        if let Some(response) = validate_protocol_header(&headers) {
            return response;
        }
        let Some(session_id) = headers
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        else {
            return json_error(
                StatusCode::BAD_REQUEST,
                -32000,
                "Bad Request: Mcp-Session-Id header is required",
            );
        };
        let protocol =
            match state
                .mcp_sessions
                .touch(session_id, &auth.owner, protocol_header(&headers))
            {
                Ok(protocol) => protocol,
                Err(error) => return session_error(error),
            };
        negotiated_protocol = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .find(|version| *version == protocol)
            .unwrap_or(LATEST_PROTOCOL_VERSION);
        response_session = Some(session_id.to_string());
    }
    if body["jsonrpc"] != "2.0" {
        return json_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request");
    }
    if method.starts_with("notifications/") {
        if object.contains_key("id") {
            return json_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request");
        }
        if method == "notifications/cancelled" {
            let Some(key) = params.get("requestId").and_then(request_key) else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    -32602,
                    "Invalid cancellation request ID",
                );
            };
            if let Some(session) = &response_session
                && let Err(error) =
                    state
                        .mcp_sessions
                        .cancel(session, &auth.owner, protocol_header(&headers), &key)
            {
                return session_error(error);
            }
            if let Some(session) = &response_session {
                state.replay.cancel(session, &key);
            }
        }
        return StatusCode::ACCEPTED.into_response();
    }
    let Some(key) = request_key(&id) else {
        return json_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request");
    };
    let response_session = if is_initialize {
        let Some(session_id) = state.mcp_sessions.create(negotiated_protocol, &auth.owner) else {
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                -32002,
                "MCP session capacity is full; retry after an existing call or stream closes",
            );
        };
        Some(session_id)
    } else {
        response_session
    };
    let call_session = response_session.clone().unwrap();
    let cancelled = match state.mcp_sessions.begin_call(
        &call_session,
        &auth.owner,
        if is_initialize {
            None
        } else {
            protocol_header(&headers)
        },
        &key,
    ) {
        Ok(cancelled) => cancelled,
        Err(error) => {
            if is_initialize {
                let _ = state.mcp_sessions.close(&call_session, &auth.owner, None);
            }
            return session_error(error);
        }
    };
    let ctx = CallContext { auth, cancelled };
    let (sender, receiver) = mpsc::channel(2);
    let reserved = if negotiated_protocol == LATEST_PROTOCOL_VERSION && method == "tools/call" {
        state
            .replay
            .reserve(&call_session, &ctx.auth.owner, &key, sender.clone())
    } else {
        None
    };
    let (replay_id, lease) = match reserved {
        Some((id, lease)) => (Some(id), Some(lease)),
        None => (None, None),
    };
    let protocol = negotiated_protocol.to_string();
    let method = method.to_string();
    tokio::spawn(async move {
        let mut call_guard = McpCallGuard {
            state: state.clone(),
            session_id: call_session,
            request: key,
            replay_id,
        };
        if !ctx.active(&state) {
            return;
        }
        let response_event = if method == "tools/list" {
            state.tool_catalog.list_event(&id)
        } else {
            let response = match dispatch(&state, &method, params, &protocol, &ctx).await {
                Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                Err(error) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":error.to_string()}})
                }
            };
            sse_event(&response)
        };
        if let Some(id) = call_guard.replay_id.take() {
            state
                .replay
                .finish(&id, ctx.active(&state).then_some(response_event));
        } else if ctx.active(&state) {
            let _ = sender.send(Ok(response_event)).await;
        }
    });
    sse_response_with_lease(receiver, response_session.as_deref(), lease)
}

pub async fn delete_endpoint(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let auth = match authenticate(&state, &headers) {
        Ok(auth) => auth,
        Err(response) => return response,
    };
    if let Some(response) = validate_protocol_header(&headers) {
        return response;
    }
    let Some(session_id) = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            -32000,
            "Bad Request: Mcp-Session-Id header is required",
        );
    };
    if let Err(error) = state
        .mcp_sessions
        .close(session_id, &auth.owner, protocol_header(&headers))
    {
        return session_error(error);
    }
    state.replay.remove_session(session_id);
    StatusCode::OK.into_response()
}

async fn dispatch(
    state: &Arc<AppState>,
    method: &str,
    params: Value,
    protocol_version: &str,
    ctx: &CallContext,
) -> Result<Value> {
    ctx.check(state)?;
    match method {
        "initialize" => {
            let base = match state.paths.require_read(&state.paths.base).and_then(|_| {
                state
                    .paths
                    .instruction_context(std::slice::from_ref(&state.paths.base))
            }) {
                Ok(value) => value,
                Err(error)
                    if crate::tool_error::kind(&error)
                        == Some(crate::tool_error::ToolErrorKind::InvalidInput) =>
                {
                    json!({"found":false})
                }
                Err(error) => return Err(error),
            };
            let mut text = instructions::authority(&state.tool_mode)?;
            if base["found"].as_bool() == Some(true) {
                let rendered = base["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| {
                        format!(
                            "--- {} ---\n{}",
                            f["path"].as_str().unwrap_or(""),
                            f["content"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let _ = write!(
                    text,
                    "\n\nAGENTS.md for the default path (digest {}):\n{}",
                    base["digest"].as_str().unwrap_or(""),
                    rendered
                );
            }
            Ok(
                json!({"protocolVersion":protocol_version,"capabilities":{"tools":{}},"serverInfo":{"name":"wejksv","title":"wejksv","version":crate::VERSION},"instructions":text}),
            )
        }
        "ping" => Ok(json!({})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let meta = params.get("_meta");
            call_tool(state, name, args, meta, ctx).await
        }
        _ => bail!("Method not found: {method}"),
    }
}

fn annotation(read: bool, destructive: bool, open: bool) -> Value {
    json!({"readOnlyHint":read,"destructiveHint":destructive,"openWorldHint":open})
}
fn obj(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required})
}

fn output_obj(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": true
    })
}

fn transfer_output() -> Value {
    let row = output_obj(
        json!({
            "transfer_id":{"type":"string"}, "request_id":{"type":"string"},
            "status":{"type":"string"}, "finished":{"type":"boolean"},
            "cancel_requested":{"type":"boolean"}, "cancellable":{"type":"boolean"},
            "total_bytes":{"type":"integer"}, "copied_bytes":{"type":"integer"},
            "total_files":{"type":"integer"}, "copied_files":{"type":"integer"}
        }),
        &[
            "transfer_id",
            "status",
            "finished",
            "total_bytes",
            "copied_bytes",
        ],
    );
    json!({"type":"object","anyOf":[row.clone(),output_obj(json!({"transfers":{"type":"array","items":row}}),&["transfers"]),output_obj(json!({"pending":{"type":"boolean"},"storage_available":{"type":"boolean"}}),&["pending","storage_available"])]})
}

fn output_nullable(ty: &str) -> Value {
    json!({"anyOf":[{"type":ty},{"type":"null"}]})
}

fn process_output(include_output: bool) -> Value {
    let mut properties = json!({
        "process_id":{"type":"string"},
        "command":{"type":"string"},
        "cwd":{"type":"string"},
        "pid":{"type":"integer"},
        "status":{"type":"string","enum":["running","completed","failed","stopped","timed_out"]},
        "return_code":output_nullable("integer"),
        "started_at":{"type":"integer"},
        "ended_at":output_nullable("integer"),
        "stdin_open":{"type":"boolean"},
        "stdin_bytes_written":{"type":"integer"},
        "stdin_write_complete":{"type":"boolean"},
        "stdin_error":{"type":"string"}
    });
    let mut required = vec![
        "process_id",
        "command",
        "cwd",
        "pid",
        "status",
        "return_code",
        "started_at",
        "ended_at",
    ];
    if include_output {
        let object = properties.as_object_mut().unwrap();
        object.insert("output".into(), json!({"type":"string"}));
        object.insert("output_cursor".into(), output_nullable("integer"));
        object.insert("next_output_cursor".into(), json!({"type":"integer"}));
        object.insert("output_dropped_chars".into(), json!({"type":"integer"}));
        object.insert("output_truncated".into(), json!({"type":"boolean"}));
        object.insert("output_artifact_path".into(), output_nullable("string"));
        required.extend([
            "output",
            "output_cursor",
            "next_output_cursor",
            "output_dropped_chars",
            "output_truncated",
            "output_artifact_path",
        ]);
    }
    output_obj(properties, &required)
}

fn command_output() -> Value {
    output_obj(
        json!({
            "cwd":{"type":"string"},
            "command":{"type":"string"},
            "return_code":output_nullable("integer"),
            "timed_out":{"type":"boolean"},
            "duration_ms":{"type":"integer"},
            "stdout":{"type":"string"},
            "stderr":{"type":"string"},
            "stdout_chars":{"type":"integer"},
            "stderr_chars":{"type":"integer"},
            "returned_output_chars":{"type":"integer"},
            "stdout_truncated":{"type":"boolean"},
            "stderr_truncated":{"type":"boolean"},
            "stdout_omitted_chars":{"type":"integer"},
            "stderr_omitted_chars":{"type":"integer"},
            "output_truncated":{"type":"boolean"},
            "output_compressed":{"type":"boolean"},
            "stdout_artifact_path":output_nullable("string"),
            "stderr_artifact_path":output_nullable("string")
        }),
        &[
            "cwd",
            "command",
            "return_code",
            "timed_out",
            "duration_ms",
            "stdout",
            "stderr",
            "stdout_chars",
            "stderr_chars",
            "returned_output_chars",
            "stdout_truncated",
            "stderr_truncated",
            "stdout_omitted_chars",
            "stderr_omitted_chars",
            "output_truncated",
            "output_compressed",
            "stdout_artifact_path",
            "stderr_artifact_path",
        ],
    )
}

fn workflow_output() -> Value {
    output_obj(
        json!({
            "workflow":{"type":"string","enum":["translation","translation_review"]},
            "ledger_path":{"type":"string"},
            "source_path":{"type":"string"},
            "target_path":{"type":"string"},
            "completed_through":{"type":"integer"},
            "next_line":{"type":"integer"},
            "total_lines":{"type":"integer"},
            "batches_completed":{"type":"integer"},
            "changed_lines":{"type":"integer"},
            "done":{"type":"boolean"},
            "pending":{"anyOf":[{"type":"object"},{"type":"null"}]},
            "committed":{"type":"object"},
            "last_commit":{"anyOf":[{"type":"object"},{"type":"null"}]},
            "recovered_transaction":{"type":"boolean"}
        }),
        &[
            "workflow",
            "ledger_path",
            "completed_through",
            "next_line",
            "total_lines",
            "batches_completed",
            "changed_lines",
            "done",
            "pending",
            "recovered_transaction",
        ],
    )
}

fn tool_title(name: &str) -> &'static str {
    match name {
        "server_status" => "Server status",
        "list_roots" => "List filesystem roots",
        "open_workspace" => "Open workspace",
        "project_instructions" => "Project instructions",
        "list_directory" => "List directory",
        "read_text_file" => "Read text file",
        "read_text_files" => "Read text files",
        "workflow_inspect" => "Inspect guarded workflow",
        "workflow_apply" => "Apply guarded workflow",
        "apply_patch" => "Apply patch",
        "undo_edit" => "Undo edit",
        "search_files" => "Search files",
        "search_files_batch" => "Search files batch",
        "show_changes" => "Show changes",
        "repo_map" => "Repository map",
        "repo_symbols" => "Find project declarations",
        "project_profile" => "Project profile",
        "detect_test_commands" => "Detect verification commands",
        "git_status" => "Structured Git status",
        "git_diff" => "Scoped Git diff",
        "file_info" => "File metadata and SHA256",
        "workspace_doctor" => "Workspace diagnostics",
        "task_plan" => "Durable task plan and checkpoints",
        "desktop_control" => "Windows desktop control",
        "browser_control" => "Isolated Chromium browser control",
        "inspect_document" => "Read document text",
        "document_operation" => "Create derived documents and previews",
        "system_control" => "Opt-in Windows system tools",
        "project_review" => "Project snapshot, review and safe diagnostics",
        "resumable_copy" => "Resumable verified file copy",
        "translation_batch" => "Translate line batch",
        "translation_review_batch" => "Review translation batch",
        "path_operation" => "Manage path",
        "exec_command" => "Execute command",
        "process_control" => "Control process",
        "write_text_file" => "Write text file",
        "replace_text" => "Replace text",
        "make_directory" => "Create directory",
        "move_path" => "Move path",
        "copy_path" => "Copy path",
        "delete_path" => "Delete path",
        "run_command" => "Run command",
        "start_process" => "Start process",
        "process_status" => "Process status",
        "list_processes" => "List processes",
        "stop_process" => "Stop process",
        _ => "WebJK tool",
    }
}

fn tool_output_schema(name: &str) -> Value {
    let directory_entry = json!({
        "type":"object",
        "properties":{
            "name":{"type":"string"},
            "path":{"type":"string"},
            "type":{"type":"string"},
            "size":output_nullable("integer"),
            "modified_at":output_nullable("integer")
        },
        "required":["name","path","type","size","modified_at"],
        "additionalProperties":false
    });
    let read_result = output_obj(
        json!({
            "path":{"type":"string"},
            "content":{"type":"string"},
            "start_line":{"type":"integer"},
            "start_char":{"type":"integer"},
            "returned_lines":{"type":"integer"},
            "returned_chars":{"type":"integer"},
            "total_lines":{"type":"integer"},
            "truncated":{"type":"boolean"},
            "next_start_line":output_nullable("integer"),
            "next_start_char":output_nullable("integer"),
            "content_sha256":{"type":"string"},
            "file_sha256":{"type":"string"},
            "encoding":{"type":"string"},
            "size":{"type":"integer"}
        }),
        &[
            "path",
            "content",
            "start_line",
            "start_char",
            "returned_lines",
            "returned_chars",
            "total_lines",
            "truncated",
            "next_start_line",
            "next_start_char",
            "content_sha256",
            "size",
        ],
    );
    let search_result = output_obj(
        json!({
            "path":{"type":"string"},
            "query":{"type":"string"},
            "engine":{"type":"string","const":"rg"},
            "count":{"type":"integer"},
            "matches":{"type":"array","items":{"type":"string"}},
            "structured_matches":{"type":"array","items":{"type":"object"}},
            "returned_chars":{"type":"integer"},
            "truncated":{"type":"boolean"},
            "skipped_windows_reserved":{"type":"boolean"},
            "skipped_inaccessible":{"type":"boolean"},
            "warning":{"type":"string"}
        }),
        &[
            "path",
            "query",
            "engine",
            "count",
            "matches",
            "returned_chars",
            "truncated",
        ],
    );
    match name {
        "server_status" => output_obj(
            json!({
                "ok":{"type":"boolean"},"name":{"type":"string"},"version":{"type":"string"},
                "tool_mode":{"type":"string"},"tool_count":{"type":"integer"},"limits":{"type":"object"},
                "child_environment":{"type":"string"},"running_processes":{"type":"integer"},
                "mcp_sessions":{"type":"integer"},"oauth_enabled":{"type":"boolean"},
                "diagnostic_errors":{"type":"integer"},"diagnostic_warnings":{"type":"integer"}
            }),
            &[
                "ok",
                "name",
                "version",
                "tool_mode",
                "tool_count",
                "limits",
                "child_environment",
                "running_processes",
                "mcp_sessions",
                "oauth_enabled",
                "diagnostic_errors",
                "diagnostic_warnings",
            ],
        ),
        "list_roots" => output_obj(
            json!({"roots":{"type":"array","items":{"type":"string"}}}),
            &["roots"],
        ),
        "open_workspace" => output_obj(
            json!({
                "workspace_id":{"type":"string"},"root":{"type":"string"},
                "path_prefix":{"type":"string"},"reused":{"type":"boolean"},
                "expires_after_seconds":{"type":"integer"},"instructions":{"type":"object"},
                "first_page":{
                    "type":"object",
                    "properties":{
                        "path":{"type":"string"},
                        "entries":{"type":"array","items":{"type":"string"}},
                        "entry_format":{"type":"string","const":"names"},
                        "returned":{"type":"integer"},
                        "total":{"type":"integer"},
                        "truncated":{"type":"boolean"},
                        "next_cursor":output_nullable("string")
                    },
                    "required":["path","entries","entry_format","returned","total","truncated","next_cursor"]
                }
            }),
            &[
                "workspace_id",
                "root",
                "path_prefix",
                "reused",
                "expires_after_seconds",
                "instructions",
            ],
        ),
        "project_instructions" => output_obj(
            json!({
                "found":{"type":"boolean"},"applies_to":{"type":"array","items":{"type":"string"}},
                "files":{"type":"array","items":{"oneOf":[{"type":"string"},{"type":"object"}]}},
                "digest":{"type":"string"},"truncated":{"type":"boolean"},
                "content_included":{"type":"boolean"},"precedence":{"type":"string"},
                "unchanged":{"type":"boolean"}
            }),
            &[
                "found",
                "files",
                "digest",
                "truncated",
                "content_included",
                "unchanged",
            ],
        ),
        "list_directory" => output_obj(
            json!({
                "path":{"type":"string"},
                "entries":{"type":"array","items":{"oneOf":[{"type":"string"},directory_entry]}},
                "entry_format":{"type":"string","enum":["names","full"]},
                "listing_sha256":{"type":"string"},
                "snapshot_id":{"type":"string"},
                "snapshot_expires_in_seconds":{"type":"integer"},
                "snapshot_metadata_live":{"type":"boolean"},
                "returned":{"type":"integer"},
                "total":{"type":"integer"},
                "truncated":{"type":"boolean"},
                "next_cursor":output_nullable("string")
            }),
            &[
                "path",
                "entries",
                "entry_format",
                "returned",
                "total",
                "truncated",
                "next_cursor",
            ],
        ),
        "read_text_file" => read_result,
        "workflow_inspect" => json!({"type":"object","anyOf":[output_obj(
            json!({
                "status":{"type":"string","const":"READY"},
                "workflow_id":{"type":"string"},"root":{"type":"string"},
                "instruction_digest":{"type":"string"},"target_hashes":{"type":"object"},
                "verification_commands":{"type":"array","items":{"type":"string"}},
                "evidence":{"type":"array","items":{"type":"object"}},
                "expires_in_seconds":{"type":"integer"}
            }),
            &[
                "status",
                "workflow_id",
                "root",
                "instruction_digest",
                "target_hashes",
                "verification_commands",
                "evidence",
                "expires_in_seconds",
            ],
        ),output_obj(json!({
            "workflow_id":{"type":"string"},"root":{"type":"string"},"status":{"type":"string"},
            "durable_status":{"type":"string"},"phase":{"type":"string"},"active":{"type":"boolean"},
            "expired":{"type":"boolean"},"finished":{"type":"boolean"},"total_steps":{"type":"integer"},
            "completed_steps":{"type":"integer"},"verification_steps":{"type":"array","items":{"type":"object"}},
            "requires_review":{"type":"boolean"}
        }),&["workflow_id","root","status","phase","active","total_steps","completed_steps","verification_steps","requires_review","finished"]),
        output_obj(json!({"workflows":{"type":"array","items":{"type":"object"}},"listing_sha256":{"type":"string"},
            "next_cursor":output_nullable("integer"),"truncated":{"type":"boolean"},"read_only":{"type":"boolean"}}),
            &["workflows","listing_sha256","next_cursor","truncated","read_only"])]}),
        "workflow_apply" => output_obj(
            json!({
                "status":{"type":"string"},"workflow_id":{"type":"string"},
                "request_id":{"type":"string"},"file_count":{"type":"integer"},
                "additions":{"type":"integer"},"removals":{"type":"integer"},
                "files":{"type":"array","items":{"type":"object"}},
                "undo_id":output_nullable("string"),"undo_available":{"type":"boolean"},
                "verification":{"type":"array","items":{"type":"object"}},
                "verification_skipped":{"type":"boolean"},"replayed":{"type":"boolean"}
            }),
            &[
                "status",
                "workflow_id",
                "request_id",
                "file_count",
                "additions",
                "removals",
                "files",
                "undo_id",
                "undo_available",
                "verification",
                "verification_skipped",
                "replayed",
            ],
        ),
        "read_text_files" | "search_files_batch" => output_obj(
            json!({
                "requested":{"type":"integer"},"completed":{"type":"integer"},
                "succeeded":{"type":"integer"},"errors":{"type":"integer"},
                "returned_chars":{"type":"integer"},"truncated":{"type":"boolean"},
                "next_request_index":output_nullable("integer"),
                "results":{"type":"array","items":{"type":"object"}}
            }),
            &[
                "requested",
                "completed",
                "succeeded",
                "errors",
                "returned_chars",
                "truncated",
                "next_request_index",
                "results",
            ],
        ),
        "apply_patch" => output_obj(
            json!({
                "status":{"type":"string","enum":["applied","preview"]},"file_count":{"type":"integer"},
                "preview_images":{"type":"array","items":{"type":"object"}},
                "additions":{"type":"integer"},"removals":{"type":"integer"},
                "files":{"type":"array","items":{"type":"object","properties":{
                    "path":{"type":"string"},"previous_path":output_nullable("string"),
                    "operation":{"type":"string"},"additions":{"type":"integer"},"removals":{"type":"integer"}
                },"required":["path","previous_path","operation","additions","removals"],"additionalProperties":false}},
                "undo_id":output_nullable("string"),"undo_available":{"type":"boolean"}
            }),
            &[
                "status",
                "file_count",
                "additions",
                "removals",
                "files",
                "undo_id",
                "undo_available",
            ],
        ),
        "undo_edit" => output_obj(
            json!({
                "undone":{"type":"string"},"created_at":{"type":"integer"},
                "file_count":{"type":"integer"},"files":{"type":"array","items":{"type":"string"}}
            }),
            &["undone", "created_at", "file_count", "files"],
        ),
        "search_files" => json!({"type":"object","anyOf":[search_result,
            output_obj(json!({"search_id":{"type":"string"},"status":{"type":"string"},"running":{"type":"boolean"},"available":{"type":"integer"},"cursor":{"type":"integer"},"next_cursor":{"type":"integer"},"has_more":{"type":"boolean"},"count":{"type":"integer"},"matches":{"type":"array","items":{"type":"string"}},"structured_matches":{"type":"array","items":{"type":"object"}},"returned_chars":{"type":"integer"},"search_truncated":{"type":"boolean"},"query":{"type":"string"},"path":{"type":"string"},"error":{"type":"string"},"warning":{"type":"string"}}),&["search_id","status","running","available","next_cursor","matches","structured_matches"]),
            output_obj(json!({"search_sessions":{"type":"array","items":{"type":"object"}}}),&["search_sessions"]),
            output_obj(json!({"search_id":{"type":"string"},"closed":{"type":"boolean"},"termination_requested":{"type":"boolean"}}),&["search_id","closed","termination_requested"])
        ]}),
        "show_changes" => output_obj(
            json!({
                "repo_root":{"type":"string"},"status":{"type":"string"},"stat":{"type":"string"},
                "unstaged_diff":{"type":"string"},"staged_diff":{"type":"string"},"truncated":{"type":"boolean"}
            }),
            &[
                "repo_root",
                "status",
                "stat",
                "unstaged_diff",
                "staged_diff",
                "truncated",
            ],
        ),
        "repo_map" | "repo_symbols" | "project_profile" | "detect_test_commands" => output_obj(
            json!({"root":{"type":"string"},"view":{"type":"string"},
                "analysis_kind":{"type":"string"},"visited_entries":{"type":"integer"},
                "manifests":{"type":"array","items":{"type":"string"}},
                "languages":{"type":"object"},"file_samples":{"type":"array","items":{"type":"object"}},
                "symbols":{"type":"array","items":{"type":"object"}},
                "references":{"type":"array","items":{"type":"object"}},
                "syntax":{"type":"object"},"tree":{"type":"object"},
                "dependency_analysis":{"type":"object"},
                "commands":{"type":"array","items":{"type":"object"}},
                "truncated":{"type":"boolean"},"scan_truncated":{"type":"boolean"}}),
            &[
                "root",
                "view",
                "analysis_kind",
                "visited_entries",
                "truncated",
                "scan_truncated",
            ],
        ),
        "git_status" => output_obj(
            json!({"repo_root":{"type":"string"},"scope":{"type":"string"},"status_sha256":{"type":"string"},
                "total":{"type":"integer"},"cursor":{"type":"integer"},"next_cursor":output_nullable("integer"),
                "entries":{"type":"array","items":{"type":"object"}},"staged":{"type":"integer"},
                "unstaged":{"type":"integer"},"untracked":{"type":"integer"},"conflicted":{"type":"integer"},
                "truncated":{"type":"boolean"}}),
            &[
                "repo_root",
                "scope",
                "status_sha256",
                "total",
                "cursor",
                "next_cursor",
                "entries",
                "truncated",
            ],
        ),
        "git_diff" => output_obj(
            json!({"repo_root":{"type":"string"},"scope":{"type":"string"},"diff_mode":{"type":"string"},
                "staged_diff":{"type":"string"},"unstaged_diff":{"type":"string"},"truncated":{"type":"boolean"},
                "staged_truncated":{"type":"boolean"},"unstaged_truncated":{"type":"boolean"}}),
            &[
                "repo_root",
                "scope",
                "diff_mode",
                "staged_diff",
                "unstaged_diff",
                "truncated",
            ],
        ),
        "file_info" => output_obj(
            json!({"path":{"type":"string"},"type":{"type":"string"},"size":output_nullable("integer"),
                "modified_at":output_nullable("integer"),"created_at":output_nullable("integer"),
                "readonly":{"type":"boolean"},"reparse":{"type":"boolean"},
                "sha256":output_nullable("string"),"hash_bytes":{"type":"integer"}}),
            &[
                "path",
                "type",
                "size",
                "modified_at",
                "created_at",
                "readonly",
                "reparse",
                "sha256",
                "hash_bytes",
            ],
        ),
        "workspace_doctor" => output_obj(
            json!({"root":{"type":"string"},"read_allowed":{"type":"boolean"},"write_policy_allowed":{"type":"boolean"},
                "instruction_digest":{"type":"string"},"instructions_found":{"type":"boolean"},
                "git_on_path":{"type":"boolean"},"conpty_available":{"type":"boolean"},
                "checks_are_read_only":{"type":"boolean"}}),
            &[
                "root",
                "read_allowed",
                "write_policy_allowed",
                "instruction_digest",
                "git_on_path",
                "conpty_available",
                "checks_are_read_only",
            ],
        ),
        "translation_batch" | "translation_review_batch" => workflow_output(),
        "write_text_file" => output_obj(
            json!({"path":{"type":"string"},"bytes_written":{"type":"integer"},"undo_id":output_nullable("string"),"undo_available":{"type":"boolean"}}),
            &["path", "bytes_written", "undo_id", "undo_available"],
        ),
        "replace_text" => output_obj(
            json!({"path":{"type":"string"},"replacements":{"type":"integer"},"undo_id":output_nullable("string"),"undo_available":{"type":"boolean"}}),
            &["path", "replacements", "undo_id", "undo_available"],
        ),
        "make_directory" => output_obj(
            json!({"path":{"type":"string"},"created":{"type":"boolean"}}),
            &["path", "created"],
        ),
        "copy_path" => json!({"type":"object","anyOf":[output_obj(
            json!({"source":{"type":"string"},"destination":{"type":"string"},"copied":{"type":"boolean"}}),
            &["source", "destination", "copied"],
        ),transfer_output()]}),
        "move_path" => json!({"type":"object","anyOf":[output_obj(
            json!({"source":{"type":"string"},"destination":{"type":"string"},"moved":{"type":"boolean"}}),
            &["source", "destination", "moved"],
        ),transfer_output()]}),
        "delete_path" => output_obj(json!({"deleted":{"type":"string"}}), &["deleted"]),
        "path_operation" => json!({
            "type":"object",
            "anyOf":[
                output_obj(json!({"path":{"type":"string"},"created":{"type":"boolean"}}), &["path","created"]),
                output_obj(json!({"source":{"type":"string"},"destination":{"type":"string"},"copied":{"type":"boolean"}}), &["source","destination","copied"]),
                output_obj(json!({"source":{"type":"string"},"destination":{"type":"string"},"moved":{"type":"boolean"}}), &["source","destination","moved"]),
                output_obj(json!({"deleted":{"type":"string"}}), &["deleted"]),
                transfer_output()
            ]
        }),
        "run_command" | "exec_command" => {
            json!({"type":"object","oneOf":[command_output(),process_output(false)]})
        }
        "start_process" | "stop_process" => process_output(false),
        "process_status" => {
            json!({"type":"object","anyOf":[process_output(true),batch_process_output()]})
        }
        "list_processes" => output_obj(
            json!({"processes":{"type":"array","items":process_output(true)}}),
            &["processes"],
        ),
        "process_control" => json!({
            "type":"object",
            "anyOf":[
                output_obj(json!({"processes":{"type":"array","items":process_output(true)}}), &["processes"]),
                process_output(true),
                process_output(false),
                batch_process_output()
            ]
        }),
        "task_plan" => output_obj(
            json!({"plan_id":{"type":"string"},"revision":{"type":"integer"},
            "steps":{"type":"array","items":{"type":"object"}},"checkpoints":{"type":"array","items":{"type":"object"}},
            "plans":{"type":"array","items":{"type":"object"}},"deleted":{"type":"boolean"}}),
            &[],
        ),
        "desktop_control" => output_obj(
            json!({"enabled":{"type":"boolean"},"windows":{"type":"array","items":{"type":"object"}},
            "window_token":{"type":"string"},"accepted":{"type":"boolean"},"window":{"anyOf":[{"type":"object"},{"type":"null"}]},
            "nodes":{"type":"array","items":{"type":"object"}},"monitors":{"type":"array","items":{"type":"object"}},
            "matched":{"type":"boolean"},"timed_out":{"type":"boolean"},"output_path":{"type":"string"},"sha256":{"type":"string"},"saved":{"type":"boolean"}}),
            &[],
        ),
        "browser_control" => output_obj(
            json!({"browser_id":{"type":"string"},"tab_id":{"type":"string"},
            "enabled":{"type":"boolean"},"sessions":{"type":"array","items":{"type":"object"}},
            "tabs":{"type":"array","items":{"type":"object"}},"text":{"type":"string"},"closed":{"type":"boolean"},
            "nodes":{"type":"array","items":{"type":"object"}},"matched":{"type":"boolean"},"timed_out":{"type":"boolean"},
            "completed":{"type":"integer"},"all_completed":{"type":"boolean"},"output_path":{"type":"string"},"sha256":{"type":"string"},"saved":{"type":"boolean"}}),
            &[],
        ),
        "inspect_document" => output_obj(
            json!({"path":{"type":"string"},"format":{"type":"string"},"file_sha256":{"type":"string"},
            "cursor":{"type":"integer"},"next_cursor":output_nullable("integer"),"units":{"type":"array","items":{"type":"object"}},
            "total_captured_units":{"type":"integer"},"returned_chars":{"type":"integer"},"truncated":{"type":"boolean"}}),
            &[
                "path",
                "format",
                "file_sha256",
                "cursor",
                "units",
                "truncated",
            ],
        ),
        "document_operation" => output_obj(
            json!({"output_path":{"type":"string"},"format":{"type":"string"},"bytes":{"type":"integer"},
                "sha256":{"type":"string"},"saved":{"type":"boolean"},"originals_untouched":{"type":"boolean"}}),
            &["output_path", "sha256", "saved"],
        ),
        "system_control" => output_obj(
            json!({"enabled":{"type":"boolean"},"processes":{"type":"array","items":{"type":"object"}},
                "sha256":{"anyOf":[{"type":"string"},{"type":"null"}]},"written":{"type":"boolean"},"queued":{"type":"boolean"}}),
            &[],
        ),
        "project_review" => output_obj(
            json!({"snapshot_sha256":{"type":"string"},"findings":{"type":"array","items":{"type":"object"}},
                "skills":{"type":"array","items":{"type":"object"}},"metrics":{"type":"object"},
                "truncated":{"type":"boolean"},"read_only":{"type":"boolean"}}),
            &["read_only"],
        ),
        "resumable_copy" => output_obj(
            json!({"pending":{"type":"boolean"},"storage_available":{"type":"boolean"},
            "record":{"type":"object"},"copied":{"type":"boolean"},"resumed":{"type":"boolean"},"reused_prefix_bytes":{"type":"integer"},
            "sha256":{"type":"string"},"destination":{"type":"string"}}),
            &[],
        ),
        _ => output_obj(json!({}), &[]),
    }
}

fn batch_process_output() -> Value {
    output_obj(
        json!({"results":{"type":"array","items":{"type":"object"}},"returned_chars":{"type":"integer"}}),
        &["results", "returned_chars"],
    )
}

fn descriptor(name: &str, description: &str, input: Value, annotations: Value) -> Value {
    // Shared lifecycle guidance belongs to each transfer entry, not the
    // global initialization instructions.
    let transfer_guidance = if matches!(name, "path_operation" | "copy_path" | "move_path") {
        " Poll to terminal status; cancellation only before publication. Progress is in-memory, ordinary data bytes only. Inspect security_verified/warnings. Durable receipts govern replay. On interruption inspect recovery_status, then recover or acknowledge with recovery_id; recovery restores only missing identity-checked paths, never overwrites/deletes. Acknowledge clears the record, not artifacts. Pending records block internal mutations; supply current instructions_digest when required. No automatic resume or power-loss guarantee."
    } else {
        ""
    };
    json!({
        "name":name,
        "title":tool_title(name),
        "description":format!("{description}{transfer_guidance}"),
        "inputSchema":input,
        "outputSchema":tool_output_schema(name),
        "annotations":annotations
    })
}
fn nullable(ty: &str, default: Value) -> Value {
    json!({"anyOf":[{"type":ty},{"type":"null"}],"default":default})
}

pub fn tool_count(mode: &str) -> usize {
    if mode == "compact" { 24 } else { 43 }
}

const SPECIALIST_NAMES: [&str; 8] = [
    "repo_map",
    "repo_symbols",
    "project_profile",
    "detect_test_commands",
    "git_status",
    "git_diff",
    "file_info",
    "workspace_doctor",
];

fn specialist_properties(name: &str) -> Value {
    let mut props = json!({"path":{"type":"string","minLength":1}});
    match name {
        "repo_map" | "repo_symbols" | "project_profile" | "detect_test_commands" => {
            props["analysis_max_entries"] = json!({"type":"integer","minimum":1,"maximum":50000});
            props["analysis_max_depth"] = json!({"type":"integer","minimum":1,"maximum":16});
            props["analysis_include_generated"] = json!({"type":"boolean","default":false});
            props["max_chars"] =
                json!({"type":"integer","minimum":1000,"maximum":50000,"default":10000});
            if name == "repo_symbols" {
                props["analysis_max_symbols"] = json!({"type":"integer","minimum":1,"maximum":500});
                props["analysis_symbol_query"] = json!({"type":"string","maxLength":128});
                props["analysis_symbol_language"] = json!({"type":"string","maxLength":32});
                add_syntax_options(&mut props);
            }
            if name == "repo_map" {
                add_tree_options(&mut props);
            }
            if name == "project_profile" {
                props["analysis_include_dependencies"] = json!({"type":"boolean","default":false});
            }
            if matches!(name, "project_profile" | "detect_test_commands") {
                props["analysis_command_kind"] =
                    json!({"type":"string","enum":["test","build","check","lint"]});
            }
        }
        "git_status" => {
            props["status_cursor"] = json!({"type":"integer","minimum":0,"default":0});
            props["status_max_entries"] =
                json!({"type":"integer","minimum":1,"maximum":1000,"default":100});
            props["expected_status_sha256"] = json!({"type":"string","maxLength":64});
            props["max_chars"] =
                json!({"type":"integer","minimum":1000,"maximum":50000,"default":10000});
        }
        "git_diff" => {
            props["diff_mode"] =
                json!({"type":"string","enum":["staged","unstaged","both"],"default":"both"});
            props["max_chars"] =
                json!({"type":"integer","minimum":1000,"maximum":200000,"default":20000});
        }
        "file_info" => {
            props["hash_sha256"] = json!({"type":"boolean","default":false,"description":"Stream SHA256 of a regular file up to 128 MiB; no content returned."});
        }
        _ => {}
    }
    props
}

fn add_syntax_options(props: &mut Value) {
    props["analysis_symbol_mode"] =
        json!({"type":"string","enum":["lexical","syntax"],"default":"lexical"});
    props["analysis_include_references"] = json!({"type":"boolean","default":false,"description":"Syntax mode only: unresolved calls/imports/constructors/macros, not semantic references."});
    props["analysis_max_references"] =
        json!({"type":"integer","minimum":1,"maximum":500,"default":100});
}
fn add_tree_options(props: &mut Value) {
    props["analysis_include_tree"] = json!({"type":"boolean","default":false});
    props["analysis_tree_cursor"] =
        json!({"type":"integer","minimum":0,"maximum":50000,"default":0});
    props["analysis_tree_max_rows"] =
        json!({"type":"integer","minimum":1,"maximum":1000,"default":100});
    props["expected_tree_sha256"] = json!({"type":"string","minLength":64,"maxLength":64});
}

fn specialist_description(name: &str) -> &'static str {
    match name {
        "repo_map" => {
            "Bounded repository overview, manifest paths and file samples. Optional analysis_include_tree returns digest-checked metadata pages; continue with analysis_tree_cursor and expected_tree_sha256; digest covers metadata listing, not file contents. Skips generated folders and reparse points."
        }
        "repo_symbols" => {
            "Find declarations by name/language. Default lexical; analysis_symbol_mode=syntax uses in-process concrete syntax trees for Rust, C#, Python, JS and TS/TSX, with spans and scope; optionally include unresolved reference candidates. No semantic resolution or LSP."
        }
        "project_profile" => {
            "Summarize project manifests, languages and reviewable commands. Optional analysis_include_dependencies reports declared Cargo/npm/.NET/Python dependencies and in-scope local manifest candidates without resolving, fetching or executing anything."
        }
        "detect_test_commands" => {
            "Return reviewable test/build/check/lint command candidates and relative working directories, optionally filtered by kind. Does not execute scripts."
        }
        "git_status" => {
            "Return structured staged/unstaged/untracked/conflicted Git entries with rename sources and counts, limited to a literal path. For subsequent pages pass status_cursor and expected_status_sha256; digest covers status rows, not file contents."
        }
        "git_diff" => {
            "Read bounded staged, unstaged or both diffs for a literal repository path. Does not include untracked file contents; no external diff/textconv."
        }
        "file_info" => {
            "Inspect file or directory metadata, with optional streaming SHA256 of a regular file up to 128 MiB. No file content returned."
        }
        "workspace_doctor" => {
            "Check workspace path policy (not actual OS ACL access), instruction digest, Git availability and ConPTY without writes or verification commands."
        }
        _ => unreachable!(),
    }
}

pub fn tool_descriptors(mode: &str, work_profile: crate::config::WorkProfile) -> Vec<Value> {
    let full = mode != "compact";
    let work_limits = work_profile.limits();
    let ro = annotation(true, false, false);
    let write = annotation(false, false, false);
    let destructive = annotation(false, true, false);
    let execute = annotation(false, true, true);
    let mut all = Vec::with_capacity(tool_count(mode));
    if full {
        all.push(descriptor(
            "server_status",
            "Return server status and configured limits.",
            obj(json!({}), &[]),
            ro.clone(),
        ));
        all.push(descriptor(
            "list_roots",
            "List available filesystem roots.",
            obj(json!({}), &[]),
            ro.clone(),
        ));
    }
    let mut workspace_props = json!({
        "path":{"type":"string","minLength":1},
        "first_page_entries":{"anyOf":[{"type":"integer","minimum":1,"maximum":50},{"type":"null"}],"default":null},
        "analyze_project":{"type":"boolean","default":false},
        "analysis_max_entries":{"type":"integer","minimum":1,"maximum":50000},
        "analysis_max_depth":{"type":"integer","minimum":1,"maximum":16},
        "analysis_max_symbols":{"type":"integer","minimum":0,"maximum":500},
        "analysis_max_chars":{"type":"integer","minimum":1000,"maximum":50000},
        "analysis_include_generated":{"type":"boolean","default":false},
        "analysis_symbol_query":{"type":"string","maxLength":128},
        "analysis_symbol_language":{"type":"string","maxLength":32},
        "analysis_include_commands":{"type":"boolean","default":false},
        "analysis_include_dependencies":{"type":"boolean","default":false},
        "analysis_command_kind":{"type":"string","enum":["test","build","check","lint"]}
    });
    add_syntax_options(&mut workspace_props);
    add_tree_options(&mut workspace_props);
    all.push(descriptor(
        "open_workspace",
        "Register one project root for 24 hours while the server runs; return full applicable AGENTS.md and digest. Reuse @workspace_id/ paths until expiry or reported instruction drift. first_page_entries and analyze_project are bounded read-only options; analysis_include_commands adds reviewable command candidates, not execution.",
        obj(workspace_props, &["path"]),
        ro.clone(),
    ));
    if full {
        all.push(descriptor("project_instructions","Read applicable AGENTS.md without a workspace. Reuse instructions_digest until drift; known_digest returns a compact unchanged notice.",obj(json!({"paths":nullable("array",Value::Null),"known_digest":nullable("string",Value::Null)}),&[]),ro.clone()));
    }
    let mut directory_properties = json!({"path":nullable("string",Value::Null),"max_entries":{"type":"integer","default":100,"minimum":1,"maximum":1000},"cursor":nullable("string",Value::Null),"details":{"type":"boolean","default":false}});
    add_directory_options(&mut directory_properties);
    all.push(descriptor("list_directory","List one directory with filters, ordering and membership hash. For stable paging start with snapshot=true, then use snapshot_id and next_cursor without changing captured filters. Names by default; details=true adds live metadata.",obj(directory_properties,&[]),ro.clone()));
    let mut read_properties = json!({"path":{"type":"string"},"start_line":{"type":"integer","default":1},"max_lines":{"type":"integer","default":2000},"max_chars":{"type":"integer","default":20000},"start_char":{"type":"integer","default":0}});
    add_read_options(&mut read_properties);
    all.push(descriptor("read_text_file","Read bounded text. Optional strict encoding, tail_lines and file_hash; on truncated=true continue with next_start_line/next_start_char and expected_file_sha256 to guard content drift.",obj(read_properties,&["path"]),ro.clone()));
    let mut mixed_properties = json!({"kind":{"type":"string","enum":["read","search","list","changes","instructions","project"],"default":"read"},"path":{"type":"string","minLength":1},"start_line":{"type":"integer","default":1,"minimum":1},"max_lines":{"type":"integer","default":500,"minimum":1,"maximum":10000},"max_chars":{"type":"integer","default":10000,"minimum":1000,"maximum":50000},"start_char":{"type":"integer","default":0,"minimum":0},"query":{"type":"string"},"glob":nullable("string",Value::Null),"regex":{"type":"boolean","default":false},"max_results":{"type":"integer","default":100},"max_entries":{"type":"integer","default":50,"minimum":1,"maximum":1000},"cursor":nullable("string",Value::Null),"details":{"type":"boolean","default":false},"known_digest":nullable("string",Value::Null),"analysis_max_entries":{"type":"integer","minimum":1,"maximum":50000},"analysis_max_depth":{"type":"integer","minimum":1,"maximum":16},"analysis_max_symbols":{"type":"integer","minimum":0,"maximum":500},"analysis_include_generated":{"type":"boolean","default":false}});
    for name in SPECIALIST_NAMES {
        mixed_properties["kind"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!(name));
        for (key, value) in specialist_properties(name).as_object().unwrap() {
            mixed_properties
                .as_object_mut()
                .unwrap()
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
    mixed_properties["analysis_include_commands"] = json!({"type":"boolean","default":false});
    mixed_properties["kind"]["enum"]
        .as_array_mut()
        .unwrap()
        .push(json!("document"));
    mixed_properties["document_cursor"] = json!({"type":"integer","minimum":0,"maximum":10000});
    mixed_properties["document_max_units"] = json!({"type":"integer","minimum":1,"maximum":500});
    mixed_properties["expected_document_sha256"] =
        json!({"type":"string","minLength":64,"maxLength":64});
    mixed_properties["kind"]["enum"]
        .as_array_mut()
        .unwrap()
        .push(json!("review"));
    mixed_properties["review_max_files"] = json!({"type":"integer","minimum":1,"maximum":1024});
    mixed_properties["review_max_findings"] = json!({"type":"integer","minimum":1,"maximum":200});
    add_read_options(&mut mixed_properties);
    add_search_options(&mut mixed_properties);
    add_directory_options(&mut mixed_properties);
    all.push(descriptor("read_text_files",&format!("Batch up to {} independent read-only operations, ordered results and shared output budget. Kinds: read/search/list/changes/instructions/project/document/review, repo_map/repo_symbols/project_profile/detect_test_commands, git_status/git_diff/file_info/workspace_doctor. document: document_cursor, document_max_units, expected_document_sha256; no OCR. project: analysis_include_commands yields command candidates, not execution. Syntax declarations/references are not semantic or LSP results. Continue tree pages with analysis_tree_cursor and expected_tree_sha256, Git status with status_cursor and expected_status_sha256; restart on drift. Check truncation and per-item errors.",work_limits.batch_max_items),obj(json!({"requests":{"type":"array","maxItems":work_limits.batch_max_items,"items":obj(mixed_properties,&["path"])},"max_total_chars":{"type":"integer","default":work_limits.batch_default_chars,"minimum":1000,"maximum":work_limits.batch_max_chars}}),&["requests"]),ro.clone()));
    all.push(descriptor("task_plan","Create, read, list and update manual durable plans. create requires path/title/steps/request_id; update/checkpoint/delete require exact expected_revision. Step indices are zero-based. No automatic command execution or resume. Delete requires completed plan and confirm=true.",
        obj(json!({"action":{"type":"string","enum":["create","get","list","update","checkpoint","delete"]},
            "path":{"type":"string"},"title":{"type":"string","maxLength":160},"steps":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"string","maxLength":240}},
            "request_id":{"type":"string","maxLength":128},"plan_id":{"type":"string","maxLength":32},"expected_revision":{"type":"integer","minimum":1},
            "step_index":{"type":"integer","minimum":0,"maximum":31},"step_state":{"type":"string","enum":["pending","running","done","blocked","skipped"]},
            "note":{"type":"string","maxLength":1000},"confirm":{"type":"boolean","default":false}}),&["action"]),write.clone()));
    all.push(descriptor("desktop_control","Opt-in Windows inventory, UI Automation ControlView snapshot, client-only BMP capture, monitor/DPI inventory, condition wait and targeted foreground input. Enable in WebJK extension settings and apply at server startup. Use current window_token. UIA node indices are snapshot-only and values are omitted. Capture requires confirm=true and a new .bmp output_path; no whole-screen fallback. Max 4M pixels/16 MiB; current instruction digest when applicable; metadata, not inline image bytes. All mutations require confirm=true. Pointer coordinates are relative to client area; scroll uses signed notches; drag uses end_x/end_y. Input requires the same foreground window and hit-tested client points; no automatic activation. Verify state and never blindly replay.",
        obj(json!({"action":{"type":"string","enum":["status","list","active","inspect","monitors","uia_tree","capture","wait","focus","minimize","restore","maximize","move_resize","click","mouse_move","scroll","drag","type","key"]},
            "window_token":{"type":"string","maxLength":80},"pid":{"type":"integer","minimum":1},"max_windows":{"type":"integer","minimum":1,"maximum":128},
            "x":{"type":"integer"},"y":{"type":"integer"},"width":{"type":"integer","minimum":64,"maximum":16384},"height":{"type":"integer","minimum":64,"maximum":16384},
            "end_x":{"type":"integer"},"end_y":{"type":"integer"},"button":{"type":"string","enum":["left","right","middle"],"default":"left"},
            "click_count":{"type":"integer","minimum":1,"maximum":2},"notches":{"type":"integer","minimum":-10,"maximum":10},
            "axis":{"type":"string","enum":["vertical","horizontal"]},"condition":{"type":"string","enum":["visible","foreground","minimized","restored","maximized","title_contains","closed"]},
            "title_contains":{"type":"string","maxLength":256},"timeout_ms":{"type":"integer","minimum":100,"maximum":10000},
            "max_nodes":{"type":"integer","minimum":1,"maximum":128},"max_depth":{"type":"integer","minimum":1,"maximum":10},
            "output_path":{"type":"string","description":"New BMP file in an existing writable directory; never overwrite"},
            "instructions_digest":nullable("string",Value::Null),
            "text":{"type":"string","maxLength":2048},"key":{"type":"string","enum":["Enter","Escape","Tab","Backspace","Left","Right","Up","Down"]},
            "confirm":{"type":"boolean","default":false}}),&["action"]),execute.clone()));
    all.push(descriptor("browser_control","Opt-in owned isolated Chrome/Edge automation. Enable in WebJK extension settings and apply at server startup. No attach to existing browser, arbitrary JavaScript or file URLs. Snapshot/ax_tree/wait are bounded read-only actions; editable values are omitted from AX summaries. fill_fields requires confirm=true, exact expected_url and up to eight ordinary text inputs; replace selects text only, no submit request; partial work is not replay-safe. capture requires confirm=true and new PNG output_path; viewport only, current instruction digest when applicable; metadata, not inline image bytes. All changes require confirm=true. Input requires a unique visible CSS selector; no password/OTP/payment fields.",
        obj(json!({"action":{"type":"string","enum":["status","launch","list_tabs","new_tab","navigate","snapshot","ax_tree","wait","click","type","fill_fields","capture","close_tab","close"]},
            "engine":{"type":"string","enum":["chrome","edge"]},"headless":{"type":"boolean","default":true},
            "browser_id":{"type":"string","maxLength":32},"tab_id":{"type":"string","maxLength":128},"url":{"type":"string","maxLength":4096},
            "selector":{"type":"string","maxLength":1024},"text":{"type":"string","maxLength":8192},
            "condition":{"type":"string","enum":["ready","selector_visible","selector_hidden","text_contains","url_equals"]},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":10000},"max_nodes":{"type":"integer","minimum":1,"maximum":128},"max_depth":{"type":"integer","minimum":1,"maximum":8},
            "expected_url":{"type":"string","maxLength":4096},
            "fields":{"type":"array","minItems":1,"maxItems":8,"items":obj(json!({"selector":{"type":"string","maxLength":1024},"text":{"type":"string","maxLength":2048},"replace":{"type":"boolean","default":false}}),&["selector","text"])},
            "output_path":{"type":"string","description":"New PNG file in existing writable directory; never overwrite"},
            "instructions_digest":nullable("string",Value::Null),
            "max_chars":{"type":"integer","minimum":1000,"maximum":30000},"confirm":{"type":"boolean","default":false}}),&["action"]),execute.clone()));
    all.push(descriptor("inspect_document","Read bounded text units from DOCX, XLSX, PPTX, PDF, UTF-8/UTF-16 text, Markdown, CSV/TSV, JSON or XML; image metadata for PNG/JPEG/BMP/GIF/WebP. PDF is text extraction, not OCR; strict parser and bounded resources. No archive extraction, macros, formula evaluation or external relationships. For continuation use next_cursor and expected_sha256; inspect truncation flags.",
        obj(json!({"path":{"type":"string"},"cursor":{"type":"integer","minimum":0,"maximum":10000},"expected_sha256":{"type":"string","minLength":64,"maxLength":64},
            "max_units":{"type":"integer","minimum":1,"maximum":500},"max_chars":{"type":"integer","minimum":1000,"maximum":50000}}),&["path"]),ro.clone()));
    all.push(descriptor("document_operation","Create a new file, never overwrite. confirm=true and output_path in an existing permitted directory. office_replace changes exactly one existing DOCX/PPTX XML text leaf or XLSX numeric/inline-string cell (part, cell where applicable, old_text/new_text, expected_sha256); unchanged package parts retained. PDF pages selects/merges passive PDF page ranges from up to eight SHA256-guarded sources, page numbers are 1-based, null pages means all. Not redaction, no interactive/signed/encrypted PDF. pdf_create printable ASCII standard-font text (95 chars/line). image_preview PNG from first frame, max_side 32..1024. diagnostic_export writes allowlisted redacted JSON. Source files are untouched; current instructions_digest required where applicable.",
        obj(json!({"action":{"type":"string","enum":["office_replace","pdf_pages","pdf_create","image_preview","diagnostic_export"]},
            "path":{"type":"string"},"expected_sha256":{"type":"string","minLength":64,"maxLength":64},
            "output_path":{"type":"string"},"part":{"type":"string","maxLength":160},"cell":{"type":"string","maxLength":20},
            "old_text":{"type":"string","maxLength":8192},"new_text":{"type":"string","maxLength":8192},"text":{"type":"string","maxLength":65536},
            "max_side":{"type":"integer","minimum":32,"maximum":1024},
            "sources":{"type":"array","minItems":1,"maxItems":8,"items":obj(json!({"path":{"type":"string"},
                "expected_sha256":{"type":"string","minLength":64,"maxLength":64},
                "pages":{"anyOf":[{"type":"array","minItems":1,"maxItems":512,"items":{"type":"integer","minimum":1}},{"type":"null"}]}}),&["path","expected_sha256"])},
            "instructions_digest":nullable("string",Value::Null),"confirm":{"type":"boolean","default":false}}),&["action","output_path"]),write.clone()));
    all.push(descriptor("system_control","Separate opt-in Windows system tools. Read-only processes inventory (PID/name/working set/cumulative CPU time, no command lines or unmanaged stop). Clipboard Unicode text read/write requires confirm=true; write requires exact expected_sha256 or null when empty, rejects non-text formats. Registry read/set confined to HKCU Software WebJK Automation child keys, confirm=true; set requires exact expected_sha256/null and a new JSON backup output_path. Local notification to WebJK UI, confirm=true, no external delivery. No credential stores or arbitrary registry edits. Enable system tools in extension settings and apply at server startup; do not expose clipboard or registry secrets.",
        obj(json!({"action":{"type":"string","enum":["status","processes","clipboard_read","clipboard_write","registry_read","registry_set","notify"]},
            "pid":{"type":"integer","minimum":1},"name_prefix":{"type":"string","maxLength":128},"max_processes":{"type":"integer","minimum":1,"maximum":256},
            "text":{"type":"string","maxLength":32767},"title":{"type":"string","maxLength":100},
            "expected_window_station":{"type":"string","maxLength":256},
            "registry_key":{"type":"string","maxLength":96},"value_name":{"type":"string","maxLength":64},
            "value_kind":{"type":"string","enum":["string","dword"]},"value":{"anyOf":[{"type":"string","maxLength":2048},{"type":"integer","minimum":0,"maximum":4294967295u64}]},
            "expected_sha256":{"anyOf":[{"type":"string","minLength":64,"maxLength":64},{"type":"null"}]},
            "output_path":{"type":"string"},"instructions_digest":nullable("string",Value::Null),"confirm":{"type":"boolean","default":false}}),&["action"]),execute.clone()));
    all.push(descriptor("project_review","Read-only bounded project snapshot with content digest, important files, TODO and heuristic credential candidates (locations/rule only, no values), skips generated directories and denied paths. action=skills lists project-local SKILL.md with basic frontmatter checks, never executes scripts. action=diagnostics returns allowlisted runtime counts and local readiness without raw credentials, paths, events or external tunnel probes. Heuristics are not a complete security audit.",
        obj(json!({"action":{"type":"string","enum":["scan","skills","diagnostics"],"default":"scan"},
            "path":{"type":"string"},"max_entries":{"type":"integer","minimum":1,"maximum":20000},
            "max_files":{"type":"integer","minimum":1,"maximum":1024},"max_findings":{"type":"integer","minimum":1,"maximum":200},
            "max_depth":{"type":"integer","minimum":1,"maximum":20},"max_chars":{"type":"integer","minimum":2000,"maximum":50000}}),&[]),ro.clone()));
    all.push(descriptor("resumable_copy","Opt-in regular-file copy without overwrite. start requires source path, destination, confirm=true. status returns the durable recovery ID and flushed checkpoint. resume requires owned recovery_id, confirm=true and fresh instructions_digest if applicable. Source hash and existing staged prefix are revalidated before appending. No directory/move/ADS/ACL-preservation/special-file support; use native copy where applicable. No physical-power-loss durability guarantee.",
        obj(json!({"action":{"type":"string","enum":["start","resume","status"]},"path":{"type":"string"},"destination":{"type":"string"},
            "recovery_id":{"type":"string"},"instructions_digest":nullable("string",Value::Null),"confirm":{"type":"boolean","default":false}}),&["action"]),destructive.clone()));
    all.push(descriptor(
        "workflow_inspect",
        "First pulse: snapshot declared target hashes and instructions. Default legacy detection is unchanged; verification_mode=reviewed maps changed files to nearest projects and returns a plan requiring its approval hash. Review commands, cwd, target mapping and unmapped targets before approval. action=status with workflow_id reads durable progress without waiting for verification; optionally include_plan or include_output. action=list finds owned recent records, optionally by project path; pass expected_listing_sha256 with cursor. No project files are changed.",
        obj(json!({
            "action":{"type":"string","enum":["inspect","status","list"],"default":"inspect"},
            "workflow_id":{"type":"string","minLength":8,"maxLength":80},
            "include_plan":{"type":"boolean","default":false},
            "include_output":{"type":"boolean","default":false},
            "cursor":{"type":"integer","minimum":0,"maximum":2048,"default":0},
            "max_entries":{"type":"integer","minimum":1,"maximum":100,"default":20},
            "expected_listing_sha256":{"type":"string","minLength":64,"maxLength":64},
            "path":nullable("string",Value::Null),
            "changed_paths":{"type":"array","minItems":1,"maxItems":50,"items":{"type":"string","minLength":1}},
            "read_paths":{"type":"array","maxItems":20,"items":{"type":"string","minLength":1}},
            "max_total_chars":{"type":"integer","default":40000,"minimum":1000,"maximum":100000},
            "verification_mode":{"type":"string","enum":["legacy","reviewed"],"default":"legacy"},
            "verification_kinds":{"type":"array","minItems":1,"maxItems":4,"items":{"type":"string","enum":["test","check","lint","build"]}},
            "verification_timeout_seconds":{"type":"integer","minimum":1,"maximum":300}
        }),&[]),
        ro.clone(),
    ));
    all.push(descriptor(
        "workflow_apply",
        "Second pulse: reject instruction or file drift, apply only inspected targets once, run verification and attempt guarded rollback on failure. Reviewed mode requires approved_plan_sha256 from the reviewed plan when verify=true. Do not retry an interrupted pending effect; inspect status, files and undo_id. Verification executes project code, is not sandboxed; rollback covers tracked edits, not arbitrary effects. Use verify=false for separate changes to verification inputs and review the new commands afterward.",
        obj(json!({
            "workflow_id":{"type":"string","minLength":8,"maxLength":80},
            "request_id":{"type":"string","minLength":8,"maxLength":80},
            "patch":{"type":"string"},
            "verify":{"type":"boolean","default":true},
            "approved_plan_sha256":{"type":"string","minLength":64,"maxLength":64}
        }),&["workflow_id","request_id","patch"]),
        destructive.clone(),
    ));
    all.push(descriptor(
        "apply_patch",
        "Apply one validated multi-file patch for add/update/delete/move; UTF-8 BOM and mixed line endings preserved. dry_run validates without writes; strict_context rejects ambiguous anchors. Reuse current instructions_digest when applicable; stable request_id enables receipt replay; undo_id supports guarded undo.",
        obj(
            json!({"patch":{"type":"string"},"dry_run":{"type":"boolean","default":false},"strict_context":{"type":"boolean","default":false},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null)}),
            &["patch"],
        ),
        destructive.clone(),
    ));
    all.push(descriptor("undo_edit","Safely undo a recent write, replacement, or patch only if every affected file is unchanged since that edit.",obj(json!({"edit_id":nullable("string",Value::Null),"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null)}),&[]),destructive.clone()));
    let mut search_properties = json!({"query":{"type":"string"},"path":nullable("string",Value::Null),"glob":nullable("string",Value::Null),"regex":{"type":"boolean","default":false},"max_results":{"type":"integer","default":200},"max_chars":{"type":"integer","default":20000}});
    add_search_options(&mut search_properties);
    let mut session_search_properties = search_properties.clone();
    session_search_properties["action"] = json!({"type":"string","enum":["search","start","status","cancel","list","close"],"default":"search","description":"search is the existing synchronous call. start creates a bounded live search; status reads from its next_cursor; cancel requests termination; list shows owned sessions; close discards results and cancels if still running."});
    session_search_properties["search_id"] = json!({"type":"string"});
    session_search_properties["cursor"] = json!({"type":"integer","minimum":0,"default":0});
    session_search_properties["wait_seconds"] =
        json!({"type":"integer","minimum":0,"maximum":10,"default":0});
    session_search_properties["session_max_results"] =
        json!({"type":"integer","minimum":1,"maximum":5000,"default":5000});
    session_search_properties["session_max_chars"] =
        json!({"type":"integer","minimum":1000,"maximum":1000000,"default":1000000});
    all.push(descriptor("search_files","Search text or start a bounded owner-scoped live search. Continue status using search_id/next_cursor until running=false and has_more=false; search_truncated marks bounds. cancel keeps captured results; close releases them. In-memory only; not retained across restart. structured=true returns byte coordinates.",obj(session_search_properties,&[]),annotation(false,false,false)));
    search_properties["query"]["minLength"] = json!(1);
    search_properties["max_results"]["default"] = json!(100);
    search_properties["max_chars"]["default"] = json!(10000);
    all.push(descriptor("search_files_batch",&format!("Run up to {} independent ripgrep searches with one shared output budget.",work_limits.batch_max_items),obj(json!({"requests":{"type":"array","maxItems":work_limits.batch_max_items,"items":obj(search_properties,&["query"])},"max_total_chars":{"type":"integer","default":work_limits.batch_default_chars,"minimum":1000,"maximum":work_limits.batch_max_chars}}),&["requests"]),ro.clone()));
    all.push(descriptor("show_changes","Show bounded staged and unstaged Git changes on demand.",obj(json!({"path":nullable("string",Value::Null),"max_output_chars":{"type":"integer","default":100000}}),&[]),ro.clone()));
    all.push(descriptor(
        "translation_batch",
        "Use only for creating or continuing a line-aligned translation. start resumes or returns compact [line, source, target] rows; commit_next atomically saves every translated line in the pending batch, advances the checkpoint, and returns the next batch in the same call. Never use this for review-only work. Call start once and commit_next repeatedly; after interruption start with the same paths. Do not separately write source, target or ledger.",
        obj(
            json!({
                "action":{"type":"string","enum":["start","commit_next","status"]},
                "source_path":{"type":"string","minLength":1},
                "target_path":{"type":"string","minLength":1},
                "ledger_path":nullable("string",Value::Null),
                "start_line":{"type":"integer","default":1,"minimum":1},
                "batch_lines":{"type":"integer","default":250,"minimum":1,"maximum":1000},
                "max_chars":{"type":"integer","default":40000,"minimum":2000,"maximum":80000},
                "batch_id":nullable("string",Value::Null),
                "translations":{"type":"array","maxItems":1000,"items":obj(json!({"line":{"type":"integer","minimum":1},"text":{"type":"string"}}),&["line","text"])},
                "note":nullable("string",Value::Null),
                "request_id":nullable("string",Value::Null),
                "instructions_digest":nullable("string",Value::Null)
            }),
            &["action","source_path","target_path"],
        ),
        write.clone(),
    ));
    all.push(descriptor(
        "translation_review_batch",
        "Use only for checking an existing line-aligned translation against its source. start resumes or returns compact [line, source, target] rows; commit_next records pass or applies listed corrections, advances the verified checkpoint, and returns the next batch in the same call. Never use this to create an untranslated target. Call start once and commit_next repeatedly; after interruption start with the same paths. Do not separately write source, target or ledger.",
        obj(
            json!({
                "action":{"type":"string","enum":["start","commit_next","status"]},
                "source_path":{"type":"string","minLength":1},
                "target_path":{"type":"string","minLength":1},
                "ledger_path":nullable("string",Value::Null),
                "start_line":{"type":"integer","default":1,"minimum":1},
                "batch_lines":{"type":"integer","default":250,"minimum":1,"maximum":1000},
                "max_chars":{"type":"integer","default":40000,"minimum":2000,"maximum":80000},
                "batch_id":nullable("string",Value::Null),
                "verdict":{"anyOf":[{"type":"string","enum":["pass","corrected"]},{"type":"null"}],"default":null},
                "corrections":{"type":"array","maxItems":1000,"items":obj(json!({"line":{"type":"integer","minimum":1},"text":{"type":"string"}}),&["line","text"])},
                "note":nullable("string",Value::Null),
                "request_id":nullable("string",Value::Null),
                "instructions_digest":nullable("string",Value::Null)
            }),
            &["action","source_path","target_path"],
        ),
        write.clone(),
    ));
    if full {
        for name in SPECIALIST_NAMES {
            all.push(descriptor(
                name,
                specialist_description(name),
                obj(specialist_properties(name), &["path"]),
                ro.clone(),
            ));
        }
    }
    if !full {
        all.push(descriptor("path_operation","Create directories, copy/move/delete paths. Delete requires confirm_path equal to normalized target. For long copy/move use transfer_action=start with request_id, then status/cancel/list and transfer_id. security_mode=access preserves owner/group/DACL; audit also requests SACL without elevation.",obj(json!({"operation":{"type":"string","enum":["mkdir","copy","move","delete"]},"path":{"type":"string"},"destination":nullable("string",Value::Null),"overwrite":{"type":"boolean","default":false},"recursive":{"type":"boolean","default":false},"parents":{"type":"boolean","default":true},"confirm_path":nullable("string",Value::Null),"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null),"transfer_action":{"type":"string","enum":["start","status","cancel","list","recovery_status","recover","acknowledge"]},"transfer_id":{"type":"string"},"recovery_id":{"type":"string"},"security_mode":{"type":"string","enum":["inherit","access","audit"]}}),&[]),destructive));
        all.push(descriptor("exec_command","Run PowerShell command or direct .exe with literal program/arguments. For long work use background or background_after_seconds. Managed jobs support enable_stdin, max_runtime_seconds, and terminal=true for direct ConPTY (raw VT, not a screen model).",command_input(true,true),execute));
        let mut control = process_status_properties();
        control["action"] = json!({"type":"string","enum":["list","status","stop","input","status_batch","resize"]});
        all.push(descriptor("process_control","Manage owned jobs. status/status_batch continue with next_output_cursor as output_cursor. Output may compact repeated lines; use returned artifact path for complete retained output. input writes exact UTF-8 to enabled stdin, include newline explicitly; close_stdin closes pipe; resize for ConPTY. Do not retry uncertain input.",obj(control,&["action"]),annotation(false,true,false)));
    } else {
        all.push(descriptor("write_text_file","Write one UTF-8 text file atomically.",obj(json!({"path":{"type":"string"},"content":{"type":"string"},"create_parents":{"type":"boolean","default":true},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null)}),&["path","content"]),write.clone()));
        all.push(descriptor("replace_text","Replace exact text atomically. Optional expected_occurrences rejects a different total match count before any write.",obj(json!({"path":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"},"count":{"type":"integer","default":0},"expected_occurrences":{"type":"integer","minimum":0},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null)}),&["path","old","new"]),write.clone()));
        all.push(descriptor("make_directory","Create a directory.",obj(json!({"path":{"type":"string"},"parents":{"type":"boolean","default":true},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null)}),&["path"]),write.clone()));
        all.push(descriptor("move_path","Move a file or directory. Same-volume move is native rename. For long moves use transfer_action=start with request_id, then status/cancel/list with transfer_id. security_mode=access or audit verifies staged cross-volume security.",obj(json!({"source":{"type":"string"},"destination":{"type":"string"},"overwrite":{"type":"boolean","default":false},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null),"transfer_action":{"type":"string","enum":["start","status","cancel","list","recovery_status","recover","acknowledge"]},"transfer_id":{"type":"string"},"recovery_id":{"type":"string"},"security_mode":{"type":"string","enum":["inherit","access","audit"]}}),&[]),destructive.clone()));
        all.push(descriptor("copy_path","Copy a file or directory. For long copies use transfer_action=start with request_id, then status/cancel/list with transfer_id. security_mode=access verifies owner/group/DACL; audit also requests SACL without elevation.",obj(json!({"source":{"type":"string"},"destination":{"type":"string"},"overwrite":{"type":"boolean","default":false},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null),"transfer_action":{"type":"string","enum":["start","status","cancel","list","recovery_status","recover","acknowledge"]},"transfer_id":{"type":"string"},"recovery_id":{"type":"string"},"security_mode":{"type":"string","enum":["inherit","access","audit"]}}),&[]),write.clone()));
        all.push(descriptor("delete_path","Delete a confirmed path; confirm_path must exactly match the normalized target.",obj(json!({"path":{"type":"string"},"recursive":{"type":"boolean","default":false},"confirm_path":{"type":"string"},"request_id":nullable("string",Value::Null),"instructions_digest":nullable("string",Value::Null)}),&["path","confirm_path"]),destructive.clone()));
        all.push(descriptor("run_command","Run bounded PowerShell or direct .exe with literal arguments. background_after_seconds returns a managed process; enable_stdin, max_runtime_seconds and direct terminal=true (ConPTY, raw VT) apply to managed jobs.",command_input(false,true),execute.clone()));
        all.push(descriptor("start_process","Start a managed PowerShell or direct .exe job with literal arguments. Optional UTF-8 stdin, max_runtime_seconds, terminal=true for direct ConPTY (raw VT, not a screen model).",command_input(false,false),execute));
        all.push(descriptor("process_status","Inspect owned jobs; status_batch reads several. Pass next_output_cursor as output_cursor; use artifact path for retained raw output if truncated. input requires enabled stdin, explicit newline; close_stdin closes pipe; resize for ConPTY. Do not retry uncertain input.",obj(process_status_properties(),&[]),annotation(false,true,false)));
        all.push(descriptor(
            "list_processes",
            "List background processes.",
            obj(json!({}), &[]),
            ro,
        ));
        all.push(descriptor(
            "stop_process",
            "Stop a background process.",
            obj(json!({"process_id":{"type":"string"}}), &["process_id"]),
            destructive,
        ));
    }
    all
}

fn s<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a.get(k).and_then(Value::as_str).ok_or_else(|| {
        crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            format!("{k} is required"),
        )
    })
}
fn opt<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}
fn u(a: &Value, k: &str, d: u64) -> u64 {
    a.get(k).and_then(Value::as_u64).unwrap_or(d)
}
fn b(a: &Value, k: &str, d: bool) -> bool {
    a.get(k).and_then(Value::as_bool).unwrap_or(d)
}

fn option_type_error(key: &str, expected: &str) -> anyhow::Error {
    crate::tool_error::user(
        crate::tool_error::ToolErrorKind::InvalidInput,
        format!("{key} must be {expected}"),
    )
}

fn checked_str<'a>(a: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| option_type_error(key, "a string")),
    }
}

fn checked_usize(a: &Value, key: &str) -> Result<Option<usize>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| option_type_error(key, "a non-negative integer")),
    }
}

fn checked_bool(a: &Value, key: &str) -> Result<bool> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| option_type_error(key, "a boolean")),
    }
}

fn command_input(background: bool, synchronous: bool) -> Value {
    let mut props = json!({
        "command":{"type":"string","description":"PowerShell script; mutually exclusive with program"},
        "program":{"type":"string","description":"Direct Windows .exe path or name"},
        "arguments":{"type":"array","items":{"type":"string"},"maxItems":256},
        "cwd":nullable("string",Value::Null),"enable_stdin":{"type":"boolean","default":false},
        "terminal":{"type":"boolean","default":false,"description":"Managed direct executable with Windows ConPTY, raw UTF-8 VT output and input."},
        "columns":{"type":"integer","minimum":1,"maximum":512,"default":80},
        "rows":{"type":"integer","minimum":1,"maximum":300,"default":24},
        "max_runtime_seconds":{"type":"integer","minimum":1,"maximum":86400},
        "instructions_digest":nullable("string",Value::Null)
    });
    if background {
        props["background"] = json!({"type":"boolean","default":false});
    }
    if synchronous {
        props["background_after_seconds"] = nullable("integer", Value::Null);
        props["timeout_seconds"] = json!({"type":"integer","default":120});
        props["max_output_chars"] = json!({"type":"integer","default":100000});
    }
    let mut schema = obj(props, &[]);
    schema["oneOf"] = json!([{"required":["command"],"not":{"required":["program"]}},{"required":["program"],"not":{"required":["command"]}}]);
    schema
}

enum ParsedLaunch {
    PowerShell(String),
    Direct(String, Vec<String>),
}
impl ParsedLaunch {
    fn launch(&self) -> crate::tools::Launch<'_> {
        match self {
            Self::PowerShell(command) => crate::tools::Launch::PowerShell(command),
            Self::Direct(program, arguments) => crate::tools::Launch::Direct { program, arguments },
        }
    }
}
fn parse_launch(p: &crate::tools::Paths, a: &Value, cwd: &std::path::Path) -> Result<ParsedLaunch> {
    let command = checked_str(a, "command")?;
    let program = checked_str(a, "program")?;
    match (command, program) {
        (Some(command), None) => {
            if a.get("arguments").is_some_and(|value| !value.is_null()) {
                bail!("arguments requires direct program mode");
            }
            Ok(ParsedLaunch::PowerShell(command.to_owned()))
        }
        (None, Some(program)) => {
            if program.contains('\0') || program.len() > 32768 {
                bail!("invalid program path");
            }
            let arguments = match a.get("arguments") {
                None | Some(Value::Null) => Vec::new(),
                Some(value) => {
                    let args = value
                        .as_array()
                        .filter(|args| args.len() <= 256)
                        .ok_or_else(|| {
                            option_type_error("arguments", "an array of at most 256 strings")
                        })?;
                    args.iter()
                        .map(|arg| {
                            arg.as_str()
                                .map(str::to_owned)
                                .ok_or_else(|| option_type_error("arguments", "strings"))
                        })
                        .collect::<Result<Vec<_>>>()?
                }
            };
            let program = if program.contains(['/', '\\', ':']) {
                let joined = cwd.join(program);
                let path =
                    p.resolve(Some(joined.to_str().context("program path is not UTF-8")?))?;
                p.require_read(&path)?;
                if !path.is_file() {
                    bail!("program is not a file: {}", path.display());
                }
                path.display().to_string()
            } else {
                program.to_owned()
            };
            Ok(ParsedLaunch::Direct(program, arguments))
        }
        _ => bail!("specify exactly one of command or program"),
    }
}
fn managed_runtime(a: &Value) -> Result<Option<u64>> {
    checked_usize(a, "max_runtime_seconds")?
        .map(|seconds| {
            if !(1..=86400).contains(&seconds) {
                bail!("max_runtime_seconds must be between 1 and 86400");
            }
            Ok(seconds as u64)
        })
        .transpose()
}

fn terminal_dimensions(a: &Value) -> Result<(u16, u16)> {
    let columns = checked_usize(a, "columns")?.unwrap_or(80);
    let rows = checked_usize(a, "rows")?.unwrap_or(24);
    if !(1..=512).contains(&columns) || !(1..=300).contains(&rows) {
        return Err(option_type_error(
            "columns/rows",
            "within 1-512 columns and 1-300 rows",
        ));
    }
    Ok((columns as u16, rows as u16))
}

fn process_status_properties() -> Value {
    json!({"action":{"type":"string","enum":["status","input","status_batch","resize"],"default":"status"},
        "process_id":nullable("string",Value::Null),"tail_chars":{"type":"integer","default":20000},
        "columns":{"type":"integer","minimum":1,"maximum":512},"rows":{"type":"integer","minimum":1,"maximum":300},
        "output_cursor":nullable("integer",Value::Null),"wait_seconds":{"type":"integer","minimum":0,"maximum":20,"default":0},
        "input":{"type":"string","description":"Exact UTF-8 input; add newline explicitly; maximum 65536 bytes."},
        "close_stdin":{"type":"boolean","default":false},
        "requests":{"type":"array","minItems":1,"maxItems":32,"items":obj(json!({"process_id":{"type":"string"},"output_cursor":nullable("integer",Value::Null)}),&["process_id"])}
    })
}

async fn process_status_action(
    state: &Arc<AppState>,
    a: &Value,
    owner: &str,
    action: &str,
) -> Result<Value> {
    match action {
        "resize" => {
            if checked_usize(a, "columns")?.is_none() || checked_usize(a, "rows")?.is_none() {
                return Err(option_type_error(
                    "columns/rows",
                    "both required for resize",
                ));
            }
            let (columns, rows) = terminal_dimensions(a)?;
            state
                .processes
                .resize_terminal(owner, s(a, "process_id")?, columns, rows)
                .await
        }
        "status" => {
            state
                .processes
                .status(
                    Some(owner),
                    s(a, "process_id")?,
                    u(a, "tail_chars", 20000) as usize,
                    checked_usize(a, "output_cursor")?,
                    u(a, "wait_seconds", 0),
                )
                .await
        }
        "input" => {
            let input = checked_str(a, "input")?.unwrap_or("");
            let close = checked_bool(a, "close_stdin")?;
            if input.is_empty() && !close {
                return Err(option_type_error("input", "nonempty or close_stdin=true"));
            }
            state
                .processes
                .send_input(owner, s(a, "process_id")?, input, close)
                .await
        }
        "status_batch" => {
            let items = a
                .get("requests")
                .and_then(Value::as_array)
                .ok_or_else(|| option_type_error("requests", "an array"))?;
            if items.is_empty() || items.len() > 32 {
                return Err(option_type_error("requests", "an array of 1 to 32 items"));
            }
            let requests = items
                .iter()
                .map(|v| {
                    Ok((
                        s(v, "process_id")?.to_owned(),
                        checked_usize(v, "output_cursor")?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            state
                .processes
                .status_batch(owner, &requests, u(a, "tail_chars", 20000) as usize)
                .await
        }
        x => bail!("unknown process action: {x}"),
    }
}

fn add_read_options(properties: &mut Value) {
    properties["encoding"] = json!({"type":"string","enum":["legacy","auto","utf8","utf16le","utf16be","cp949"],"description":"Opt-in strict decoding; auto detects UTF-8 or UTF-16 BOM, not CP949."});
    properties["tail_lines"] = json!({"type":"integer","minimum":1,"maximum":10000,"description":"Read from the last N logical lines. Omit start_line/start_char."});
    properties["file_hash"] = json!({"type":"boolean","default":false,"description":"Return SHA-256 of the original file bytes."});
    properties["expected_file_sha256"] = json!({"type":"string","description":"Reject if original bytes changed since an earlier read."});
}

fn read_options(a: &Value) -> Result<crate::tools::ReadOptions<'_>> {
    Ok(crate::tools::ReadOptions {
        encoding: checked_str(a, "encoding")?,
        tail_lines: checked_usize(a, "tail_lines")?,
        file_hash: checked_bool(a, "file_hash")?,
        expected_file_sha256: checked_str(a, "expected_file_sha256")?,
    })
}

fn add_search_options(properties: &mut Value) {
    properties["case"] =
        json!({"type":"string","enum":["sensitive","insensitive","smart"],"default":"sensitive"});
    properties["whole_word"] = json!({"type":"boolean","default":false});
    properties["include_hidden"] = json!({"type":"boolean","default":false});
    properties["max_depth"] = json!({"type":"integer","minimum":0,"maximum":128});
    properties["globs"] = json!({"type":"array","maxItems":32,"items":{"type":"string","maxLength":4096},"description":"Additional ripgrep include or !exclude glob patterns."});
    properties["column"] = json!({"type":"boolean","default":false,"description":"Include filename and 1-based byte column."});
    properties["structured"] = json!({"type":"boolean","default":false,"description":"Include complete ripgrep JSON-derived records with path, line, byte offsets and match spans; counts both output representations against max_chars."});
}

fn search_options(a: &Value) -> Result<crate::tools::SearchOptions<'_>> {
    let globs = match a.get("globs") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| option_type_error("globs", "an array of strings"))?
            .iter()
            .map(|item| {
                item.as_str()
                    .ok_or_else(|| option_type_error("globs", "an array of strings"))
            })
            .collect::<Result<Vec<_>>>()?,
    };
    Ok(crate::tools::SearchOptions {
        case: checked_str(a, "case")?,
        whole_word: checked_bool(a, "whole_word")?,
        include_hidden: checked_bool(a, "include_hidden")?,
        max_depth: checked_usize(a, "max_depth")?,
        globs,
        column: checked_bool(a, "column")?,
        structured: checked_bool(a, "structured")?,
    })
}

fn add_directory_options(properties: &mut Value) {
    properties["entry_type"] = json!({"type":"string","enum":["all","file","directory","symlink","other"],"default":"all"});
    properties["name_contains"] =
        json!({"type":"string","maxLength":4096,"description":"Case-insensitive name substring."});
    properties["descending"] = json!({"type":"boolean","default":false,"description":"Reverse name ordering within directories and other entries."});
    properties["listing_hash"] = json!({"type":"boolean","default":false,"description":"Return hash of ordered names and types, not file contents."});
    properties["expected_listing_sha256"] = json!({"type":"string","description":"Reject a changed listing. Reuse identical filters and sorting."});
    properties["snapshot"] = json!({"type":"boolean","default":false,"description":"Capture a bounded owner-scoped sorted name/type listing for 120 seconds. Start without a cursor."});
    properties["snapshot_id"] = json!({"type":"string","description":"Continue a captured listing using next_cursor. Omit filters and sort; details metadata is live."});
}

fn directory_options<'a>(
    a: &'a Value,
    owner: &'a str,
) -> Result<crate::tools::DirectoryOptions<'a>> {
    Ok(crate::tools::DirectoryOptions {
        entry_type: checked_str(a, "entry_type")?,
        name_contains: checked_str(a, "name_contains")?,
        descending: checked_bool(a, "descending")?,
        listing_hash: checked_bool(a, "listing_hash")?,
        expected_listing_sha256: checked_str(a, "expected_listing_sha256")?,
        snapshot: checked_bool(a, "snapshot")?,
        snapshot_id: checked_str(a, "snapshot_id")?,
        owner: Some(owner),
    })
}

async fn persist_wave_diagnostics(
    state: &Arc<AppState>,
    source: &'static str,
    events: Vec<(&'static str, String, String)>,
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        state
            .diagnostics
            .record_many(events.iter().map(|(level, operation, message)| {
                (*level, source, operation.as_str(), message.as_str())
            }));
    })
    .await
    .map_err(|error| anyhow::anyhow!("diagnostic worker failed: {error}"))?;
    Ok(())
}

fn project_options(a: &Value, max_chars: usize) -> Result<crate::tools::project_analysis::Options> {
    let bounded_string = |key, limit| -> Result<Option<String>> {
        let value = checked_str(a, key)?;
        if value.is_some_and(|v| v.chars().count() > limit) {
            bail!("{key} exceeds maximum length");
        }
        Ok(value.map(str::to_string))
    };
    let command_kind = bounded_string("analysis_command_kind", 16)?;
    if command_kind
        .as_deref()
        .is_some_and(|v| !matches!(v, "test" | "build" | "check" | "lint"))
    {
        bail!("analysis_command_kind must be test, build, check or lint");
    }
    let syntax_symbols = match checked_str(a, "analysis_symbol_mode")?.unwrap_or("lexical") {
        "lexical" => false,
        "syntax" => true,
        _ => {
            return Err(option_type_error(
                "analysis_symbol_mode",
                "lexical or syntax",
            ));
        }
    };
    let include_references = checked_bool(a, "analysis_include_references")?;
    if include_references && !syntax_symbols {
        return Err(option_type_error(
            "analysis_include_references",
            "requires analysis_symbol_mode=syntax",
        ));
    }
    let tree_cursor = checked_usize(a, "analysis_tree_cursor")?.unwrap_or(0);
    let expected_tree_sha256 = bounded_string("expected_tree_sha256", 64)?;
    let include_tree = checked_bool(a, "analysis_include_tree")?;
    if tree_cursor > 50000 || (!include_tree && (tree_cursor > 0 || expected_tree_sha256.is_some()))
    {
        return Err(option_type_error(
            "analysis_tree_cursor",
            "requires enabled tree and cursor within 0..50000",
        ));
    }
    if expected_tree_sha256
        .as_ref()
        .is_some_and(|v| v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(option_type_error(
            "expected_tree_sha256",
            "64 hexadecimal characters",
        ));
    }
    Ok(crate::tools::project_analysis::Options {
        max_entries: checked_usize(a, "analysis_max_entries")?
            .unwrap_or(10000)
            .clamp(1, 50000),
        max_depth: checked_usize(a, "analysis_max_depth")?
            .unwrap_or(8)
            .clamp(1, 16),
        max_symbols: checked_usize(a, "analysis_max_symbols")?
            .unwrap_or(100)
            .min(500),
        max_chars: max_chars.clamp(1000, 50000),
        include_generated: checked_bool(a, "analysis_include_generated")?,
        symbol_query: bounded_string("analysis_symbol_query", 128)?,
        symbol_language: bounded_string("analysis_symbol_language", 32)?,
        include_commands: checked_bool(a, "analysis_include_commands")?,
        command_kind,
        syntax_symbols,
        include_references,
        max_references: checked_usize(a, "analysis_max_references")?
            .unwrap_or(100)
            .clamp(1, 500),
        include_dependencies: checked_bool(a, "analysis_include_dependencies")?,
        tree_cursor: include_tree.then_some(tree_cursor),
        tree_max_rows: checked_usize(a, "analysis_tree_max_rows")?
            .unwrap_or(100)
            .clamp(1, 1000),
        expected_tree_sha256: expected_tree_sha256.map(|s| s.to_ascii_lowercase()),
        view: crate::tools::project_analysis::View::Overview,
    })
}

fn specialist_sync(p: &crate::tools::Paths, name: &str, a: &Value, cap: usize) -> Result<Value> {
    use crate::tools::{professional, project_analysis::View};
    let path = s(a, "path")?;
    match name {
        "file_info" => professional::file_info(p, path, checked_bool(a, "hash_sha256")?),
        "workspace_doctor" => professional::workspace_doctor(p, path),
        "repo_map" | "repo_symbols" | "project_profile" | "detect_test_commands" => {
            let mut options = project_options(a, cap)?;
            options.view = match name {
                "repo_map" => View::Map,
                "repo_symbols" => View::Symbols,
                "project_profile" => View::Profile,
                _ => View::Commands,
            };
            p.inspect_project(path, options)
        }
        _ => bail!("unknown specialist tool"),
    }
}

async fn specialist_git(
    p: &crate::tools::Paths,
    name: &str,
    a: &Value,
    cap: usize,
) -> Result<Value> {
    use crate::tools::professional;
    let path = s(a, "path")?;
    match name {
        "git_status" => {
            professional::git_status(
                p,
                path,
                checked_usize(a, "status_cursor")?.unwrap_or(0),
                checked_usize(a, "status_max_entries")?.unwrap_or(100),
                cap,
                checked_str(a, "expected_status_sha256")?,
            )
            .await
        }
        "git_diff" => {
            professional::git_diff(p, path, checked_str(a, "diff_mode")?.unwrap_or("both"), cap)
                .await
        }
        _ => bail!("unknown Git specialist tool"),
    }
}

// The mixed batch is intentionally read-only and uses the same path policy
// and bounded operations as individual tools. It is not a generic RPC batch
// that could bypass mutation receipts or instruction authorization.
async fn inspect_one(
    state: Arc<AppState>,
    ctx: CallContext,
    item: Value,
    budget: usize,
) -> Result<Value> {
    ctx.check(&state)?;
    let kind = opt(&item, "kind").unwrap_or("read");
    let path = s(&item, "path")?;
    let cap = u(&item, "max_chars", 10000).clamp(1000, 50000) as usize;
    let cap = cap.min(budget.saturating_sub(512).max(1000));
    match kind {
        "search" => {
            state
                .paths
                .search_options(
                    s(&item, "query")?,
                    Some(path),
                    opt(&item, "glob"),
                    b(&item, "regex", false),
                    u(&item, "max_results", 100) as usize,
                    cap,
                    search_options(&item)?,
                )
                .await
        }
        "changes" => state.paths.git_changes(Some(path), cap).await,
        "git_status" | "git_diff" => specialist_git(&state.paths, kind, &item, cap).await,
        "read"
        | "list"
        | "instructions"
        | "project"
        | "document"
        | "review"
        | "repo_map"
        | "repo_symbols"
        | "project_profile"
        | "detect_test_commands"
        | "file_info"
        | "workspace_doctor" => {
            let document_permit = if kind == "document" {
                Some(acquire_slot(&DOCUMENT_TOOL_SLOTS, &state, &ctx).await?)
            } else {
                None
            };
            let permit = acquire_slot(&SYNC_TOOL_SLOTS, &state, &ctx).await?;
            // Acquire an owned slot before starting a blocking operation.
            // The static semaphore's permit stays held until the worker exits.
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let _document_permit=document_permit;
                ctx.check(&state)?;
                let path = s(&item, "path")?;
                match opt(&item, "kind").unwrap_or("read") {
                    "read" => state.paths.read_text_options(
                        path,
                        u(&item, "start_line", 1) as usize,
                        u(&item, "max_lines", 500) as usize,
                        cap,
                        u(&item, "start_char", 0) as usize,
                        read_options(&item)?,
                    ),
                    "list" => state.paths.list_directory_options(
                        Some(path),
                        u(&item, "max_entries", 50).clamp(1, 1000) as usize,
                        opt(&item, "cursor"),
                        b(&item, "details", false),
                        directory_options(&item, &ctx.auth.owner)?,
                    ),
                    "instructions" => state
                        .paths
                        .project_instructions(&[path.to_string()], opt(&item, "known_digest")),
                    "project" => state
                        .paths
                        .inspect_project(path, project_options(&item, cap)?),
                    "document" => {
                        let mut args = json!({"path":path,"max_chars":cap});
                        for (from, to) in [
                            ("document_cursor", "cursor"),
                            ("document_max_units", "max_units"),
                            ("expected_document_sha256", "expected_sha256"),
                        ] {
                            if let Some(value) = item.get(from) {
                                args[to] = value.clone();
                            }
                        }
                        crate::tools::documents::inspect_checked(&state.paths, &args,&||ctx.check(&state))
                    }
                    "review" => crate::tools::project_review::call(&state,&json!({"action":"scan","path":path,
                        "max_chars":cap,"max_files":item["review_max_files"],"max_findings":item["review_max_findings"]}),&||ctx.check(&state)),
                    name @ ("repo_map"
                    | "repo_symbols"
                    | "project_profile"
                    | "detect_test_commands"
                    | "file_info"
                    | "workspace_doctor") => specialist_sync(&state.paths, name, &item, cap),
                    _ => unreachable!(),
                }
            })
            .await
            .map_err(|error| anyhow::anyhow!("inspection worker failed: {error}"))?
        }
        _ => Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "unknown inspection kind; use an advertised read_text_files kind",
        )),
    }
}

async fn mixed_inspect_batch(
    state: &Arc<AppState>,
    requests: &[Value],
    total_budget: usize,
    ctx: &CallContext,
) -> Result<Value> {
    let parallelism = state.config.work_profile.limits().batch_concurrency;
    let mut remaining = total_budget;
    let mut results = Vec::new();
    let mut errors = 0usize;
    let mut next = 0usize;
    let mut diagnostics = Vec::new();
    while next < requests.len() && remaining >= 1000 {
        ctx.check(state)?;
        let active = parallelism.min(requests.len() - next).min(remaining / 1000);
        let budget = remaining / active;
        let mut workers = tokio::task::JoinSet::new();
        for (index, item) in requests.iter().enumerate().skip(next).take(active) {
            let state = state.clone();
            let ctx = ctx.clone();
            let item = item.clone();
            workers.spawn(async move {
                let result = inspect_one(state, ctx, item, budget).await;
                (index, result)
            });
        }
        let mut wave = Vec::with_capacity(active);
        while let Some(result) = workers.join_next().await {
            wave.push(
                result.map_err(|error| anyhow::anyhow!("inspection worker failed: {error}"))?,
            );
        }
        wave.sort_by_key(|(index, _)| *index);
        ctx.check(state)?;
        for (index, result) in wave {
            let item = &requests[index];
            let kind = match opt(item, "kind").unwrap_or("read") {
                "read" => "read",
                "search" => "search",
                "list" => "list",
                "changes" => "changes",
                "instructions" => "instructions",
                "project" => "project",
                "document" => "document",
                "review" => "review",
                name if SPECIALIST_NAMES.contains(&name) => name,
                _ => "invalid",
            };
            let mut row = match result {
                Ok(value) => json!({"request_index":index,"kind":kind,"result":value}),
                Err(error) => {
                    errors += 1;
                    let message = error.to_string();
                    diagnostics.push((diagnostic_level(&error), kind.to_owned(), message.clone()));
                    json!({"request_index":index,"kind":kind,"error":message.chars().take(500).collect::<String>()})
                }
            };
            let mut used = row.to_string().chars().count();
            if used > budget {
                // Do not silently truncate a JSON result in the middle of a
                // field. The caller can retry the exact item with more budget.
                if row.get("error").is_none() {
                    errors += 1;
                }
                row = json!({"request_index":index,"kind":kind,"truncated":true,
                    "error":"result exceeds shared output budget; retry this item alone or with smaller range"});
                used = row.to_string().chars().count();
            }
            remaining = remaining.saturating_sub(used);
            results.push(row);
        }
        next += active;
    }
    persist_wave_diagnostics(state, "mixed inspection", diagnostics).await?;
    Ok(
        json!({"requested":requests.len(),"completed":results.len(),"succeeded":results.len()-errors,
        "errors":errors,"parallelism":parallelism,"returned_chars":total_budget-remaining,
        "truncated":next<requests.len()||results.iter().any(|row|row["truncated"]==true||row["result"]["truncated"]==true),
        "next_request_index":if next<requests.len(){Some(next)}else{None},"results":results}),
    )
}

async fn read_text_files_batch(
    state: &Arc<AppState>,
    a: &Value,
    ctx: &CallContext,
) -> Result<Value> {
    let limits = state.config.work_profile.limits();
    let requests = a
        .get("requests")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "requests is required",
            )
        })?
        .clone();
    if requests.is_empty() || requests.len() > limits.batch_max_items {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            format!(
                "requests must contain 1 to {} items for the active work profile",
                limits.batch_max_items
            ),
        ));
    }
    let total_budget = u(a, "max_total_chars", limits.batch_default_chars as u64)
        .clamp(1000, limits.batch_max_chars as u64) as usize;
    if requests.iter().any(|item| item.get("kind").is_some()) {
        return mixed_inspect_batch(state, &requests, total_budget, ctx).await;
    }
    let mut remaining = total_budget;
    let mut results = Vec::new();
    let mut errors = 0usize;
    let mut next = 0usize;
    while next < requests.len() && remaining >= 1000 {
        ctx.check(state)?;
        let active = limits
            .batch_concurrency
            .min(requests.len() - next)
            .min((remaining / 1000).max(1));
        let fair_budget = (remaining / active).max(1000);
        let mut workers = tokio::task::JoinSet::new();
        for (index, item) in requests.iter().enumerate().skip(next).take(active) {
            let item = item.clone();
            let state = state.clone();
            let ctx = ctx.clone();
            let cap = u(&item, "max_chars", 10000)
                .clamp(1000, crate::tools::MAX_READ_CHARS as u64)
                .min(fair_budget as u64) as usize;
            workers.spawn(async move {
                let label = opt(&item, "path").unwrap_or("").to_string();
                let result = async {
                    let permit = acquire_slot(&SYNC_TOOL_SLOTS, &state, &ctx).await?;
                    ctx.check(&state)?;
                    tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        ctx.check(&state)?;
                        state.paths.read_text_options(
                            s(&item, "path")?,
                            u(&item, "start_line", 1) as usize,
                            u(&item, "max_lines", 500) as usize,
                            cap,
                            u(&item, "start_char", 0) as usize,
                            read_options(&item)?,
                        )
                    })
                    .await?
                }
                .await;
                (index, label, result)
            });
        }
        let mut completed = Vec::with_capacity(active);
        while let Some(joined) = workers.join_next().await {
            completed.push(joined.map_err(|error| {
                anyhow::anyhow!("read batch worker failed unexpectedly: {error}")
            })?);
        }
        completed.sort_by_key(|(index, _, _)| *index);
        ctx.check(state)?;
        let mut wave_diagnostics = Vec::new();
        for (index, label, result) in completed {
            match result {
                Ok(mut value) => {
                    remaining = remaining
                        .saturating_sub(value["returned_chars"].as_u64().unwrap_or(0) as usize);
                    value
                        .as_object_mut()
                        .unwrap()
                        .insert("request_index".into(), json!(index));
                    results.push(value);
                }
                Err(error) => {
                    errors += 1;
                    let message = error.to_string();
                    let level = diagnostic_level(&error);
                    wave_diagnostics.push((level, label.clone(), message.clone()));
                    results.push(json!({"path":label,"error":message,"returned_chars":0,"truncated":false,"request_index":index}));
                }
            }
        }
        persist_wave_diagnostics(state, "일괄 읽기", wave_diagnostics).await?;
        next += active;
    }
    Ok(json!({
        "requested":requests.len(),
        "completed":results.len(),
        "succeeded":results.len()-errors,
        "errors":errors,
        "parallelism":limits.batch_concurrency,
        "returned_chars":total_budget-remaining,
        "truncated":next<requests.len()||results.iter().any(|r|r["truncated"]==true),
        "next_request_index":if next<requests.len(){Some(next)}else{None},
        "results":results
    }))
}

async fn search_files_batch(state: &Arc<AppState>, a: &Value, ctx: &CallContext) -> Result<Value> {
    let limits = state.config.work_profile.limits();
    let requests = a
        .get("requests")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "requests is required",
            )
        })?
        .clone();
    if requests.is_empty() || requests.len() > limits.batch_max_items {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            format!(
                "requests must contain 1 to {} items for the active work profile",
                limits.batch_max_items
            ),
        ));
    }
    let total_budget = u(a, "max_total_chars", limits.batch_default_chars as u64)
        .clamp(1000, limits.batch_max_chars as u64) as usize;
    let mut remaining = total_budget;
    let mut results = Vec::new();
    let mut errors = 0usize;
    let mut next = 0usize;
    while next < requests.len() && remaining >= 1000 {
        ctx.check(state)?;
        let active = limits
            .batch_concurrency
            .min(requests.len() - next)
            .min((remaining / 1000).max(1));
        let fair_budget = (remaining / active).max(1000);
        let mut workers = tokio::task::JoinSet::new();
        for (index, item) in requests.iter().enumerate().skip(next).take(active) {
            let item = item.clone();
            let paths = state.paths.clone();
            let cap = u(&item, "max_chars", 10000)
                .clamp(1000, crate::tools::MAX_TOOL_OUTPUT as u64)
                .min(fair_budget as u64) as usize;
            workers.spawn(async move {
                let label = opt(&item, "query").unwrap_or("").to_string();
                let result = async {
                    paths
                        .search_options(
                            s(&item, "query")?,
                            opt(&item, "path"),
                            opt(&item, "glob"),
                            b(&item, "regex", false),
                            u(&item, "max_results", 100) as usize,
                            cap,
                            search_options(&item)?,
                        )
                        .await
                }
                .await;
                (index, label, result)
            });
        }
        let mut completed = Vec::with_capacity(active);
        while let Some(joined) = workers.join_next().await {
            completed.push(joined.map_err(|error| {
                anyhow::anyhow!("search batch worker failed unexpectedly: {error}")
            })?);
        }
        completed.sort_by_key(|(index, _, _)| *index);
        let mut wave_diagnostics = Vec::new();
        for (index, label, result) in completed {
            match result {
                Ok(mut value) => {
                    remaining = remaining
                        .saturating_sub(value["returned_chars"].as_u64().unwrap_or(0) as usize);
                    value
                        .as_object_mut()
                        .unwrap()
                        .insert("request_index".into(), json!(index));
                    results.push(value);
                }
                Err(error) => {
                    errors += 1;
                    let message = error.to_string();
                    let level = diagnostic_level(&error);
                    wave_diagnostics.push((level, label.clone(), message.clone()));
                    results.push(json!({"query":label,"error":message,"returned_chars":0,"truncated":false,"request_index":index}));
                }
            }
        }
        persist_wave_diagnostics(state, "일괄 검색", wave_diagnostics).await?;
        next += active;
    }
    Ok(json!({
        "requested":requests.len(),
        "completed":results.len(),
        "succeeded":results.len()-errors,
        "errors":errors,
        "parallelism":limits.batch_concurrency,
        "returned_chars":total_budget-remaining,
        "truncated":next<requests.len()||results.iter().any(|r|r["truncated"]==true),
        "next_request_index":if next<requests.len(){Some(next)}else{None},
        "results":results
    }))
}

// Keep blocking filesystem and mutation operations off Tokio's network workers.
static SYNC_TOOL_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
// A PDF/image helper may allocate up to 512MiB, in addition to snapshots.
// Bound aggregate memory before reading input; waiting document calls do
// not consume a general blocking-worker permit.
static DOCUMENT_TOOL_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

async fn acquire_slot(
    slots: &'static tokio::sync::Semaphore,
    state: &AppState,
    ctx: &CallContext,
) -> Result<tokio::sync::SemaphorePermit<'static>> {
    ctx.check(state)?;
    let waiting = slots.acquire();
    tokio::pin!(waiting);
    loop {
        tokio::select! {
            result=&mut waiting=>{
                let permit=result.map_err(|_|anyhow::anyhow!("tool worker unavailable"))?;
                ctx.check(state)?;
                return Ok(permit);
            }
            _=tokio::time::sleep(Duration::from_millis(100))=>ctx.check(state)?,
        }
    }
}

fn transfer_action(
    state: &Arc<AppState>,
    name: &str,
    args: &Value,
    ctx: &CallContext,
    action: &str,
) -> Result<Value> {
    let owner = &ctx.auth.owner;
    let registry = &state.paths.transfers;
    match action {
        "recovery_status" => Ok(state.paths.transfer_recovery.status(Some(owner))),
        "list" => Ok(registry.list(owner)),
        "status" | "cancel" => {
            let job = registry.get(owner, s(args, "transfer_id")?)?;
            let accepted = action == "cancel" && job.cancel();
            let mut row = job.row();
            if action == "cancel" {
                row["cancel_accepted"] = json!(accepted);
            }
            Ok(row)
        }
        "start" => {
            let operation = match name {
                "copy_path" => "copy",
                "move_path" => "move",
                _ => s(args, "operation")?,
            };
            if !matches!(operation, "copy" | "move") {
                bail!("only copy and move support transfer_action=start");
            }
            let source = s(
                args,
                if name == "path_operation" {
                    "path"
                } else {
                    "source"
                },
            )?;
            let destination = s(args, "destination")?;
            let overwrite = checked_bool(args, "overwrite")?;
            let digest = checked_str(args, "instructions_digest")?;
            let security_mode =
                crate::tools::security::Mode::parse(checked_str(args, "security_mode")?)?;
            let request_id = s(args, "request_id")?;
            if source.len() > 32768
                || destination.len() > 32768
                || digest.is_some_and(|d| d.len() > 256)
            {
                bail!("file transfer arguments exceed bounds");
            }
            // Normalize the durable request independently of status requests
            // and do not retain unrelated caller-supplied values.
            let mut canonical = json!({"operation":operation,"source":source,"destination":destination,"overwrite":overwrite,"instructions_digest":digest,"transfer_action":"start"});
            if security_mode != crate::tools::security::Mode::Inherit {
                canonical["security_mode"] = json!(security_mode.name());
            }
            let (job, fresh) = registry.reserve(owner, request_id, name, &canonical)?;
            if fresh {
                let state = state.clone();
                let auth = ctx.auth.clone();
                let worker = job.clone();
                let request_id = request_id.to_owned();
                tokio::spawn(async move {
                    let _mutation = state.mutation_lane.lock().await;
                    let blocking_state = state.clone();
                    let blocking_job = worker.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        let p = &blocking_state.paths;
                        let a = &blocking_job.args;
                        p.recovery.require_clear(&auth.owner)?;
                        p.transfer_recovery.require_clear()?;
                        if !auth.active(&blocking_state) {
                            blocking_job.cancel();
                        }
                        blocking_state.receipts.execute(
                            &auth.owner,
                            Some(&request_id),
                            &blocking_job.tool,
                            a,
                            || {
                                let operation = s(a, "operation")?;
                                let result = if operation == "copy" {
                                    p.copy_with_progress(
                                        s(a, "source")?,
                                        s(a, "destination")?,
                                        b(a, "overwrite", false),
                                        opt(a, "instructions_digest"),
                                        Some(&blocking_job),
                                        security_mode,
                                        &auth.owner,
                                    )
                                } else {
                                    p.move_with_progress(
                                        s(a, "source")?,
                                        s(a, "destination")?,
                                        b(a, "overwrite", false),
                                        opt(a, "instructions_digest"),
                                        Some(&blocking_job),
                                        security_mode,
                                        &auth.owner,
                                    )
                                };
                                match result {
                                    Err(error)
                                        if error.is::<crate::tools::transfers::Cancelled>() =>
                                    {
                                        Ok(json!({"cancelled":true,"published":false}))
                                    }
                                    other => other,
                                }
                            },
                        )
                    })
                    .await
                    .unwrap_or_else(|error| {
                        Err(anyhow::anyhow!("transfer worker failed: {error}"))
                    });
                    worker.finish(result);
                });
            }
            Ok(job.row())
        }
        other => bail!("unknown transfer_action: {other}"),
    }
}

async fn execute(state: &Arc<AppState>, name: &str, a: &Value, ctx: &CallContext) -> Result<Value> {
    ctx.check(state)?;
    if name == "browser_control" {
        let _capture_guard = if checked_str(a, "action")? == Some("capture") {
            let guard = state.mutation_lane.lock().await;
            ctx.check(state)?;
            state.paths.recovery.require_clear(&ctx.auth.owner)?;
            state.paths.transfer_recovery.require_clear()?;
            Some(guard)
        } else {
            None
        };
        let state_for_check = state.clone();
        let context = ctx.clone();
        return state
            .browser_control
            .call(
                &state.paths,
                &state.processes,
                &ctx.auth.owner,
                a,
                Arc::new(move || context.check(&state_for_check)),
            )
            .await;
    }
    if name == "resumable_copy" {
        if checked_str(a, "action")? == Some("status") {
            return Ok(state.paths.transfer_recovery.status(Some(&ctx.auth.owner)));
        }
        let _mutation = state.mutation_lane.lock().await;
        ctx.check(state)?;
        state.paths.recovery.require_clear(&ctx.auth.owner)?;
        let state = state.clone();
        let ctx = ctx.clone();
        let args = a.clone();
        return tokio::task::spawn_blocking(move || {
            state.paths.transfer_recovery.resumable_copy(
                &state.paths,
                &ctx.auth.owner,
                &args,
                || ctx.check(&state),
            )
        })
        .await?;
    }
    if name == "workflow_inspect" {
        match checked_str(a, "action")?.unwrap_or("inspect") {
            "status" => {
                let id = s(a, "workflow_id")?.to_owned();
                let include_plan = checked_bool(a, "include_plan")?;
                let include_output = checked_bool(a, "include_output")?;
                let permit = acquire_slot(&SYNC_TOOL_SLOTS, state, ctx).await?;
                let state = state.clone();
                let ctx = ctx.clone();
                return tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    ctx.check(&state)?;
                    state.workflows.status(
                        &ctx.auth.owner,
                        &state.paths,
                        &id,
                        include_plan,
                        include_output,
                    )
                })
                .await
                .map_err(|error| anyhow::anyhow!("workflow status worker failed: {error}"))?;
            }
            "list" => {
                let args = a.clone();
                let permit = acquire_slot(&SYNC_TOOL_SLOTS, state, ctx).await?;
                let state = state.clone();
                let ctx = ctx.clone();
                return tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    ctx.check(&state)?;
                    state.workflows.list(&ctx.auth.owner, &state.paths, &args)
                })
                .await
                .map_err(|error| anyhow::anyhow!("workflow list worker failed: {error}"))?;
            }
            "inspect" => {}
            _ => return Err(option_type_error("action", "inspect, status or list")),
        }
    }
    // Polling and cancellation must not wait behind the mutation lane held
    // by a running transfer.
    if matches!(name, "path_operation" | "copy_path" | "move_path")
        && let Some(action) = checked_str(a, "transfer_action")?
    {
        if matches!(action, "recover" | "acknowledge") {
            let _mutation = state.mutation_lane.lock().await;
            ctx.check(state)?;
            let paths = state.paths.clone();
            let owner = ctx.auth.owner.clone();
            let id = s(a, "recovery_id")?.to_owned();
            let digest = checked_str(a, "instructions_digest")?.map(str::to_owned);
            let acknowledge = action == "acknowledge";
            return tokio::task::spawn_blocking(move || {
                paths
                    .transfer_recovery
                    .recover(&paths, &owner, &id, digest.as_deref(), acknowledge)
            })
            .await?;
        }
        return transfer_action(state, name, a, ctx, action);
    }
    // Workflow verification and receipt-backed changes must not interleave.
    // External commands are intentionally not included in this internal lane.
    let _mutation = if matches!(
        name,
        "workflow_apply"
            | "workflow_inspect"
            | "apply_patch"
            | "undo_edit"
            | "write_text_file"
            | "replace_text"
            | "make_directory"
            | "move_path"
            | "copy_path"
            | "delete_path"
            | "translation_batch"
            | "translation_review_batch"
            | "path_operation"
    ) || name == "document_operation"
        || (name == "system_control" && opt(a, "action") == Some("registry_set"))
        || (name == "desktop_control" && opt(a, "action") == Some("capture"))
    {
        Some(state.mutation_lane.lock().await)
    } else {
        None
    };
    ctx.check(state)?;
    let p = &state.paths;
    // Do not compound a partially applied edit through internal mutations.
    // Reading and inspection remain available; recovery must name its ID.
    if matches!(
        name,
        "workflow_apply"
            | "apply_patch"
            | "write_text_file"
            | "replace_text"
            | "make_directory"
            | "move_path"
            | "copy_path"
            | "delete_path"
            | "path_operation"
    ) || name == "document_operation"
        || (name == "system_control" && opt(a, "action") == Some("registry_set"))
        || (name == "desktop_control" && opt(a, "action") == Some("capture"))
        || (matches!(name, "translation_batch" | "translation_review_batch")
            && opt(a, "action") != Some("status"))
    {
        p.recovery.require_clear(&ctx.auth.owner)?;
        p.transfer_recovery.require_clear()?;
    }
    match name {
        "server_status" => {
            let mut status = state.status();
            status["interrupted_edit"] = p.recovery.status(Some(&ctx.auth.owner));
            status["interrupted_transfer"] = p.transfer_recovery.status(Some(&ctx.auth.owner));
            Ok(status)
        }
        "read_text_files" => read_text_files_batch(state, a, ctx).await,
        "workflow_inspect" => state.workflows.inspect(&ctx.auth.owner, p, a).await,
        "workflow_apply" => {
            state
                .workflows
                .apply(&ctx.auth.owner, p, &state.processes, a)
                .await
        }
        "search_files" => match checked_str(a, "action")?.unwrap_or("search") {
            "search" => {
                p.search_options(
                    s(a, "query")?,
                    opt(a, "path"),
                    opt(a, "glob"),
                    b(a, "regex", false),
                    u(a, "max_results", 200) as usize,
                    u(a, "max_chars", 20000) as usize,
                    search_options(a)?,
                )
                .await
            }
            "start" => {
                let result = p
                    .start_search_session(
                        &ctx.auth.owner,
                        s(a, "query")?,
                        opt(a, "path"),
                        opt(a, "glob"),
                        b(a, "regex", false),
                        checked_usize(a, "session_max_results")?.unwrap_or(5000),
                        checked_usize(a, "session_max_chars")?.unwrap_or(1000000),
                        search_options(a)?,
                    )
                    .await?;
                if !ctx.active(state) {
                    let _ = p
                        .search_session_page(
                            &ctx.auth.owner,
                            result["search_id"].as_str().unwrap_or(""),
                            0,
                            1,
                            1000,
                            0,
                            true,
                        )
                        .await;
                    ctx.check(state)?;
                }
                Ok(result)
            }
            action @ ("status" | "cancel") => {
                p.search_session_page(
                    &ctx.auth.owner,
                    s(a, "search_id")?,
                    checked_usize(a, "cursor")?.unwrap_or(0),
                    u(a, "max_results", 200) as usize,
                    u(a, "max_chars", 20000) as usize,
                    u(a, "wait_seconds", 0),
                    action == "cancel",
                )
                .await
            }
            "list" => Ok(p.list_search_sessions(&ctx.auth.owner)),
            "close" => p.close_search_session(&ctx.auth.owner, s(a, "search_id")?),
            other => bail!("unknown search action: {other}"),
        },
        "search_files_batch" => search_files_batch(state, a, ctx).await,
        "show_changes" => {
            p.git_changes(opt(a, "path"), u(a, "max_output_chars", 100000) as usize)
                .await
        }
        "git_status" | "git_diff" => {
            specialist_git(
                p,
                name,
                a,
                checked_usize(a, "max_chars")?.unwrap_or(if name == "git_status" {
                    10000
                } else {
                    20000
                }),
            )
            .await
        }
        "exec_command" | "run_command" => {
            let cwd = p.resolve(opt(a, "cwd"))?;
            p.require_read(&cwd)?;
            p.require_write(&cwd)?;
            let references = opt(a, "cwd").into_iter().collect::<Vec<_>>();
            p.require_context(
                &references,
                std::slice::from_ref(&cwd),
                opt(a, "instructions_digest"),
            )?;
            let launch = parse_launch(p, a, &cwd)?;
            let enable_stdin = checked_bool(a, "enable_stdin")?;
            let max_runtime = managed_runtime(a)?;
            if checked_bool(a, "terminal")? {
                if name != "exec_command" || !checked_bool(a, "background")? {
                    return Err(option_type_error(
                        "terminal",
                        "used with exec_command background=true or start_process",
                    ));
                }
                let (columns, rows) = terminal_dimensions(a)?;
                let result = state
                    .processes
                    .start_terminal(
                        &ctx.auth.owner,
                        launch.launch(),
                        &cwd,
                        max_runtime,
                        columns,
                        rows,
                    )
                    .await?;
                if !ctx.active(state) {
                    let _ = state
                        .processes
                        .stop(
                            Some(&ctx.auth.owner),
                            result["process_id"].as_str().unwrap_or(""),
                        )
                        .await;
                    ctx.check(state)?;
                }
                return Ok(result);
            }
            if name == "exec_command" && b(a, "background", false) {
                ctx.check(state)?;
                let result = state.processes.start_launch(
                    &ctx.auth.owner,
                    launch.launch(),
                    &cwd,
                    enable_stdin,
                    max_runtime,
                )?;
                checked_process_handoff(state, ctx, result).await
            } else if let Some(wait) = a.get("background_after_seconds").filter(|v| !v.is_null()) {
                let wait = wait
                    .as_u64()
                    .filter(|v| (1..=20).contains(v))
                    .ok_or_else(|| {
                        crate::tool_error::user(
                            crate::tool_error::ToolErrorKind::InvalidInput,
                            "background_after_seconds must be between 1 and 20",
                        )
                    })?;
                ctx.check(state)?;
                let started = state.processes.start_launch(
                    &ctx.auth.owner,
                    launch.launch(),
                    &cwd,
                    enable_stdin,
                    max_runtime,
                )?;
                let id = started["process_id"]
                    .as_str()
                    .context("background process missing ID")?;
                let waited = state
                    .processes
                    .wait_status_checked(
                        Some(&ctx.auth.owner),
                        id,
                        u(a, "max_output_chars", 100000) as usize,
                        Some(0),
                        wait,
                        true,
                        || ctx.check(state),
                    )
                    .await;
                // Until a process ID is returned, the caller cannot manage
                // the new job. Cancel or failed handoff must reap it.
                let mut row = match waited {
                    Ok(row) => row,
                    Err(error) => {
                        state
                            .processes
                            .stop(Some(&ctx.auth.owner), id)
                            .await
                            .with_context(|| {
                                format!("could not clean up undelivered process {id} after {error}")
                            })?;
                        return Err(error);
                    }
                };
                row["background_continues"] = json!(row["status"] == "running");
                checked_process_handoff(state, ctx, row).await
            } else {
                if enable_stdin {
                    return Err(option_type_error(
                        "enable_stdin",
                        "used only with a managed background process",
                    ));
                }
                if max_runtime.is_some() {
                    bail!(
                        "max_runtime_seconds requires a managed background process; use timeout_seconds for synchronous execution"
                    );
                }
                state
                    .processes
                    .run_launch(
                        launch.launch(),
                        &cwd,
                        u(a, "timeout_seconds", 120),
                        u(a, "max_output_chars", 100000) as usize,
                    )
                    .await
            }
        }
        "start_process" => {
            let cwd = p.resolve(opt(a, "cwd"))?;
            p.require_read(&cwd)?;
            p.require_write(&cwd)?;
            let references = opt(a, "cwd").into_iter().collect::<Vec<_>>();
            p.require_context(
                &references,
                std::slice::from_ref(&cwd),
                opt(a, "instructions_digest"),
            )?;
            let launch = parse_launch(p, a, &cwd)?;
            if checked_bool(a, "terminal")? {
                let (columns, rows) = terminal_dimensions(a)?;
                let result = state
                    .processes
                    .start_terminal(
                        &ctx.auth.owner,
                        launch.launch(),
                        &cwd,
                        managed_runtime(a)?,
                        columns,
                        rows,
                    )
                    .await?;
                if !ctx.active(state) {
                    let _ = state
                        .processes
                        .stop(
                            Some(&ctx.auth.owner),
                            result["process_id"].as_str().unwrap_or(""),
                        )
                        .await;
                    ctx.check(state)?;
                }
                return Ok(result);
            }
            ctx.check(state)?;
            let result = state.processes.start_launch(
                &ctx.auth.owner,
                launch.launch(),
                &cwd,
                checked_bool(a, "enable_stdin")?,
                managed_runtime(a)?,
            )?;
            checked_process_handoff(state, ctx, result).await
        }
        "process_status" => {
            process_status_action(
                state,
                a,
                &ctx.auth.owner,
                checked_str(a, "action")?.unwrap_or("status"),
            )
            .await
        }
        "list_processes" => Ok(state.processes.list(Some(&ctx.auth.owner)).await),
        "stop_process" => {
            state
                .processes
                .stop(Some(&ctx.auth.owner), s(a, "process_id")?)
                .await
        }
        "process_control" => match s(a, "action")? {
            "list" => Ok(state.processes.list(Some(&ctx.auth.owner)).await),
            action @ ("status" | "input" | "status_batch" | "resize") => {
                process_status_action(state, a, &ctx.auth.owner, action).await
            }
            "stop" => {
                state
                    .processes
                    .stop(Some(&ctx.auth.owner), s(a, "process_id")?)
                    .await
            }
            x => bail!("unknown process action: {x}"),
        },
        _ => {
            let document_permit = if name == "inspect_document"
                || (name == "document_operation" && opt(a, "action") != Some("diagnostic_export"))
            {
                Some(acquire_slot(&DOCUMENT_TOOL_SLOTS, state, ctx).await?)
            } else {
                None
            };
            let permit = acquire_slot(&SYNC_TOOL_SLOTS, state, ctx).await?;
            let state = state.clone();
            let name = name.to_owned();
            let args = a.clone();
            let ctx = ctx.clone();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let _document_permit = document_permit;
                ctx.check(&state)?;
                execute_sync(&state, &name, &args, &ctx)
            })
            .await
            .map_err(|error| anyhow::anyhow!("tool worker failed: {error}"))?
        }
    }
}

async fn checked_process_handoff(
    state: &Arc<AppState>,
    ctx: &CallContext,
    result: Value,
) -> Result<Value> {
    if let Err(error) = ctx.check(state) {
        if let Some(id) = result["process_id"].as_str() {
            state
                .processes
                .stop(Some(&ctx.auth.owner), id)
                .await
                .with_context(|| {
                    format!("could not clean up undelivered process {id} after {error}")
                })?;
        }
        return Err(error);
    }
    Ok(result)
}

fn execute_sync(state: &Arc<AppState>, name: &str, a: &Value, ctx: &CallContext) -> Result<Value> {
    let p = &state.paths;
    match name {
        "task_plan" => p.task_plans.call(p, &ctx.auth.owner, a),
        "desktop_control" => {
            crate::tools::desktop::call(a, state.desktop_control_enabled, p, &|| ctx.check(state))
        }
        "inspect_document" => crate::tools::documents::inspect_checked(p, a, &|| ctx.check(state)),
        "document_operation" if opt(a, "action") == Some("diagnostic_export") => {
            crate::tools::project_review::export(state, a, &|| ctx.check(state))
        }
        "document_operation" => crate::tools::document_operations::call(p, a, &|| ctx.check(state)),
        "system_control" => crate::tools::system_control::call(state, a, &|| ctx.check(state)),
        "project_review" => crate::tools::project_review::call(state, a, &|| ctx.check(state)),
        "list_roots" => Ok(json!({"roots":p.roots()})),
        "repo_map"
        | "repo_symbols"
        | "project_profile"
        | "detect_test_commands"
        | "file_info"
        | "workspace_doctor" => {
            specialist_sync(p, name, a, checked_usize(a, "max_chars")?.unwrap_or(10000))
        }
        "open_workspace" => {
            let entries = match a.get("first_page_entries") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .filter(|limit| (1..=50).contains(limit))
                        .ok_or_else(|| {
                            crate::tool_error::user(
                                crate::tool_error::ToolErrorKind::InvalidInput,
                                "first_page_entries must be an integer between 1 and 50",
                            )
                        })? as usize,
                ),
            };
            let mut result = if checked_bool(a, "analyze_project")? {
                p.open_workspace_options(
                    s(a, "path")?,
                    entries,
                    Some(project_options(
                        a,
                        checked_usize(a, "analysis_max_chars")?.unwrap_or(20000),
                    )?),
                )?
            } else {
                p.open_workspace(s(a, "path")?, entries)?
            };
            let recovery = p.recovery.status(Some(&ctx.auth.owner));
            if recovery["pending"] == true {
                result["interrupted_edit"] = recovery;
            }
            let transfer = p.transfer_recovery.status(Some(&ctx.auth.owner));
            if transfer["pending"] == true {
                result["interrupted_transfer"] = transfer;
            }
            Ok(result)
        }
        "project_instructions" => {
            let paths: Vec<String> = a
                .get("paths")
                .and_then(Value::as_array)
                .map(|v| {
                    v.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            p.project_instructions(&paths, opt(a, "known_digest"))
        }
        "list_directory" => p.list_directory_options(
            opt(a, "path"),
            u(a, "max_entries", 100) as usize,
            opt(a, "cursor"),
            b(a, "details", false),
            directory_options(a, &ctx.auth.owner)?,
        ),
        "read_text_file" => p.read_text_options(
            s(a, "path")?,
            u(a, "start_line", 1) as usize,
            u(a, "max_lines", 2000) as usize,
            u(a, "max_chars", 20000) as usize,
            u(a, "start_char", 0) as usize,
            read_options(a)?,
        ),
        "apply_patch" => {
            let strict_context = checked_bool(a, "strict_context")?;
            if checked_bool(a, "dry_run")? {
                return crate::patch::preview(
                    p,
                    s(a, "patch")?,
                    opt(a, "instructions_digest"),
                    strict_context,
                );
            }
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.apply_patch_options(
                        &ctx.auth.owner,
                        s(a, "patch")?,
                        opt(a, "instructions_digest"),
                        None,
                        strict_context,
                    )
                })
        }
        "undo_edit" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.undo_edit(
                        &ctx.auth.owner,
                        opt(a, "edit_id"),
                        opt(a, "instructions_digest"),
                    )
                })
        }
        "write_text_file" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.write_text(
                        s(a, "path")?,
                        s(a, "content")?,
                        b(a, "create_parents", true),
                        opt(a, "instructions_digest"),
                    )
                })
        }
        "replace_text" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.replace_text_expected(
                        s(a, "path")?,
                        s(a, "old")?,
                        s(a, "new")?,
                        u(a, "count", 0) as usize,
                        opt(a, "instructions_digest"),
                        checked_usize(a, "expected_occurrences")?,
                    )
                })
        }
        "make_directory" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.mkdir(
                        s(a, "path")?,
                        b(a, "parents", true),
                        opt(a, "instructions_digest"),
                    )
                })
        }
        "move_path" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.move_with_progress(
                        s(a, "source")?,
                        s(a, "destination")?,
                        b(a, "overwrite", false),
                        opt(a, "instructions_digest"),
                        None,
                        crate::tools::security::Mode::parse(checked_str(a, "security_mode")?)?,
                        &ctx.auth.owner,
                    )
                })
        }
        "copy_path" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.copy_with_progress(
                        s(a, "source")?,
                        s(a, "destination")?,
                        b(a, "overwrite", false),
                        opt(a, "instructions_digest"),
                        None,
                        crate::tools::security::Mode::parse(checked_str(a, "security_mode")?)?,
                        &ctx.auth.owner,
                    )
                })
        }
        "delete_path" => {
            state
                .receipts
                .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                    p.delete(
                        s(a, "path")?,
                        b(a, "recursive", false),
                        s(a, "confirm_path")?,
                        opt(a, "instructions_digest"),
                    )
                })
        }
        "translation_batch" => {
            if opt(a, "action") == Some("status") {
                translation_workflow::execute(p, WorkflowKind::Translation, a)
            } else {
                state
                    .receipts
                    .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                        translation_workflow::execute(p, WorkflowKind::Translation, a)
                    })
            }
        }
        "translation_review_batch" => {
            if opt(a, "action") == Some("status") {
                translation_workflow::execute(p, WorkflowKind::Review, a)
            } else {
                state
                    .receipts
                    .execute(&ctx.auth.owner, opt(a, "request_id"), name, a, || {
                        translation_workflow::execute(p, WorkflowKind::Review, a)
                    })
            }
        }
        "path_operation" => {
            state
                .receipts
                .execute(
                    &ctx.auth.owner,
                    opt(a, "request_id"),
                    name,
                    a,
                    || match s(a, "operation")? {
                        "mkdir" => p.mkdir(
                            s(a, "path")?,
                            b(a, "parents", true),
                            opt(a, "instructions_digest"),
                        ),
                        "copy" => p.copy_with_progress(
                            s(a, "path")?,
                            s(a, "destination")?,
                            b(a, "overwrite", false),
                            opt(a, "instructions_digest"),
                            None,
                            crate::tools::security::Mode::parse(checked_str(a, "security_mode")?)?,
                            &ctx.auth.owner,
                        ),
                        "move" => p.move_with_progress(
                            s(a, "path")?,
                            s(a, "destination")?,
                            b(a, "overwrite", false),
                            opt(a, "instructions_digest"),
                            None,
                            crate::tools::security::Mode::parse(checked_str(a, "security_mode")?)?,
                            &ctx.auth.owner,
                        ),
                        "delete" => p.delete(
                            s(a, "path")?,
                            b(a, "recursive", false),
                            s(a, "confirm_path")?,
                            opt(a, "instructions_digest"),
                        ),
                        x => bail!("unknown path operation: {x}"),
                    },
                )
        }
        _ => bail!("Unknown tool: {name}"),
    }
}

#[cfg(test)]
fn warning(message: &str) -> bool {
    crate::tool_error::expected_user_message(message)
}

fn diagnostic_level(error: &anyhow::Error) -> &'static str {
    crate::tool_error::classify(error)
}

async fn call_tool(
    state: &Arc<AppState>,
    name: &str,
    args: Value,
    meta: Option<&Value>,
    ctx: &CallContext,
) -> Result<Value> {
    let browser = state.browser.snapshot();
    let session = state.chats.begin(meta, name, Some(&browser));
    let started = Instant::now();
    let result = execute(state, name, &args, ctx).await;
    match result {
        Ok(value) => {
            let truncated = value
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            state.chats.end(
                session.as_deref(),
                "ok",
                0,
                started.elapsed().as_millis(),
                truncated,
            );
            Ok(json!({"content":[],"structuredContent":value}))
        }
        Err(error) => {
            let message = trunc(&format!("Error executing tool {name}: {error}"), 500);
            state.chats.end(
                session.as_deref(),
                "error",
                message.chars().count(),
                started.elapsed().as_millis(),
                false,
            );
            if !ctx.active(state) {
                return Err(error);
            }
            let level = diagnostic_level(&error);
            let diagnostic_state = state.clone();
            let diagnostic_name = name.to_owned();
            let diagnostic_message = format!("Error executing tool {name}: {error:#}");
            if let Err(error) = tokio::task::spawn_blocking(move || {
                diagnostic_state.diagnostics.record(
                    level,
                    "MCP 도구",
                    &diagnostic_name,
                    &diagnostic_message,
                );
            })
            .await
            {
                eprintln!("warning: diagnostic worker failed: {error}");
            }
            Ok(json!({"content":[{"type":"text","text":message}],"isError":true}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ToolCatalog, tool_count, tool_descriptors, warning};
    use crate::config::WorkProfile;
    use serde_json::Value;

    #[test]
    fn expected_tool_rejections_are_warnings() {
        assert!(warning(
            "Error executing tool show_changes: Path is not inside a Git repository: D:\\work"
        ));
        assert!(warning(
            "fatal: not a git repository (or any of the parent directories): .git"
        ));
        assert!(warning(
            "Error executing tool read_text_file: File is larger than 8388608 bytes"
        ));
        assert!(warning(
            "Error executing tool read_text_file: File not found: D:\\work\\missing.png"
        ));
        assert!(warning(
            "Error executing tool read_text_file: Path is not a file: D:\\work\\images"
        ));
        assert!(warning(
            "Error executing tool apply_patch: Patch contains no file operations"
        ));
        assert!(warning(
            "Error executing tool apply_patch: C:\\work\\existing.txt"
        ));
        assert!(!warning(
            "Error executing tool apply_patch: rollback failed after an I/O fault"
        ));
    }

    #[test]
    fn translation_tools_are_distinct_and_available_in_both_modes() {
        for (mode, count) in [("compact", 24), ("full", 43)] {
            let tools = tool_descriptors(mode, WorkProfile::Balanced);
            assert_eq!(tools.len(), count);
            assert_eq!(tools.len(), tool_count(mode));
            assert_eq!(
                tools
                    .iter()
                    .any(|tool| tool["name"] == "project_instructions"),
                mode == "full"
            );
            let translation = tools
                .iter()
                .find(|tool| tool["name"] == "translation_batch")
                .unwrap();
            let review = tools
                .iter()
                .find(|tool| tool["name"] == "translation_review_batch")
                .unwrap();
            assert!(tools.iter().any(|tool| tool["name"] == "workflow_inspect"));
            assert!(tools.iter().any(|tool| tool["name"] == "workflow_apply"));
            assert!(
                translation["description"]
                    .as_str()
                    .unwrap()
                    .contains("Never use this for review-only work")
            );
            assert!(
                review["description"]
                    .as_str()
                    .unwrap()
                    .contains("Never use this to create")
            );
            for tool in tools {
                assert!(tool.get("execution").is_none());
                assert!(tool.get("_meta").is_none());
                assert!(
                    tool["title"]
                        .as_str()
                        .is_some_and(|value| !value.is_empty())
                );
                assert_eq!(tool["outputSchema"]["type"], "object");
                assert_ne!(
                    tool["outputSchema"],
                    serde_json::json!({"type":"object","additionalProperties":true})
                );
            }
        }
    }

    #[test]
    fn catalog_reuses_the_public_schema_and_preserves_request_ids() {
        for (mode, profile) in [("compact", WorkProfile::Safe), ("full", WorkProfile::Fast)] {
            let catalog = ToolCatalog::new(mode, profile).unwrap();
            for id in [
                serde_json::json!(17),
                serde_json::json!("x\n\"y"),
                Value::Null,
            ] {
                let event = catalog.list_event(&id);
                let json = std::str::from_utf8(&event)
                    .unwrap()
                    .strip_prefix("event: message\ndata: ")
                    .unwrap()
                    .strip_suffix("\n\n")
                    .unwrap();
                let result = serde_json::from_str::<Value>(json).unwrap();
                assert_eq!(result["jsonrpc"], "2.0");
                assert_eq!(result["id"], id);
                assert_eq!(
                    result["result"]["tools"],
                    serde_json::json!(tool_descriptors(mode, profile))
                );
            }
        }
    }

    #[test]
    fn work_profile_changes_batch_schema_without_adding_tools() {
        let fast = tool_descriptors("compact", WorkProfile::Fast);
        let balanced = tool_descriptors("compact", WorkProfile::Balanced);
        let safe = tool_descriptors("compact", WorkProfile::Safe);
        assert_eq!(fast.len(), balanced.len());
        assert_eq!(balanced.len(), safe.len());
        let batch_max = |tools: &[Value]| {
            tools
                .iter()
                .find(|tool| tool["name"] == "read_text_files")
                .unwrap()["inputSchema"]["properties"]["requests"]["maxItems"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(batch_max(&fast), 64);
        assert_eq!(batch_max(&balanced), 32);
        assert_eq!(batch_max(&safe), 10);
    }
}
