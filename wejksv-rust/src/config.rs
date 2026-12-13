use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "loopback")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub public_endpoint: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default = "owner_token")]
    pub owner_token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathRule {
    pub path: PathBuf,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub write: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WorkProfile {
    Fast,
    #[default]
    Balanced,
    Safe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkLimits {
    pub batch_max_items: usize,
    pub batch_default_chars: usize,
    pub batch_max_chars: usize,
    pub batch_concurrency: usize,
}

impl WorkProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Safe => "safe",
        }
    }

    pub fn limits(self) -> WorkLimits {
        match self {
            Self::Fast => WorkLimits {
                batch_max_items: 64,
                batch_default_chars: 60_000,
                batch_max_chars: 80_000,
                batch_concurrency: 8,
            },
            Self::Balanced => WorkLimits {
                batch_max_items: 32,
                batch_default_chars: 48_000,
                batch_max_chars: 64_000,
                batch_concurrency: 4,
            },
            Self::Safe => WorkLimits {
                batch_max_items: 10,
                batch_default_chars: 20_000,
                batch_max_chars: 30_000,
                batch_concurrency: 1,
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "config_version")]
    pub version: u32,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub oauth: OAuthConfig,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub work_profile: WorkProfile,
    #[serde(default)]
    pub path_rules: Vec<PathRule>,
    #[serde(default)]
    #[serde(skip)]
    pub path: PathBuf,
    #[serde(skip)]
    pub data_dir: PathBuf,
    #[serde(skip)]
    pub base_path: PathBuf,
}

fn config_version() -> u32 {
    1
}
fn loopback() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    32147
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: loopback(),
            port: default_port(),
        }
    }
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            public_endpoint: String::new(),
            issuer_url: String::new(),
            owner_token: owner_token(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            server: ServerConfig::default(),
            oauth: OAuthConfig::default(),
            autostart: false,
            work_profile: WorkProfile::Balanced,
            path_rules: Vec::new(),
            path: PathBuf::new(),
            data_dir: PathBuf::new(),
            base_path: PathBuf::new(),
        }
    }
}

pub fn owner_token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn normalize_endpoint(value: &str) -> Result<String> {
    let raw = value.trim().trim_end_matches('/');
    if raw.is_empty() {
        return Ok(String::new());
    }
    let mut parsed = Url::parse(raw).context("외부 주소는 http 또는 https URL이어야 합니다")?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        bail!("외부 주소는 http 또는 https URL이어야 합니다");
    }
    if parsed.scheme() != "https"
        && !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
    {
        bail!("외부 OAuth 주소는 HTTPS여야 합니다");
    }
    if parsed.username() != ""
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        bail!("외부 주소에는 계정, 쿼리 또는 조각을 넣을 수 없습니다");
    }
    if !matches!(parsed.path().trim_end_matches('/'), "/wjk" | "/webjk") {
        bail!("외부 주소 경로는 /wjk여야 합니다");
    }
    parsed.set_path("/wjk");
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

fn normalize_issuer(value: &str) -> Result<String> {
    let raw = value.trim().trim_end_matches('/');
    if raw.is_empty() {
        return Ok(String::new());
    }
    let parsed = Url::parse(raw).context("OAuth issuer must be an http or https URL")?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        bail!("OAuth issuer must be an http or https URL");
    }
    if parsed.scheme() != "https"
        && !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
    {
        bail!("A public OAuth issuer must use HTTPS");
    }
    if parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.username() != ""
        || parsed.password().is_some()
    {
        bail!("OAuth issuer must not contain credentials, a path, query, or fragment");
    }
    Ok(raw.to_string())
}

impl Config {
    pub fn load(data_dir: PathBuf, base_path: PathBuf, port_override: Option<u16>) -> Result<Self> {
        fs::create_dir_all(&data_dir)
            .with_context(|| format!("설정 디렉터리를 만들 수 없습니다: {}", data_dir.display()))?;
        let path = data_dir.join("webjk.config.json");
        let mut config: Config = if path.exists() {
            serde_json::from_slice(&fs::read(&path)?)
                .context("설정 파일이 올바른 JSON이 아닙니다")?
        } else {
            Config::default()
        };
        if config.version != 1 {
            bail!("지원하지 않는 설정 파일 버전입니다");
        }
        config.server.host = loopback();
        config.oauth.public_endpoint = normalize_endpoint(&config.oauth.public_endpoint)?;
        config.oauth.issuer_url = normalize_issuer(&config.oauth.issuer_url)?;
        if config.oauth.owner_token.len() < 20 {
            config.oauth.owner_token = owner_token();
        }
        if let Some(port) = port_override {
            config.server.port = port;
        }
        if config.server.port < 1024 {
            bail!("서버 포트는 1024에서 65535 사이여야 합니다");
        }
        if config.path_rules.len() > 128 {
            bail!("접근 제한은 최대 128개까지 설정할 수 있습니다");
        }
        let mut seen = std::collections::HashSet::new();
        for rule in &mut config.path_rules {
            if !rule.path.is_absolute() {
                bail!(
                    "접근 제한에는 절대 경로만 사용할 수 있습니다: {}",
                    rule.path.display()
                );
            }
            if !rule.path.is_dir() {
                bail!(
                    "접근 제한 대상은 디렉터리여야 합니다: {}",
                    rule.path.display()
                );
            }
            rule.path = rule
                .path
                .canonicalize()
                .unwrap_or_else(|_| rule.path.clone());
            let key = rule.path.display().to_string().to_lowercase();
            if !seen.insert(key) {
                bail!("중복된 접근 제한입니다: {}", rule.path.display());
            }
        }
        config.path = path;
        config.data_dir = data_dir;
        config.base_path = base_path;
        config.save()?;
        Ok(config)
    }

    pub fn issuer(&self) -> String {
        if !self.oauth.issuer_url.is_empty() {
            return self.oauth.issuer_url.clone();
        }
        Url::parse(&self.oauth.public_endpoint)
            .ok()
            .map(|u| {
                let host = u.host_str().unwrap_or_default();
                match u.port() {
                    Some(port) => format!("{}://{}:{}", u.scheme(), host, port),
                    None => format!("{}://{}", u.scheme(), host),
                }
            })
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let payload = serde_json::to_vec_pretty(self)?;
        atomic_write(&self.path, &payload)
    }
}

pub fn atomic_write(path: &Path, payload: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("webjk");
    let temp = path.with_file_name(format!(
        ".{name}.webjk-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    use std::io::Write;
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            };
            let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut moved = false;
            for attempt in 0..20 {
                let ok = unsafe {
                    MoveFileExW(
                        from.as_ptr(),
                        to.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                };
                if ok != 0 {
                    moved = true;
                    break;
                }
                let error = std::io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(5 | 32 | 33)) || attempt == 19 {
                    return Err(error.into());
                }
                std::thread::sleep(std::time::Duration::from_millis((attempt + 1) as u64));
            }
            if !moved {
                bail!("atomic file replacement did not complete");
            }
        }
        #[cfg(not(windows))]
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_atomic_writes_leave_one_complete_payload() {
        let root = std::env::temp_dir().join(format!(
            "webjk-atomic-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("state.json");
        let payloads: Vec<Vec<u8>> = (0..8)
            .map(|index| {
                format!(r#"{{"writer":{index},"data":"{}"}}"#, "x".repeat(4096)).into_bytes()
            })
            .collect();
        let barrier = Arc::new(Barrier::new(payloads.len()));
        let handles: Vec<_> = payloads
            .iter()
            .cloned()
            .map(|payload| {
                let target = target.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    atomic_write(&target, &payload).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let actual = fs::read(&target).unwrap();
        assert!(payloads.contains(&actual));
        assert!(
            fs::read_dir(&root)
                .unwrap()
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp"))
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn work_profiles_tune_batch_budget_monotonically() {
        let fast = WorkProfile::Fast.limits();
        let balanced = WorkProfile::Balanced.limits();
        let safe = WorkProfile::Safe.limits();
        assert_eq!(balanced.batch_max_items, 32);
        assert_eq!(balanced.batch_default_chars, 48_000);
        assert_eq!(balanced.batch_max_chars, 64_000);
        assert!(fast.batch_max_items > balanced.batch_max_items);
        assert!(balanced.batch_max_items > safe.batch_max_items);
        assert!(fast.batch_max_chars > balanced.batch_max_chars);
        assert!(balanced.batch_max_chars > safe.batch_max_chars);
        assert_eq!(fast.batch_concurrency, 8);
        assert_eq!(balanced.batch_concurrency, 4);
        assert_eq!(safe.batch_concurrency, 1);
        assert!(fast.batch_default_chars <= fast.batch_max_chars);
        assert!(balanced.batch_default_chars <= balanced.batch_max_chars);
        assert!(safe.batch_default_chars <= safe.batch_max_chars);
    }
}
