use crate::{
    AppState,
    config::Config,
    state::now,
    storage::{atomic_write, read_optional_json, sha256},
};
use anyhow::{Result, bail};
use axum::{
    Json,
    extract::{Form, Query, State},
    http::{
        HeaderMap, StatusCode,
        header::{AUTHORIZATION, LOCATION},
    },
    response::{Html, IntoResponse, Response},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use parking_lot::Mutex;
use rand::RngCore;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use subtle::ConstantTimeEq;
use url::Url;

const ACCESS_TTL: u64 = 3600;
const REFRESH_TTL: u64 = 30 * 86400;
const AUTH_TTL: u64 = 300;
const MAX_OAUTH_STORE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CLIENT_METADATA_BYTES: usize = 16 * 1024;
const MAX_CLIENTS: usize = 256;
const MAX_EPHEMERAL_REQUESTS: usize = 256;
const MAX_TOKEN_RECORDS: usize = 4096;

#[derive(Clone)]
struct Pending {
    client: Value,
    params: HashMap<String, String>,
    expires: u64,
}
#[derive(Clone)]
struct Code {
    client_id: String,
    scopes: Vec<String>,
    challenge: String,
    redirect_uri: String,
    resource: String,
    expires: u64,
}

pub struct OAuth {
    path: PathBuf,
    data: Mutex<Value>,
    unavailable: AtomicBool,
    pending: Mutex<HashMap<String, Pending>>,
    codes: Mutex<HashMap<String, Code>>,
    pub public_endpoint: String,
    pub issuer: String,
    pub owner_token: String,
}

fn empty() -> Value {
    json!({"version":1,"clients":{},"access_tokens":{},"refresh_tokens":{}})
}
fn hash(value: &str) -> String {
    sha256(value.as_bytes())
}
fn token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    format!("{prefix}-{}", URL_SAFE_NO_PAD.encode(bytes))
}

impl OAuth {
    pub fn load(config: &Config) -> Result<Self> {
        let path = config.data_dir.join("webjk.oauth.json");
        let data = read_optional_json::<Value>(&path, MAX_OAUTH_STORE_BYTES as usize)?
            .unwrap_or_else(empty);
        if data["version"] != 1
            || !["clients", "access_tokens", "refresh_tokens"]
                .iter()
                .all(|k| data[*k].is_object())
        {
            bail!("OAuth 상태 파일이 손상되었습니다")
        }
        let this = Self {
            path,
            data: Mutex::new(data),
            unavailable: AtomicBool::new(false),
            pending: Default::default(),
            codes: Default::default(),
            public_endpoint: config.oauth.public_endpoint.clone(),
            issuer: config.issuer(),
            owner_token: config.oauth.owner_token.clone(),
        };
        this.persist(&this.data.lock())?;
        Ok(this)
    }
    fn persist(&self, data: &Value) -> Result<()> {
        let payload = serde_json::to_vec_pretty(data)?;
        if payload.len() as u64 > MAX_OAUTH_STORE_BYTES {
            bail!("OAuth state exceeds {MAX_OAUTH_STORE_BYTES} bytes")
        }
        atomic_write(&self.path, &payload)
    }

    // Publish the in-memory state only after the durable replacement succeeds.
    // A possibly ambiguous filesystem failure disables authentication until reload.
    fn mutate<T>(&self, change: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
        let mut current = self.data.lock();
        if self.unavailable.load(Ordering::Acquire) {
            bail!("OAuth storage unavailable; existing state preserved")
        }
        let mut next = current.clone();
        let result = change(&mut next)?;
        if next != *current {
            let payload = serde_json::to_vec_pretty(&next)?;
            if payload.len() as u64 > MAX_OAUTH_STORE_BYTES {
                bail!("OAuth state exceeds {MAX_OAUTH_STORE_BYTES} bytes")
            }
            if let Err(error) = atomic_write(&self.path, &payload) {
                self.unavailable.store(true, Ordering::Release);
                return Err(error);
            }
            *current = next;
        }
        Ok(result)
    }
    pub fn stats(&self) -> Value {
        self.cleanup_tokens();
        let d = self.data.lock();
        json!({"clients":d["clients"].as_object().map(Map::len).unwrap_or(0),"access_tokens":d["access_tokens"].as_object().map(Map::len).unwrap_or(0),"refresh_tokens":d["refresh_tokens"].as_object().map(Map::len).unwrap_or(0)})
    }
    fn cleanup_tokens(&self) {
        let timestamp = now();
        let expired = {
            let d = self.data.lock();
            ["access_tokens", "refresh_tokens"].iter().any(|key| {
                d[*key].as_object().is_some_and(|map| {
                    map.values()
                        .any(|v| v["expires_at"].as_u64().unwrap_or(0) <= timestamp)
                })
            })
        };
        if expired {
            let _ = self.mutate(|d| {
                for key in ["access_tokens", "refresh_tokens"] {
                    if let Some(map) = d[key].as_object_mut() {
                        map.retain(|_, v| v["expires_at"].as_u64().unwrap_or(0) > timestamp);
                    }
                }
                Ok(())
            });
        }
    }
    // Stable grant identity survives refresh rotation. Never use a raw bearer
    // token as a session owner or persist it in a session/receipt.
    fn grant_owner(record: &Value) -> Option<String> {
        let grant = record["grant_id"]
            .as_str()
            .or_else(|| record["pair_id"].as_str())?;
        let client = record["client_id"].as_str()?;
        let subject = record["subject"].as_str()?;
        let resource = record["resource"].as_str()?;
        if grant.is_empty() || client.is_empty() || subject.is_empty() || resource.is_empty() {
            return None;
        }
        Some(sha256(
            &serde_json::to_vec(&(grant, client, subject, resource)).ok()?,
        ))
    }

    pub fn access_owner(&self, digest: &str) -> Option<String> {
        let d = self.data.lock();
        if self.unavailable.load(Ordering::Acquire) {
            return None;
        }
        let r = d["access_tokens"].get(digest)?;
        if r["resource"] != self.public_endpoint || r["expires_at"].as_u64().unwrap_or(0) <= now() {
            return None;
        }
        Self::grant_owner(r)
    }

    #[cfg(test)]
    pub fn valid_access(&self, value: &str) -> bool {
        self.access_owner(&hash(value)).is_some()
    }
    fn client(&self, id: &str) -> Option<Value> {
        let d = self.data.lock();
        if self.unavailable.load(Ordering::Acquire) {
            return None;
        }
        d["clients"].get(id).cloned()
    }
    fn save_client(&self, client: Value) -> Result<()> {
        let id = client["client_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("client_id is missing"))?
            .to_string();
        self.mutate(|data| {
            let clients = data["clients"]
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("OAuth client store is invalid"))?;
            if !clients.contains_key(&id) && clients.len() >= MAX_CLIENTS {
                bail!("OAuth client limit ({MAX_CLIENTS}) reached")
            }
            clients.insert(id, client);
            Ok(())
        })
    }
    fn issue(
        &self,
        client_id: &str,
        scopes: Vec<String>,
        resource: &str,
        consume: Option<&str>,
    ) -> Result<Value> {
        self.mutate(|d| {
        let grant_id = if let Some(old) = consume {
            let key = hash(old);
            let record = d["refresh_tokens"].get(&key).ok_or_else(|| anyhow::anyhow!("invalid_grant"))?;
            if record["client_id"] != client_id || record["resource"] != resource ||
                record["expires_at"].as_u64().unwrap_or(0) <= now() ||
                scopes.iter().any(|scope| !record["scopes"].as_array()
                    .is_some_and(|allowed| allowed.iter().any(|v| v.as_str() == Some(scope.as_str())))) {
                bail!("invalid_grant")
            }
            let grant = record["grant_id"].as_str().or_else(|| record["pair_id"].as_str())
                .ok_or_else(|| anyhow::anyhow!("invalid_grant"))?.to_owned();
            d["refresh_tokens"].as_object_mut().unwrap().remove(&key);
            grant
        } else { uuid::Uuid::new_v4().simple().to_string() };
        let access = token("access");
        let refresh = token("refresh");
        for key in ["access_tokens", "refresh_tokens"] {
            let map = d[key]
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("OAuth token store is invalid"))?;
            if map.len() >= MAX_TOKEN_RECORDS
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, value)| value["expires_at"].as_u64().unwrap_or(0))
                    .map(|(key, _)| key.clone())
            {
                map.remove(&oldest);
            }
        }
        let pair = uuid::Uuid::new_v4().simple().to_string();
        let common = json!({"pair_id":pair,"grant_id":grant_id,"client_id":client_id,"scopes":scopes,"resource":resource,"subject":"owner","claims":{"iss":self.issuer}});
        let mut a = common.clone();
        a.as_object_mut()
            .unwrap()
            .insert("expires_at".into(), json!(now() + ACCESS_TTL));
        let mut r = common;
        r.as_object_mut()
            .unwrap()
            .insert("expires_at".into(), json!(now() + REFRESH_TTL));
        d["access_tokens"]
            .as_object_mut()
            .unwrap()
            .insert(hash(&access), a);
        d["refresh_tokens"]
            .as_object_mut()
            .unwrap()
            .insert(hash(&refresh), r);
        Ok(
            json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"scope":scopes.join(" "),"refresh_token":refresh}),
        )
        })
    }
    fn cleanup_ephemeral(&self) {
        let timestamp = now();
        self.pending.lock().retain(|_, p| p.expires > timestamp);
        self.codes.lock().retain(|_, c| c.expires > timestamp)
    }
    fn insert_pending(&self, key: String, value: Pending) {
        let mut pending = self.pending.lock();
        if pending.len() >= MAX_EPHEMERAL_REQUESTS
            && let Some(oldest) = pending
                .iter()
                .min_by_key(|(_, request)| request.expires)
                .map(|(key, _)| key.clone())
        {
            pending.remove(&oldest);
        }
        pending.insert(key, value);
    }
    fn insert_code(&self, key: String, value: Code) {
        let mut codes = self.codes.lock();
        if codes.len() >= MAX_EPHEMERAL_REQUESTS
            && let Some(oldest) = codes
                .iter()
                .min_by_key(|(_, code)| code.expires)
                .map(|(key, _)| key.clone())
        {
            codes.remove(&oldest);
        }
        codes.insert(key, value);
    }
    pub fn allowed_host(&self, authority: &str) -> bool {
        let parsed = Url::parse(&format!("http://{authority}"));
        let host = parsed
            .ok()
            .and_then(|u| u.host_str().map(str::to_lowercase))
            .unwrap_or_default();
        if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return true;
        }
        [&self.public_endpoint, &self.issuer]
            .iter()
            .filter_map(|v| Url::parse(v).ok())
            .filter_map(|u| u.host_str().map(str::to_lowercase))
            .any(|h| h == host)
    }
    pub fn store_check(&self) -> (bool, String) {
        match read_optional_json::<Value>(&self.path, MAX_OAUTH_STORE_BYTES as usize)
            .ok()
            .flatten()
        {
            Some(v) if v.is_object() => (true, self.path.display().to_string()),
            _ => (
                false,
                format!("OAuth 저장소를 읽을 수 없습니다: {}", self.path.display()),
            ),
        }
    }
}

#[allow(clippy::result_large_err)]
fn oauth(state: &AppState) -> Result<&OAuth, Response> {
    state
        .oauth
        .as_ref()
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())
}
fn error(status: StatusCode, code: &str, description: &str) -> Response {
    (
        status,
        Json(json!({"error":code,"error_description":description})),
    )
        .into_response()
}

pub async fn protected(State(state): State<Arc<AppState>>) -> Response {
    let o = match oauth(&state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    Json(json!({"resource":o.public_endpoint,"authorization_servers":[o.issuer],"scopes_supported":["wjk"],"bearer_methods_supported":["header"]})).into_response()
}
pub async fn metadata(State(state): State<Arc<AppState>>) -> Response {
    let o = match oauth(&state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    Json(json!({"issuer":o.issuer,"authorization_endpoint":format!("{}/authorize",o.issuer),"token_endpoint":format!("{}/token",o.issuer),"registration_endpoint":format!("{}/register",o.issuer),"revocation_endpoint":format!("{}/revoke",o.issuer),"response_types_supported":["code"],"grant_types_supported":["authorization_code","refresh_token"],"code_challenge_methods_supported":["S256"],"token_endpoint_auth_methods_supported":["none","client_secret_post","client_secret_basic"],"scopes_supported":["wjk"]})).into_response()
}

pub async fn register(State(state): State<Arc<AppState>>, Json(mut body): Json<Value>) -> Response {
    let o = match oauth(&state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !body.is_object() {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "등록 정보는 JSON 객체여야 합니다",
        );
    }
    if serde_json::to_vec(&body).is_ok_and(|payload| payload.len() > MAX_CLIENT_METADATA_BYTES) {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_client_metadata",
            "client metadata is too large",
        );
    }
    let redirects = match body.get("redirect_uris").and_then(Value::as_array) {
        Some(v) if !v.is_empty() && v.len() <= 16 => v,
        None | Some(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uris가 필요합니다",
            );
        }
    };
    if redirects.iter().any(|value| !value.is_string()) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "모든 redirect_uri는 문자열이어야 합니다",
        );
    }
    for raw in redirects.iter().filter_map(Value::as_str) {
        if raw.len() > 2048 {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uri is too long",
            );
        }
        let parsed = match Url::parse(raw) {
            Ok(v) => v,
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    "올바르지 않은 OAuth 반환 주소입니다",
                );
            }
        };
        let host = parsed.host_str().unwrap_or("");
        if !matches!(
            host,
            "chatgpt.com" | "chat.openai.com" | "127.0.0.1" | "localhost" | "::1"
        ) || (!matches!(host, "127.0.0.1" | "localhost" | "::1") && parsed.scheme() != "https")
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "허용되지 않은 OAuth 반환 주소입니다",
            );
        }
    }
    let method = body
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_string();
    if !matches!(
        method.as_str(),
        "none" | "client_secret_post" | "client_secret_basic"
    ) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "지원하지 않는 클라이언트 인증 방식입니다",
        );
    }
    let id = uuid::Uuid::new_v4().to_string();
    let obj = body.as_object_mut().unwrap();
    obj.insert("client_id".into(), json!(id));
    obj.insert("client_id_issued_at".into(), json!(now()));
    obj.entry("application_type").or_insert(json!("web"));
    if method != "none" {
        obj.insert("client_secret".into(), json!(token("secret")));
        obj.insert("client_secret_expires_at".into(), json!(0));
    } else {
        obj.remove("client_secret");
        obj.remove("client_secret_expires_at");
    }
    if let Err(e) = o.save_client(body.clone()) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            &e.to_string(),
        );
    }
    (StatusCode::CREATED, Json(body)).into_response()
}

pub async fn authorize(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let o = match oauth(&state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = match params.get("client_id") {
        Some(v) => v,
        None => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "client_id is required",
            );
        }
    };
    if params.get("response_type").map(String::as_str) != Some("code") {
        return error(
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            "response_type은 code여야 합니다",
        );
    }
    if params
        .get("scope")
        .is_some_and(|scope| scope.split_whitespace().any(|value| value != "wjk"))
    {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_scope",
            "지원하지 않는 OAuth 권한입니다",
        );
    }
    let client = match o.client(id) {
        Some(v) => v,
        None => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                &format!("Client ID '{id}' not found"),
            );
        }
    };
    if params.get("resource") != Some(&o.public_endpoint) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "올바른 wjk 리소스 주소가 아닙니다",
        );
    }
    let redirect = params.get("redirect_uri").cloned().or_else(|| {
        client["redirect_uris"]
            .as_array()
            .and_then(|v| v.first())
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if redirect.as_ref().is_none_or(|r| {
        !client["redirect_uris"]
            .as_array()
            .is_some_and(|v| v.iter().any(|x| x.as_str() == Some(r)))
    }) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "redirect_uri가 등록 정보와 다릅니다",
        );
    }
    if params.get("code_challenge_method").map(String::as_str) != Some("S256")
        || !params.contains_key("code_challenge")
    {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "PKCE S256이 필요합니다",
        );
    }
    let request = token("oauth");
    o.cleanup_ephemeral();
    o.insert_pending(
        request.clone(),
        Pending {
            client,
            params,
            expires: now() + AUTH_TTL,
        },
    );
    redirect_found(&format!("{}/approve?request={}", o.issuer, request))
}

pub async fn approve_get(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    approval(
        &state,
        params.get("request").map(String::as_str).unwrap_or(""),
        None,
    )
}
pub async fn approve_post(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    approval(
        &state,
        form.get("request").map(String::as_str).unwrap_or(""),
        form.get("owner_token").map(String::as_str),
    )
}
fn approval(state: &AppState, request: &str, provided: Option<&str>) -> Response {
    let o = match oauth(state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    o.cleanup_ephemeral();
    let pending = match o.pending.lock().get(request).cloned() {
        Some(v) => v,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Html(page(
                    None,
                    request,
                    Some("승인 요청이 없거나 만료되었습니다"),
                )),
            )
                .into_response();
        }
    };
    if provided.is_none() {
        return Html(page(Some(&pending), request, None)).into_response();
    }
    if provided
        .unwrap()
        .as_bytes()
        .ct_eq(o.owner_token.as_bytes())
        .unwrap_u8()
        != 1
    {
        return (
            StatusCode::UNAUTHORIZED,
            Html(page(
                Some(&pending),
                request,
                Some("소유자 암호가 올바르지 않습니다"),
            )),
        )
            .into_response();
    }
    let code_value = token("code");
    let redirect = pending.params["redirect_uri"].clone();
    let state_value = pending.params.get("state").cloned();
    let code = Code {
        client_id: pending.client["client_id"].as_str().unwrap().into(),
        scopes: pending
            .params
            .get("scope")
            .map(|v| v.split_whitespace().map(str::to_string).collect())
            .unwrap_or_else(|| vec!["wjk".into()]),
        challenge: pending.params["code_challenge"].clone(),
        redirect_uri: redirect.clone(),
        resource: pending.params["resource"].clone(),
        expires: now() + AUTH_TTL,
    };
    o.pending.lock().remove(request);
    o.insert_code(code_value.clone(), code);
    let mut url = Url::parse(&redirect).unwrap();
    url.query_pairs_mut().append_pair("code", &code_value);
    if let Some(s) = state_value {
        url.query_pairs_mut().append_pair("state", &s);
    }
    redirect_found(url.as_str())
}

fn redirect_found(location: &str) -> Response {
    let mut response = StatusCode::FOUND.into_response();
    response
        .headers_mut()
        .insert(LOCATION, location.parse().unwrap());
    response
}

pub async fn token_endpoint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let o = match oauth(&state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let client_id = match authenticate_client(o, &headers, &form) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let code_value = match form.get("code") {
                Some(v) => v,
                None => return error(StatusCode::BAD_REQUEST, "invalid_grant", "code is required"),
            };
            o.cleanup_ephemeral();
            let code = match o.codes.lock().remove(code_value) {
                Some(v) => v,
                None => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "승인 코드가 없거나 이미 사용되었습니다",
                    );
                }
            };
            if code.client_id != client_id || form.get("redirect_uri") != Some(&code.redirect_uri) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "승인 코드 정보가 일치하지 않습니다",
                );
            }
            let verifier = match form.get("code_verifier") {
                Some(v) => v,
                None => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "code_verifier is required",
                    );
                }
            };
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != code.challenge {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE 검증에 실패했습니다",
                );
            }
            match o.issue(&client_id, code.scopes, &code.resource, None) {
                Ok(v) => Json(v).into_response(),
                Err(e) => error(StatusCode::BAD_REQUEST, "invalid_grant", &e.to_string()),
            }
        }
        Some("refresh_token") => {
            let refresh = match form.get("refresh_token") {
                Some(v) => v,
                None => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "refresh_token is required",
                    );
                }
            };
            let record = { o.data.lock()["refresh_tokens"].get(hash(refresh)).cloned() };
            let record = match record {
                Some(v)
                    if v["client_id"] == client_id
                        && v["expires_at"].as_u64().unwrap_or(0) > now() =>
                {
                    v
                }
                _ => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "갱신 토큰이 없거나 이미 사용되었습니다",
                    );
                }
            };
            let scopes: Vec<String> = form
                .get("scope")
                .map(|s| s.split_whitespace().map(str::to_string).collect())
                .unwrap_or_else(|| {
                    record["scopes"]
                        .as_array()
                        .unwrap_or(&Vec::new())
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                });
            if scopes.iter().any(|value| value != "wjk") {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_scope",
                    "지원하지 않는 OAuth 권한입니다",
                );
            }
            match o.issue(&client_id, scopes, &o.public_endpoint, Some(refresh)) {
                Ok(v) => Json(v).into_response(),
                Err(e) => error(StatusCode::BAD_REQUEST, "invalid_grant", &e.to_string()),
            }
        }
        _ => error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "지원하지 않는 grant_type입니다",
        ),
    }
}

#[allow(clippy::result_large_err)]
fn authenticate_client(
    o: &OAuth,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> std::result::Result<String, Response> {
    let basic = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|value| STANDARD.decode(value).ok())
        .and_then(|value| String::from_utf8(value).ok())
        .and_then(|value| {
            value
                .split_once(':')
                .map(|(id, secret)| (id.to_string(), secret.to_string()))
        });
    let client_id = basic
        .as_ref()
        .map(|value| value.0.clone())
        .or_else(|| form.get("client_id").cloned())
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "invalid_client",
                "client_id is required",
            )
        })?;
    let client = o
        .client(&client_id)
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "invalid_client", "unknown client"))?;
    let method = client["token_endpoint_auth_method"]
        .as_str()
        .unwrap_or("none");
    let supplied = match method {
        "client_secret_post" => form.get("client_secret").cloned(),
        "client_secret_basic" => basic
            .as_ref()
            .filter(|value| value.0 == client_id)
            .map(|value| value.1.clone()),
        _ => None,
    };
    if method != "none" {
        let expected = client["client_secret"].as_str().unwrap_or("");
        let valid = supplied
            .as_deref()
            .is_some_and(|value| value.as_bytes().ct_eq(expected.as_bytes()).unwrap_u8() == 1);
        if !valid {
            return Err(error(
                StatusCode::UNAUTHORIZED,
                "invalid_client",
                "client authentication failed",
            ));
        }
    }
    Ok(client_id)
}

pub async fn revoke(
    State(state): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let o = match oauth(&state) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(value) = form.get("token") {
        let h = hash(value);
        match o.mutate(|d| {
            let owner = d["access_tokens"]
                .get(&h)
                .or_else(|| d["refresh_tokens"].get(&h))
                .and_then(OAuth::grant_owner);
            if let Some(owner) = &owner {
                for key in ["access_tokens", "refresh_tokens"] {
                    d[key]
                        .as_object_mut()
                        .unwrap()
                        .retain(|_, r| OAuth::grant_owner(r).as_ref() != Some(owner));
                }
            }
            Ok(owner)
        }) {
            Ok(Some(owner)) => {
                state.mcp_sessions.close_owner(&owner);
                state.replay.remove_owner(&owner);
                state.paths.revoke_directory_snapshots(&owner);
                state
                    .browser_control
                    .close_owner(&owner, &state.processes)
                    .await;
                state.processes.revoke_owner(&owner).await;
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("warning: OAuth revocation could not be saved: {error}");
                return self::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "server_error",
                    "OAuth storage unavailable",
                );
            }
        }
    }
    StatusCode::OK.into_response()
}

fn page(p: Option<&Pending>, request: &str, error: Option<&str>) -> String {
    let client = p
        .and_then(|x| {
            x.client["client_name"]
                .as_str()
                .or_else(|| x.client["client_id"].as_str())
        })
        .unwrap_or("알 수 없는 클라이언트");
    let resource = p
        .and_then(|x| x.params.get("resource"))
        .map(String::as_str)
        .unwrap_or("-");
    let err = error
        .map(|e| format!("<p class=\"error\">{}</p>", html_escape::encode_text(e)))
        .unwrap_or_default();
    format!(
        r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>웹쫀쿠 연결 승인</title><style>body{{margin:0;font-family:system-ui,"Segoe UI",sans-serif;background:#0f172a;color:#e2e8f0}}main{{max-width:460px;margin:10vh auto;padding:30px;background:#111827;border:1px solid #334155;border-radius:16px}}p{{line-height:1.55;color:#cbd5e1}}dl{{padding:15px;background:#020617;border-radius:10px}}dt{{color:#94a3b8;font-size:12px}}dd{{margin:3px 0 12px;word-break:break-all}}label{{display:block;margin:18px 0 8px;font-weight:700}}input{{box-sizing:border-box;width:100%;padding:12px;border:1px solid #475569;border-radius:9px;background:#020617;color:white}}button{{width:100%;margin-top:16px;padding:12px;border:0;border-radius:9px;background:#38bdf8;font-weight:800}}.warning{{color:#fde68a}}.error{{color:#fecaca;background:#7f1d1d;padding:10px;border-radius:9px}}</style></head><body><main><h1>웹쫀쿠 연결 승인</h1><p class="warning">본인이 ChatGPT 또는 MCP 클라이언트를 연결할 때만 승인하세요.</p>{err}<dl><dt>클라이언트</dt><dd>{}</dd><dt>접근 대상</dt><dd>{}</dd></dl><form method="post" action="/approve"><input type="hidden" name="request" value="{}"><label for="owner_token">웹쫀쿠 소유자 암호</label><input id="owner_token" name="owner_token" type="password" required autofocus><button type="submit">내 웹쫀쿠에 연결 승인</button></form></main></body></html>"#,
        html_escape::encode_text(client),
        html_escape::encode_text(resource),
        html_escape::encode_double_quoted_attribute(request)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn grant_identity_is_stable_across_refresh_but_not_new_approval() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-oauth-grant-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let mut config = Config {
            data_dir: root.clone(),
            ..Config::default()
        };
        config.oauth.public_endpoint = "https://example.invalid/wjk".into();
        let o = OAuth::load(&config)?;
        let first = o.issue("client", vec!["wjk".into()], &o.public_endpoint, None)?;
        let first_owner = o
            .access_owner(&hash(first["access_token"].as_str().unwrap()))
            .unwrap();
        let second = o.issue(
            "client",
            vec!["wjk".into()],
            &o.public_endpoint,
            Some(first["refresh_token"].as_str().unwrap()),
        )?;
        assert_eq!(
            o.access_owner(&hash(second["access_token"].as_str().unwrap()))
                .as_deref(),
            Some(first_owner.as_str())
        );
        let separate = o.issue("client", vec!["wjk".into()], &o.public_endpoint, None)?;
        assert_ne!(
            o.access_owner(&hash(separate["access_token"].as_str().unwrap()))
                .as_deref(),
            Some(first_owner.as_str())
        );
        drop(o);
        let reopened = OAuth::load(&config)?;
        assert_eq!(
            reopened
                .access_owner(&hash(second["access_token"].as_str().unwrap()))
                .as_deref(),
            Some(first_owner.as_str())
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn failed_oauth_commit_preserves_prior_durable_tokens_and_fails_closed() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-oauth-failure-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let mut config = Config {
            data_dir: root.clone(),
            ..Config::default()
        };
        config.oauth.public_endpoint = "https://example.invalid/wjk".into();
        let oauth = OAuth::load(&config)?;
        let issued = oauth.issue("fixture", vec!["wjk".into()], &oauth.public_endpoint, None)?;
        let access = issued["access_token"].as_str().unwrap();
        let refresh = issued["refresh_token"].as_str().unwrap();
        assert!(oauth.valid_access(access));
        assert!(
            oauth
                .issue(
                    "other-client",
                    vec!["wjk".into()],
                    &oauth.public_endpoint,
                    Some(refresh)
                )
                .is_err()
        );
        assert!(
            oauth
                .issue(
                    "fixture",
                    vec!["wjk".into()],
                    "https://other.invalid/wjk",
                    Some(refresh)
                )
                .is_err()
        );
        let durable = fs::read(&oauth.path)?;
        fs::remove_file(&oauth.path)?;
        fs::create_dir(&oauth.path)?;
        assert!(
            oauth
                .issue(
                    "fixture",
                    vec!["wjk".into()],
                    &oauth.public_endpoint,
                    Some(refresh)
                )
                .is_err()
        );
        assert!(!oauth.valid_access(access));
        assert!(
            oauth.data.lock()["refresh_tokens"]
                .get(hash(refresh))
                .is_some()
        );
        fs::remove_dir(&oauth.path)?;
        fs::write(&oauth.path, &durable)?;
        let reopened = OAuth::load(&config)?;
        assert!(reopened.valid_access(access));
        assert!(
            reopened
                .issue(
                    "fixture",
                    vec!["wjk".into()],
                    &reopened.public_endpoint,
                    Some(refresh)
                )
                .is_ok()
        );
        assert!(
            reopened
                .issue(
                    "fixture",
                    vec!["wjk".into()],
                    &reopened.public_endpoint,
                    Some(refresh)
                )
                .is_err()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
