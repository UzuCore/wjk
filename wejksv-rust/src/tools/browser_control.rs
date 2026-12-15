//! Own-profile Chromium automation through a private, random loopback
//! DevTools endpoint. Never attaches to a pre-existing browser or accepts
//! caller-supplied JavaScript, executables, websocket endpoints or profiles.
use super::{
    Launch, Paths, Processes,
    transfer_recovery::{Identity, identity},
};
use crate::tool_error::{ToolErrorKind, user};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use uuid::Uuid;

const MAX_SESSIONS: usize = 4;
const MAX_TABS: usize = 32;
const MAX_MESSAGE: usize = 2 * 1024 * 1024;
const MAX_CAPTURE_MESSAGE: usize = 24 * 1024 * 1024;
const PROFILE_CLEANUP_RETRY: Duration = Duration::from_secs(3);
const EDITABLE_TEST: &str = "(e.matches('textarea,input:not([type]),input[type=text],input[type=search],input[type=email],input[type=tel],input[type=url],input[type=number]')||e.isContentEditable)&&!e.closest('input[type=password]')&&!/password|one-time-code|cc-|webauthn/i.test(e.getAttribute('autocomplete')||'')";

struct Field {
    selector: String,
    text: String,
    replace: bool,
}
fn parse_fields(a: &Value) -> Result<Vec<Field>> {
    let raw = a["fields"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 8)
        .context("fields must contain 1..8 entries")?;
    let mut seen = HashSet::new();
    let mut total = 0usize;
    let mut fields = Vec::with_capacity(raw.len());
    for item in raw {
        let selector = text(item, "selector", 1024)?.to_owned();
        if !seen.insert(selector.clone()) {
            bail!("duplicate field selector");
        }
        let value = text(item, "text", 2048)?.to_owned();
        total += value.len();
        if total > 8192 {
            bail!("field batch exceeds text budget");
        }
        let replace = match item.get("replace") {
            None => false,
            Some(v) => v.as_bool().context("replace must be a boolean")?,
        };
        fields.push(Field {
            selector,
            text: value,
            replace,
        });
    }
    Ok(fields)
}
fn ax_role(node: &Value) -> &str {
    node["role"]["value"].as_str().unwrap_or("")
}
fn ax_sensitive(node: &Value) -> bool {
    let role = ax_role(node).to_ascii_lowercase();
    matches!(
        role.as_str(),
        "textbox"
            | "searchbox"
            | "combobox"
            | "spinbutton"
            | "textfield"
            | "textfieldwithcombobox"
            | "password"
    ) || node["properties"].as_array().is_some_and(|properties| {
        properties.iter().any(|p| {
            let name = p["name"].as_str().unwrap_or("");
            matches!(name, "editable" | "protected" | "password")
                && p["value"]["value"] != false
                && !p["value"]["value"].is_null()
        })
    })
}
fn summarize_ax(nodes: &[Value], cap: usize, depth: u64) -> Value {
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|n| Some((n["nodeId"].as_str()?, n)))
        .collect();
    let sensitive: HashSet<&str> = nodes
        .iter()
        .filter(|n| ax_sensitive(n))
        .filter_map(|n| n["nodeId"].as_str())
        .collect();
    let mut rows = Vec::new();
    let mut truncated = false;
    for n in nodes {
        let Some(id) = n["nodeId"].as_str() else {
            continue;
        };
        let mut parent = n["parentId"].as_str();
        let mut omitted = false;
        let mut ancestry = HashSet::new();
        for _ in 0..64 {
            let Some(pid) = parent else {
                break;
            };
            if !ancestry.insert(pid) || sensitive.contains(pid) {
                omitted = true;
                break;
            }
            let Some(ancestor) = by_id.get(pid) else {
                omitted = true;
                break;
            };
            parent = ancestor["parentId"].as_str();
        }
        if omitted || parent.is_some() {
            continue;
        }
        if rows.len() >= cap {
            truncated = true;
            break;
        }
        let is_sensitive = sensitive.contains(id);
        let name = if is_sensitive {
            String::new()
        } else {
            n["name"]["value"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(192)
                .collect()
        };
        rows.push(json!({"node_id":id,"parent_id":n["parentId"],"role":ax_role(n).chars().take(80).collect::<String>(),
            "name":name,"name_omitted":is_sensitive,"ignored":n["ignored"].as_bool().unwrap_or(false)}));
    }
    json!({"nodes":rows,"truncated":truncated,"depth_limit":depth,"values_omitted":true,"ids_snapshot_only":true})
}
fn invalid(message: &str) -> anyhow::Error {
    user(ToolErrorKind::InvalidInput, message)
}
fn text<'a>(a: &'a Value, key: &str, cap: usize) -> Result<&'a str> {
    a[key]
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= cap && !v.contains('\0'))
        .ok_or_else(|| invalid(&format!("{key} is missing or exceeds its limit")))
}
fn web_url(raw: &str) -> Result<String> {
    if raw == "about:blank" {
        return Ok(raw.into());
    }
    if raw.len() > 4096 || raw.chars().any(char::is_control) {
        return Err(invalid("invalid browser URL"));
    }
    let url = url::Url::parse(raw).map_err(|_| invalid("absolute http/https URL required"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid(
            "only http/https/about:blank without embedded credentials is allowed",
        ));
    }
    Ok(url.to_string())
}
fn installed(engine: &str) -> Result<PathBuf> {
    let leaf = match engine {
        "chrome" => "Google/Chrome/Application/chrome.exe",
        "edge" => "Microsoft/Edge/Application/msedge.exe",
        _ => return Err(invalid("engine must be chrome or edge")),
    };
    for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(root) = std::env::var_os(root) {
            let path = PathBuf::from(root).join(leaf);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err(invalid(
        "requested Chromium browser is not installed at a supported location",
    ))
}
#[derive(Clone)]
struct Session {
    owner: String,
    id: String,
    engine: String,
    headless: bool,
    process_id: String,
    profile: PathBuf,
    profile_identity: Identity,
    port: u16,
    endpoint: String,
}
impl Session {
    fn row(&self) -> Value {
        json!({"browser_id":self.id,"engine":self.engine,"headless":self.headless,"process_id":self.process_id,"isolated_profile":true})
    }
    async fn cleanup(&self) -> bool {
        cleanup_profile(self.profile.clone(), self.profile_identity.clone()).await
    }
}

// Terminating a job does not mean that Windows has finished releasing
// every descendant's file handle. Retry transient sharing violations on
// a blocking worker, never on a Tokio runtime worker. Recheck identity
// each time; do not remove a path that has been replaced or redirected.
async fn cleanup_profile(profile: PathBuf, expected: Identity) -> bool {
    tokio::task::spawn_blocking(move || remove_owned_profile(&profile, &expected))
        .await
        .unwrap_or(false)
}

fn remove_owned_profile(profile: &Path, expected: &Identity) -> bool {
    let deadline = Instant::now() + PROFILE_CLEANUP_RETRY;
    loop {
        let error = match identity(profile) {
            Ok(None) => return true,
            Ok(Some(actual)) if &actual == expected => match fs::remove_dir_all(profile) {
                Ok(()) => return true,
                Err(error) => error,
            },
            Ok(Some(_)) => return false,
            Err(error) => match error.downcast::<std::io::Error>() {
                Ok(error) => error,
                Err(_) => return false,
            },
        };
        if error.kind() == std::io::ErrorKind::NotFound {
            // A missing descendant is not proof that the root disappeared.
        } else if !matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145)) {
            return false;
        }
        if Instant::now() >= deadline {
            return matches!(identity(profile), Ok(None));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
pub struct Sessions {
    root: PathBuf,
    enabled: bool,
    rows: tokio::sync::Mutex<HashMap<String, Session>>,
}
impl Sessions {
    pub fn new(root: PathBuf, enabled: bool) -> Self {
        Self {
            root,
            enabled: cfg!(windows) && enabled,
            rows: Default::default(),
        }
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub async fn close_owner(&self, owner: &str, processes: &Processes) {
        let mut rows = self.rows.lock().await;
        let ids = rows
            .values()
            .filter(|s| s.owner == owner)
            .map(|s| s.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            if let Some(s) = rows.remove(&id) {
                if processes.stop(Some(owner), &s.process_id).await.is_ok() {
                    s.cleanup().await;
                }
            }
        }
    }
    pub async fn shutdown(&self, processes: &Processes) {
        let mut rows = self.rows.lock().await;
        for (_, s) in rows.drain() {
            if processes.stop(Some(&s.owner), &s.process_id).await.is_ok() {
                s.cleanup().await;
            }
        }
    }
    pub async fn call(
        &self,
        paths: &Paths,
        processes: &Processes,
        owner: &str,
        a: &Value,
        check: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    ) -> Result<Value> {
        let action = text(a, "action", 32)?;
        if action == "status" && !self.enabled() {
            return Ok(json!({"enabled":false,"sessions":[]}));
        }
        if !self.enabled() {
            return Err(invalid(
                "browser control disabled; enable it in WebJK extension settings or set WEBJK_ENABLE_BROWSER_CONTROL=1 before starting the server",
            ));
        }
        let mut rows = self.rows.lock().await;
        check()?;
        // Retire sessions whose managed browser is no longer alive. Never
        // reconnect to an endpoint that may have been recycled.
        let mut expired = Vec::new();
        for s in rows.values() {
            if !matches!(processes.status(Some(&s.owner),&s.process_id,0,None,0).await,Ok(row) if row["status"]=="running")
            {
                expired.push(s.id.clone());
            }
        }
        for id in expired {
            if let Some(s) = rows.remove(&id) {
                if processes.stop(Some(&s.owner), &s.process_id).await.is_ok() {
                    s.cleanup().await;
                }
            }
        }
        if action == "status" {
            return Ok(
                json!({"enabled":true,"sessions":rows.values().filter(|s|s.owner==owner).map(Session::row).collect::<Vec<_>>(),
                "chrome_available":installed("chrome").is_ok(),"edge_available":installed("edge").is_ok(),"isolated_profiles_only":true}),
            );
        }
        if matches!(
            action,
            "launch"
                | "navigate"
                | "new_tab"
                | "click"
                | "type"
                | "fill_fields"
                | "capture"
                | "close_tab"
                | "close"
        ) && a["confirm"].as_bool() != Some(true)
        {
            return Err(invalid(
                "browser changes require confirm=true; do not replay uncertain input",
            ));
        }
        if action == "launch" {
            if rows.len() >= MAX_SESSIONS {
                return Err(invalid("browser session capacity reached"));
            }
            let engine = a["engine"].as_str().unwrap_or("chrome");
            let exe = installed(engine)?;
            paths.require_read(&exe)?;
            let headless = a["headless"].as_bool().unwrap_or(true);
            fs::create_dir_all(&self.root)?;
            let root = self.root.canonicalize()?;
            let id = Uuid::new_v4().simple().to_string();
            let profile = root.join(&id);
            paths.require_write(&profile)?;
            fs::create_dir(&profile)?;
            let profile_identity =
                identity(&profile)?.context("browser profile identity unavailable")?;
            let profile_arg = profile
                .to_string_lossy()
                .strip_prefix("\\\\?\\")
                .unwrap_or(&profile.to_string_lossy())
                .to_owned();
            let mut arguments = vec![
                format!("--user-data-dir={profile_arg}"),
                "--remote-debugging-address=127.0.0.1".into(),
                "--remote-debugging-port=0".into(),
                "--no-first-run".into(),
                "--no-default-browser-check".into(),
                "--disable-extensions".into(),
                "--disable-sync".into(),
                "--disable-background-networking".into(),
                "--disable-default-apps".into(),
                "--disable-component-update".into(),
                "--window-size=1280,900".into(),
                "--incognito".into(),
            ];
            if headless {
                arguments.push("--headless=new".into());
            }
            arguments.push("about:blank".into());
            let program = exe.to_string_lossy();
            let job = match processes.start_launch(
                owner,
                Launch::Direct {
                    program: &program,
                    arguments: &arguments,
                },
                &root,
                false,
                Some(3600),
            ) {
                Ok(job) => job,
                Err(error) => {
                    cleanup_profile(profile, profile_identity).await;
                    return Err(error);
                }
            };
            let process_id = job["process_id"]
                .as_str()
                .context("browser process ID missing")?
                .to_owned();
            let deadline = Instant::now() + Duration::from_secs(18);
            let endpoint=async{
                loop{
                    check()?;
                    if !matches!(processes.status(Some(owner),&process_id,0,None,0).await,Ok(row) if row["status"]=="running"){
                        bail!("isolated browser exited during startup");
                    }
                    if let Ok(file)=fs::File::open(profile.join("DevToolsActivePort")){
                        let mut value=String::new();
                        if file.take(4097).read_to_string(&mut value).is_ok()&&value.len()<=4096{
                            let mut lines=value.lines();
                            if let (Some(port),Some(path))=(lines.next().and_then(|p|p.parse::<u16>().ok()),lines.next()){
                                if port!=0&&valid_endpoint(path){break Ok((port,path.to_owned()));}
                            }
                        }
                    }
                    if Instant::now()>=deadline{bail!("isolated browser DevTools startup timed out");}
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }.await;
            let (port, endpoint) = match endpoint {
                Ok(pair) => pair,
                Err(error) => {
                    let stopped = processes.stop(Some(owner), &process_id).await.is_ok();
                    if stopped {
                        cleanup_profile(profile, profile_identity).await;
                    }
                    return Err(error);
                }
            };
            let session = Session {
                owner: owner.into(),
                id: id.clone(),
                engine: engine.into(),
                headless,
                process_id,
                profile,
                profile_identity,
                port,
                endpoint,
            };
            let s = session.clone();
            let check_connection = check.clone();
            let probe = tokio::task::spawn_blocking(move || {
                let mut c = Cdp::connect(&s, check_connection, MAX_MESSAGE)?;
                c.rpc("Browser.getVersion", json!({}), None)
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result)
            .and_then(|value| {
                check()?;
                Ok(value)
            });
            if let Err(error) = probe {
                if processes
                    .stop(Some(owner), &session.process_id)
                    .await
                    .is_ok()
                {
                    session.cleanup().await;
                }
                return Err(error);
            }
            let response = session.row();
            rows.insert(id, session);
            return Ok(response);
        }
        let id = text(a, "browser_id", 32)?;
        let session = rows
            .get(id)
            .filter(|s| s.owner == owner)
            .cloned()
            .ok_or_else(|| user(ToolErrorKind::NotFound, "unknown owned browser session"))?;
        if action == "close" {
            check()?;
            processes.stop(Some(owner), &session.process_id).await?;
            rows.remove(id);
            return Ok(
                json!({"browser_id":id,"closed":true,"profile_removed":session.cleanup().await}),
            );
        }
        if action == "capture" {
            let output = super::visual_output::Target::prepare(paths, a, "png")?;
            let tab = text(a, "tab_id", 128)?.to_owned();
            let check_worker = check.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                Cdp::connect(&session, check_worker, MAX_CAPTURE_MESSAGE)?.capture(&tab)
            })
            .await??;
            let (width, height) = super::visual_output::png_dimensions(&bytes)?;
            let mut value = tokio::task::block_in_place(|| {
                output.publish(paths, &bytes, "png", width, height, &*check)
            })?;
            value["browser_id"] = json!(id);
            value["tab_id"] = a["tab_id"].clone();
            return Ok(value);
        }
        let args = a.clone();
        let action = action.to_owned();
        // Serialize browser calls, including close, but keep all socket I/O
        // off Tokio's network workers.
        tokio::task::spawn_blocking(move || {
            Cdp::connect(&session, check, MAX_MESSAGE)?.action(&session, &action, &args)
        })
        .await?
    }
}
fn valid_endpoint(path: &str) -> bool {
    path.strip_prefix("/devtools/browser/")
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}
struct Cdp {
    socket: WebSocket<TcpStream>,
    id: u64,
    check: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    deadline: Option<Instant>,
}
impl Cdp {
    fn connect(
        session: &Session,
        check: Arc<dyn Fn() -> Result<()> + Send + Sync>,
        max_message: usize,
    ) -> Result<Self> {
        check()?;
        if !valid_endpoint(&session.endpoint) {
            bail!("invalid private DevTools endpoint");
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], session.port));
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let url = format!("ws://127.0.0.1:{}{}", session.port, session.endpoint);
        let config = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .max_message_size(Some(max_message))
            .max_frame_size(Some(max_message));
        let (socket, _) = client_with_config(url.as_str(), stream, Some(config))
            .map_err(|_| anyhow::anyhow!("private DevTools handshake failed"))?;
        Ok(Self {
            socket,
            id: 0,
            check,
            deadline: None,
        })
    }
    fn rpc(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        (self.check)()?;
        let remaining = self
            .deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_secs(8));
        if remaining.is_zero() {
            bail!("DevTools operation deadline reached");
        }
        let io_timeout = remaining
            .min(Duration::from_secs(3))
            .max(Duration::from_millis(1));
        self.socket.get_mut().set_read_timeout(Some(io_timeout))?;
        self.socket.get_mut().set_write_timeout(Some(io_timeout))?;
        self.id += 1;
        let id = self.id;
        let mut command = json!({"id":id,"method":method,"params":params});
        if let Some(session) = session {
            command["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(command.to_string().into()))?;
        let deadline = Instant::now() + remaining.min(Duration::from_secs(8));
        for _ in 0..256 {
            (self.check)()?;
            if Instant::now() >= deadline {
                bail!("DevTools response timed out");
            }
            match self.socket.read()? {
                Message::Text(payload) => {
                    let v: Value = serde_json::from_str(payload.as_ref())?;
                    if v["id"].as_u64() != Some(id) {
                        continue;
                    }
                    if v.get("error").is_some() {
                        bail!("DevTools command rejected: {method}");
                    }
                    return Ok(v["result"].clone());
                }
                Message::Close(_) => bail!("isolated browser closed"),
                _ => {}
            }
        }
        bail!("DevTools event budget exceeded")
    }
    fn targets(&mut self) -> Result<Vec<Value>> {
        let rows = self.rpc("Target.getTargets", json!({}), None)?;
        Ok(rows["targetInfos"].as_array().into_iter().flatten().filter(|r|r["type"]=="page"&&r["url"].as_str().is_some_and(|s|web_url(s).is_ok())).take(MAX_TABS)
            .map(|r|json!({"tab_id":r["targetId"],"url":r["url"].as_str().unwrap_or("").chars().take(4096).collect::<String>(),
                "title":r["title"].as_str().unwrap_or("").chars().take(256).collect::<String>()})).collect())
    }
    fn attach(&mut self, tab: &str) -> Result<String> {
        let info = self.rpc("Target.getTargetInfo", json!({"targetId":tab}), None)?;
        if info["targetInfo"]["type"] != "page"
            || !info["targetInfo"]["url"]
                .as_str()
                .is_some_and(|s| web_url(s).is_ok())
        {
            return Err(invalid("tab is not an allowed web page"));
        }
        let result = self.rpc(
            "Target.attachToTarget",
            json!({"targetId":tab,"flatten":true}),
            None,
        )?;
        Ok(result["sessionId"]
            .as_str()
            .context("DevTools session missing")?
            .into())
    }
    fn evaluate(&mut self, session: &str, expression: String) -> Result<Value> {
        // A fresh isolated JS world avoids page-defined replacements of DOM
        // APIs, while still operating on the selected page's actual DOM.
        let frame = self.frame(session)?;
        let id = frame["id"].as_str().context("frame identity missing")?;
        let world = self.rpc(
            "Page.createIsolatedWorld",
            json!({"frameId":id,"worldName":"WebJK_Inspection","grantUniveralAccess":false}),
            Some(session),
        )?;
        let context = world["executionContextId"]
            .as_i64()
            .context("isolated world unavailable")?;
        let expression = format!(
            "(()=>{{if(!(location.protocol==='http:'||location.protocol==='https:'||location.href==='about:blank'))throw new Error('unsupported page');return ({expression});}})()"
        );
        let result=self.rpc("Runtime.evaluate",json!({"expression":expression,"contextId":context,"returnByValue":true,"awaitPromise":false,"userGesture":false}),Some(session))?;
        if result.get("exceptionDetails").is_some() {
            bail!("page inspection failed");
        }
        Ok(result["result"]["value"].clone())
    }
    fn frame(&mut self, session: &str) -> Result<Value> {
        let row =
            self.rpc("Page.getFrameTree", json!({}), Some(session))?["frameTree"]["frame"].clone();
        let url = row["url"].as_str().context("page URL unavailable")?;
        web_url(url)?;
        Ok(row)
    }
    fn capture(&mut self, tab: &str) -> Result<Vec<u8>> {
        let session = self.attach(tab)?;
        let result = (|| -> Result<Vec<u8>> {
            let before = self.frame(&session)?;
            let metrics = self.rpc("Page.getLayoutMetrics", json!({}), Some(&session))?;
            let vp = &metrics["cssVisualViewport"];
            let width = vp["clientWidth"].as_f64().context("viewport unavailable")?;
            let height = vp["clientHeight"]
                .as_f64()
                .context("viewport unavailable")?;
            if !width.is_finite()
                || !height.is_finite()
                || width <= 0.0
                || height <= 0.0
                || width * height > super::visual_output::MAX_PIXELS as f64
            {
                bail!("viewport exceeds capture limit");
            }
            let result = self.rpc(
                "Page.captureScreenshot",
                json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}),
                Some(&session),
            )?;
            let encoded = result["data"].as_str().context("screenshot unavailable")?;
            if encoded.len() > super::visual_output::MAX_IMAGE_BYTES * 4 / 3 + 8 {
                bail!("screenshot exceeds byte limit");
            }
            let bytes = STANDARD.decode(encoded)?;
            let after = self.frame(&session)?;
            if before["id"] != after["id"]
                || before["loaderId"] != after["loaderId"]
                || before["url"] != after["url"]
            {
                bail!("page changed during capture; no file saved");
            }
            Ok(bytes)
        })();
        let _ = self.rpc(
            "Target.detachFromTarget",
            json!({"sessionId":session}),
            None,
        );
        result
    }
    fn wait(&mut self, session: &str, a: &Value) -> Result<Value> {
        let condition = text(a, "condition", 32)?;
        let script = match condition {
            "ready" => "document.readyState==='complete'".to_owned(),
            "selector_visible" | "selector_hidden" => {
                let sel = serde_json::to_string(text(a, "selector", 1024)?)?;
                let visible = format!(
                    "(()=>{{const e=document.querySelector({sel});if(!e)return false;const r=e.getBoundingClientRect(),s=getComputedStyle(e);return r.width>0&&r.height>0&&s.visibility==='visible'&&s.display!=='none';}})()"
                );
                if condition == "selector_hidden" {
                    format!("!({visible})")
                } else {
                    visible
                }
            }
            "text_contains" => format!(
                "(document.body?.innerText||'').slice(0,50000).includes({})",
                serde_json::to_string(text(a, "text", 512)?)?
            ),
            "url_equals" => format!(
                "location.href==={}",
                serde_json::to_string(&web_url(text(a, "url", 4096)?)?)?
            ),
            _ => bail!("unknown browser wait condition"),
        };
        let timeout = a["timeout_ms"].as_u64().unwrap_or(5000).clamp(100, 10000);
        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout);
        self.deadline = Some(deadline);
        let result = (|| -> Result<Value> {
            loop {
                (self.check)()?;
                if Instant::now() >= deadline {
                    return Ok(
                        json!({"matched":false,"timed_out":true,"elapsed_ms":start.elapsed().as_millis()}),
                    );
                }
                match self.evaluate(session, script.clone()) {
                    Ok(v) if v == true => {
                        return Ok(
                            json!({"matched":true,"timed_out":false,"elapsed_ms":start.elapsed().as_millis()}),
                        );
                    }
                    Ok(v) if v == false => {}
                    Ok(_) => bail!("invalid wait result"),
                    Err(error) => {
                        (self.check)()?;
                        if Instant::now() >= deadline {
                            return Ok(
                                json!({"matched":false,"timed_out":true,"elapsed_ms":start.elapsed().as_millis()}),
                            );
                        }
                        // Fail closed on navigation races or page exceptions;
                        // the caller can start a new read-only wait.
                        return Err(error);
                    }
                }
                std::thread::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        })();
        self.deadline = None;
        result
    }
    fn ax_tree(&mut self, session: &str, a: &Value) -> Result<Value> {
        let before = self.frame(session)?;
        let depth = a["max_depth"].as_u64().unwrap_or(5).clamp(1, 8);
        let cap = a["max_nodes"].as_u64().unwrap_or(80).clamp(1, 128) as usize;
        let raw = self.rpc(
            "Accessibility.getFullAXTree",
            json!({"depth":depth}),
            Some(session),
        )?;
        let nodes = raw["nodes"]
            .as_array()
            .context("accessibility tree unavailable")?;
        let after = self.frame(session)?;
        if before["id"] != after["id"]
            || before["loaderId"] != after["loaderId"]
            || before["url"] != after["url"]
        {
            bail!("page changed during accessibility inspection");
        }
        Ok(summarize_ax(nodes, cap, depth))
    }
    fn input_point(
        &mut self,
        session: &str,
        selector: &str,
        typing: bool,
        replace: bool,
        expected_url: Option<&str>,
    ) -> Result<Value> {
        let selector = serde_json::to_string(selector)?;
        let url_guard = expected_url
            .map(|u| serde_json::to_string(u))
            .transpose()?
            .map(|u| format!("if(location.href!=={u})return null;"))
            .unwrap_or_default();
        // Restrict text insertion to ordinary editable text fields. Never
        // focus password/OTP/payment/hidden/file inputs for insertion.
        let focus = if typing {
            format!(
                "if(!({EDITABLE_TEST})||e.disabled||e.readOnly)return null;e.focus();if(document.activeElement!==e&&!e.contains(document.activeElement))return null;{}",
                if replace {
                    "if(!e.matches('textarea,input:not([type]),input[type=text],input[type=search],input[type=tel],input[type=url]')||typeof e.select!=='function')return null;e.select();if(e.selectionStart!==0||e.selectionEnd!==e.value.length)return null;"
                } else {
                    ""
                }
            )
        } else {
            String::new()
        };
        let expression = format!(
            "(()=>{{{url_guard}const all=document.querySelectorAll({selector});if(all.length!==1)return null;const e=all[0];e.scrollIntoView({{block:'center',inline:'center'}});const r=e.getBoundingClientRect();const x=r.left+r.width/2,y=r.top+r.height/2;if(r.width<=0||r.height<=0||x<0||y<0||x>=innerWidth||y>=innerHeight)return null;const h=document.elementFromPoint(x,y);if(!h||!(h===e||e.contains(h)))return null;{focus}{url_guard}return {{x,y,focused:document.activeElement===e||e.contains(document.activeElement)}};}})()"
        );
        let point = self.evaluate(session, expression)?;
        if point.is_null() || (typing && point["focused"] != true) {
            return Err(invalid(
                "selector did not resolve to one allowed visible target",
            ));
        }
        Ok(point)
    }
    fn fill_fields(&mut self, session: &str, a: &Value) -> Result<Value> {
        let expected = web_url(text(a, "expected_url", 4096)?)?;
        let fields = parse_fields(a)?;
        // Preflight every field before modifying any of them. No submit or
        // arbitrary JavaScript. A later DOM change can still cause partial work.
        let selectors = serde_json::to_string(
            &fields
                .iter()
                .map(|f| json!({"selector":f.selector,"replace":f.replace}))
                .collect::<Vec<_>>(),
        )?;
        let expected_json = serde_json::to_string(&expected)?;
        let expression = format!(
            "(()=>{{if(location.href!=={expected_json})return false;const sels={selectors};const seen=new Set();return sels.every(f=>{{const matches=document.querySelectorAll(f.selector);if(matches.length!==1)return false;const e=matches[0],r=e.getBoundingClientRect();if(seen.has(e))return false;seen.add(e);return ({EDITABLE_TEST})&&!e.disabled&&!e.readOnly&&r.width>0&&r.height>0&&(!f.replace||e.matches('textarea,input:not([type]),input[type=text],input[type=search],input[type=tel],input[type=url]'));}});}})()"
        );
        if self.evaluate(session, expression)? != true {
            return Err(invalid("field batch preflight failed; nothing typed"));
        }
        for (index, field) in fields.iter().enumerate() {
            let result = (|| -> Result<()> {
                self.input_point(
                    session,
                    &field.selector,
                    true,
                    field.replace,
                    Some(&expected),
                )?;
                if self.frame(session)?["url"] != expected {
                    bail!("page changed before input");
                }
                self.rpc(
                    "Input.insertText",
                    json!({"text":field.text}),
                    Some(session),
                )?;
                let after = self.frame(session)?;
                if after["url"] != expected {
                    bail!("page changed after input");
                }
                Ok(())
            })();
            if result.is_err() {
                (self.check)()?;
                return Ok(
                    json!({"completed":index,"total":fields.len(),"failed_index":index,"all_completed":false,
                    "uncertain_effects":true,"not_replay_safe":true,"message":"field batch stopped; inspect page before retrying"}),
                );
            }
        }
        Ok(
            json!({"completed":fields.len(),"total":fields.len(),"all_completed":true,"not_replay_safe":true,"submit_requested":false}),
        )
    }
    fn action(&mut self, browser: &Session, action: &str, a: &Value) -> Result<Value> {
        if action == "list_tabs" {
            return Ok(json!({"browser_id":browser.id,"tabs":self.targets()?}));
        }
        if action == "new_tab" {
            if self.targets()?.len() >= MAX_TABS {
                return Err(invalid("browser tab capacity reached"));
            }
            let url = web_url(a["url"].as_str().unwrap_or("about:blank"))?;
            let result = self.rpc("Target.createTarget", json!({"url":url}), None)?;
            return Ok(json!({"browser_id":browser.id,"tab_id":result["targetId"],"url":url}));
        }
        let tab = text(a, "tab_id", 128)?;
        let session = self.attach(tab)?;
        let result = (|| -> Result<Value> {
            let mut row = match action {
                "navigate" => {
                    let url = web_url(text(a, "url", 4096)?)?;
                    let v = self.rpc("Page.navigate", json!({"url":url}), Some(&session))?;
                    if v.get("errorText").is_some() {
                        bail!("browser navigation failed");
                    }
                    json!({"navigation_started":true,"requested_url":url})
                }
                "snapshot" => {
                    let cap = a["max_chars"].as_u64().unwrap_or(10000).clamp(1000, 30000);
                    let expression = format!(
                        "(()=>({{title:document.title.slice(0,256),url:location.href.slice(0,4096),ready:document.readyState,text:(document.body?.innerText||'').slice(0,{cap}),links:Array.from(document.links).slice(0,64).map(e=>({{text:(e.innerText||'').slice(0,120),href:e.href.slice(0,512)}}))}}))()"
                    );
                    self.evaluate(&session, expression)?
                }
                "wait" => self.wait(&session, a)?,
                "ax_tree" => self.ax_tree(&session, a)?,
                "fill_fields" => self.fill_fields(&session, a)?,
                "click" | "type" => {
                    let selector = text(a, "selector", 1024)?;
                    let value = if action == "type" {
                        Some(text(a, "text", 8192)?)
                    } else {
                        None
                    };
                    let point =
                        self.input_point(&session, selector, action == "type", false, None)?;
                    if action == "type" {
                        if point["focused"] != true {
                            return Err(invalid("element focus not confirmed"));
                        }
                        self.rpc(
                            "Input.insertText",
                            json!({"text":value.unwrap_or("")}),
                            Some(&session),
                        )?;
                        json!({"input_sent":true,"not_replay_safe":true})
                    } else {
                        let x = point["x"]
                            .as_f64()
                            .filter(|v| v.is_finite())
                            .context("invalid click x")?;
                        let y = point["y"]
                            .as_f64()
                            .filter(|v| v.is_finite())
                            .context("invalid click y")?;
                        self.rpc("Input.dispatchMouseEvent",json!({"type":"mousePressed","x":x,"y":y,"button":"left","clickCount":1}),Some(&session))?;
                        self.rpc("Input.dispatchMouseEvent",json!({"type":"mouseReleased","x":x,"y":y,"button":"left","clickCount":1}),Some(&session))?;
                        json!({"input_sent":true,"not_replay_safe":true})
                    }
                }
                "close_tab" => {
                    let v = self.rpc("Target.closeTarget", json!({"targetId":tab}), None)?;
                    json!({"closed":v["success"].as_bool().unwrap_or(false)})
                }
                _ => return Err(invalid("unknown browser action")),
            };
            if !row.is_object() {
                bail!("unexpected browser response");
            }
            row["browser_id"] = json!(browser.id);
            row["tab_id"] = json!(tab);
            Ok(row)
        })();
        if action != "close_tab" {
            let _ = self.rpc(
                "Target.detachFromTarget",
                json!({"sessionId":session}),
                None,
            );
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_refuses_replaced_profile_and_accepts_already_removed_profile() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-profile-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let profile = root.join("profile");
        fs::create_dir(&profile)?;
        let expected = identity(&profile)?.unwrap();
        let moved = root.join("moved");
        fs::rename(&profile, &moved)?;
        fs::create_dir(&profile)?;
        fs::write(profile.join("keep.txt"), b"replacement")?;
        assert!(!remove_owned_profile(&profile, &expected));
        assert_eq!(fs::read(profile.join("keep.txt"))?, b"replacement");
        assert!(remove_owned_profile(&moved, &expected));
        assert!(remove_owned_profile(&moved, &expected));
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn cleanup_waits_for_transient_sharing_violation() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let profile = std::env::temp_dir().join(format!("webjk-profile-{}", Uuid::new_v4()));
        fs::create_dir(&profile)?;
        let expected = identity(&profile)?.unwrap();
        let file = profile.join("locked.txt");
        fs::write(&file, b"fixture")?;
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&file)?;
        assert!(fs::remove_dir_all(&profile).is_err());
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            drop(handle);
        });
        let removed = remove_owned_profile(&profile, &expected);
        release.join().unwrap();
        assert!(removed);
        assert!(!profile.exists());
        Ok(())
    }
    #[test]
    fn ax_omits_editable_subtrees_and_value_properties() {
        let nodes = vec![
            json!({"nodeId":"1","role":{"value":"RootWebArea"},"name":{"value":"fixture"}}),
            json!({"nodeId":"2","parentId":"1","role":{"value":"textbox"},"name":{"value":"SECRET_LABEL"},"value":{"value":"SECRET_VALUE"}}),
            json!({"nodeId":"3","parentId":"2","role":{"value":"StaticText"},"name":{"value":"SECRET_CHILD"}}),
            json!({"nodeId":"4","parentId":"3","role":{"value":"InlineTextBox"},"name":{"value":"SECRET_DESCENDANT"}}),
            json!({"nodeId":"5","parentId":"1","role":{"value":"button"},"name":{"value":"Submit"}}),
        ];
        let result = summarize_ax(&nodes, 128, 8);
        assert_eq!(result["nodes"].as_array().unwrap().len(), 3);
        assert!(!result.to_string().contains("SECRET"));
        assert!(result.to_string().contains("Submit"));
        assert_eq!(result["nodes"][1]["name_omitted"], true);
        assert_eq!(summarize_ax(&nodes, 1, 8)["truncated"], true);
    }
    #[test]
    fn field_batch_validation_precedes_input() {
        assert!(parse_fields(&json!({"fields":[]})).is_err());
        assert!(
            parse_fields(
                &json!({"fields":[{"selector":"#a","text":"one"},{"selector":"#a","text":"two"}]})
            )
            .is_err()
        );
        assert!(
            parse_fields(&json!({"fields":[{"selector":"#a","text":"one","replace":"true"}]}))
                .is_err()
        );
        let result=parse_fields(&json!({"fields":[{"selector":"#a","text":"한글"},{"selector":"#b","text":"two","replace":true}]})).unwrap();
        assert_eq!(result.len(), 2);
        assert!(!result[0].replace && result[1].replace);
    }
    #[test]
    fn web_navigation_and_endpoint_scope() {
        assert!(web_url("https://example.invalid/page").is_ok());
        assert!(web_url("about:blank").is_ok());
        for url in [
            "file:///C:/secret.txt",
            "chrome://settings",
            "javascript:alert(1)",
            "https://user:pass@example.invalid/",
            "data:text/plain,abc",
        ] {
            assert!(web_url(url).is_err());
        }
        assert!(valid_endpoint(
            "/devtools/browser/123e4567-e89b-12d3-a456-426614174000"
        ));
        assert!(!valid_endpoint("/devtools/page/123"));
    }
}
