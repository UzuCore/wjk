//! Own-profile Chromium automation through a private, random loopback
//! DevTools endpoint. Never attaches to a pre-existing browser or accepts
//! caller-supplied JavaScript, executables, websocket endpoints or profiles.
use super::{
    Launch, Paths, Processes,
    transfer_recovery::{Identity, identity},
};
use crate::tool_error::{ToolErrorKind, user};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use uuid::Uuid;

const MAX_SESSIONS: usize = 4;
const MAX_TABS: usize = 32;
const MAX_MESSAGE: usize = 2 * 1024 * 1024;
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
    fn cleanup(&self) -> bool {
        if identity(&self.profile).ok().flatten().as_ref() != Some(&self.profile_identity) {
            return false;
        }
        fs::remove_dir_all(&self.profile).is_ok()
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
                    s.cleanup();
                }
            }
        }
    }
    pub async fn shutdown(&self, processes: &Processes) {
        let mut rows = self.rows.lock().await;
        for (_, s) in rows.drain() {
            if processes.stop(Some(&s.owner), &s.process_id).await.is_ok() {
                s.cleanup();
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
                    s.cleanup();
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
            "launch" | "navigate" | "new_tab" | "click" | "type" | "close_tab" | "close"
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
                    if identity(&profile).ok().flatten().as_ref() == Some(&profile_identity) {
                        let _ = fs::remove_dir_all(&profile);
                    }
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
                    if stopped
                        && identity(&profile).ok().flatten().as_ref() == Some(&profile_identity)
                    {
                        let _ = fs::remove_dir_all(&profile);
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
                let mut c = Cdp::connect(&s, check_connection)?;
                c.rpc("Browser.getVersion", json!({}), None)
            })
            .await?;
            if let Err(error) = probe {
                if processes
                    .stop(Some(owner), &session.process_id)
                    .await
                    .is_ok()
                {
                    session.cleanup();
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
            return Ok(json!({"browser_id":id,"closed":true,"profile_removed":session.cleanup()}));
        }
        let args = a.clone();
        let action = action.to_owned();
        // Serialize browser calls, including close, but keep all socket I/O
        // off Tokio's network workers.
        tokio::task::spawn_blocking(move || {
            Cdp::connect(&session, check)?.action(&session, &action, &args)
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
}
impl Cdp {
    fn connect(
        session: &Session,
        check: Arc<dyn Fn() -> Result<()> + Send + Sync>,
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
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) = client_with_config(url.as_str(), stream, Some(config))
            .map_err(|_| anyhow::anyhow!("private DevTools handshake failed"))?;
        Ok(Self {
            socket,
            id: 0,
            check,
        })
    }
    fn rpc(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        (self.check)()?;
        self.id += 1;
        let id = self.id;
        let mut command = json!({"id":id,"method":method,"params":params});
        if let Some(session) = session {
            command["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(command.to_string().into()))?;
        let deadline = Instant::now() + Duration::from_secs(8);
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
        let result=self.rpc("Runtime.evaluate",json!({"expression":expression,"returnByValue":true,"awaitPromise":false,"userGesture":false}),Some(session))?;
        if result.get("exceptionDetails").is_some() {
            bail!("page inspection failed");
        }
        Ok(result["result"]["value"].clone())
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
                "click" | "type" => {
                    let selector = serde_json::to_string(text(a, "selector", 1024)?)?;
                    // A fixed script obtains a visible hit-tested target.
                    // The selector is data, never arbitrary JS. No password
                    // field values are read or inserted.
                    let focus = if action == "type" {
                        "if(e.matches('input[type=password]')||!(e.matches('input:not([type=hidden]),textarea')||e.isContentEditable)||e.disabled||e.readOnly)return null;e.focus();"
                    } else {
                        ""
                    };
                    let expression = format!(
                        "(()=>{{const e=document.querySelector({selector});if(!e)return null;e.scrollIntoView({{block:'center',inline:'center'}});const r=e.getBoundingClientRect();const x=r.left+r.width/2,y=r.top+r.height/2;if(r.width<=0||r.height<=0||x<0||y<0||x>=innerWidth||y>=innerHeight)return null;const h=document.elementFromPoint(x,y);if(!h||!(h===e||e.contains(h)))return null;{focus}return {{x,y,focused:document.activeElement===e||e.contains(document.activeElement)}};}})()"
                    );
                    let point = self.evaluate(&session, expression)?;
                    if point.is_null() {
                        return Err(invalid(
                            "selector did not resolve to an allowed visible target",
                        ));
                    }
                    if action == "type" {
                        if point["focused"] != true {
                            return Err(invalid("element focus not confirmed"));
                        }
                        let value = text(a, "text", 8192)?;
                        self.rpc("Input.insertText", json!({"text":value}), Some(&session))?;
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
