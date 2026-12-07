//! Read-only, bounded probes for explicitly configured local CLIProxy instances.
//! No management credentials are read or sent. Auth files contribute counts only.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProxyUsage {
    pub profile: String,
    pub online: bool,
    pub endpoint: String,
    pub models: Option<usize>,
    pub accounts: Option<usize>,
    pub disabled: Option<usize>,
    pub error: Option<String>,
    pub checked_at: u64,
}

static REMOTE: OnceLock<Mutex<Vec<ProxyUsage>>> = OnceLock::new();
pub fn set_remote(values: Vec<ProxyUsage>) {
    *REMOTE.get_or_init(Mutex::default).lock().unwrap() = values;
}
pub fn cached(profile: &str) -> Option<ProxyUsage> {
    REMOTE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap()
        .iter()
        .find(|v| v.profile.eq_ignore_ascii_case(profile))
        .cloned()
}

fn matches_config(base: &str, config: &serde_yaml::Value) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    url.scheme() == "http"
        && matches!(
            url.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        )
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().trim_end_matches('/') == "/v1"
        && url.query().is_none()
        && url.fragment().is_none()
        && config["server"]["port"]
            .as_u64()
            .or_else(|| config["port"].as_u64())
            == url.port_or_known_default().map(u64::from)
}

fn account_counts(dir: &Path) -> Option<(usize, usize)> {
    let mut total = 0;
    let mut disabled = 0;
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        if entry.path().extension().and_then(|v| v.to_str()) != Some("json") {
            continue;
        }
        // Fail closed on partial/unreadable rosters, never expose file names or contents.
        let bytes = std::fs::read(entry.path()).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        if value.get("type").and_then(|v| v.as_str()).is_none() {
            continue;
        }
        let is_disabled = value.get("disabled").and_then(|v| v.as_bool())?;
        total += 1;
        disabled += usize::from(is_disabled);
    }
    Some((total, disabled))
}

fn model_count(value: &serde_json::Value) -> Option<usize> {
    let models = value.get("data")?.as_array()?;
    if models
        .iter()
        .any(|m| m.get("id").and_then(|v| v.as_str()).is_none())
    {
        return None;
    }
    Some(models.len())
}

pub async fn fetch() -> Vec<ProxyUsage> {
    static CACHE: OnceLock<tokio::sync::Mutex<HashMap<String, (Instant, ProxyUsage)>>> =
        OnceLock::new();
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let root = home.join(".cliproxy-rs");
    let Some(local) = std::fs::read(root.join("config.yaml"))
        .ok()
        .and_then(|v| serde_yaml::from_slice::<serde_yaml::Value>(&v).ok())
    else {
        return Vec::new();
    };
    let config = crate::config::Config::load();
    let mut cache = CACHE.get_or_init(Default::default).lock().await;
    let mut result = Vec::new();
    for (name, profile) in &config.providers {
        if !matches_config(&profile.base_url, &local) {
            continue;
        }
        let identity = format!("{name}:{}", profile.base_url);
        if let Some((at, value)) = cache.get(&identity) {
            if at.elapsed() < Duration::from_secs(30) {
                result.push(value.clone());
                continue;
            }
        }
        let mut value = ProxyUsage {
            profile: name.clone(),
            endpoint: profile.base_url.clone(),
            checked_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            ..Default::default()
        };
        if let Some(dir) = local["oauth"]["auth-dir"]
            .as_str()
            .or_else(|| local["auth-dir"].as_str())
        {
            let dir = if let Some(rest) = dir.strip_prefix("~/") {
                home.join(rest)
            } else {
                std::path::PathBuf::from(dir)
            };
            if dir.is_absolute() {
                if let Some((total, disabled)) = account_counts(&dir) {
                    value.accounts = Some(total);
                    value.disabled = Some(disabled);
                }
            }
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build();
        if let Ok(client) = client {
            let mut request =
                client.get(format!("{}/models", profile.base_url.trim_end_matches('/')));
            let key = profile
                .api_key_env
                .as_deref()
                .and_then(|key| {
                    crate::provider_catalog::load_api_key_from_env_or_config(
                        key,
                        profile
                            .env_file
                            .as_deref()
                            .unwrap_or("openai-compatible.env"),
                    )
                })
                .or_else(|| profile.api_key.clone());
            if let Some(key) = key {
                request = request.bearer_auth(key);
            }
            match request.send().await {
                Ok(response) if response.status().is_success() => {
                    value.models = response
                        .json::<serde_json::Value>()
                        .await
                        .ok()
                        .as_ref()
                        .and_then(model_count);
                    value.online = value.models.is_some();
                    if !value.online {
                        value.error = Some("Invalid model response".into());
                    }
                }
                Ok(response) => {
                    value.error = Some(
                        if response.status().as_u16() == 401 {
                            "Client authentication failed"
                        } else {
                            "Proxy request failed"
                        }
                        .into(),
                    )
                }
                Err(_) => value.error = Some("Proxy unreachable".into()),
            }
        } else {
            value.error = Some("Probe unavailable".into());
        }
        cache.insert(identity, (Instant::now(), value.clone()));
        result.push(value);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_local_endpoint_only() {
        let config: serde_yaml::Value = serde_yaml::from_str("port: 8317").unwrap();
        assert!(matches_config("http://127.0.0.1:8317/v1", &config));
        for url in [
            "http://evil.test:8317/v1",
            "http://127.0.0.1:8318/v1",
            "http://secret@127.0.0.1:8317/v1",
            "http://127.0.0.1:8317/other",
        ] {
            assert!(!matches_config(url, &config));
        }
    }
    #[test]
    fn malformed_models_not_zero() {
        assert_eq!(
            model_count(&serde_json::json!({"data":[{"id":"future-model"}]})),
            Some(1)
        );
        assert_eq!(model_count(&serde_json::json!({"data":[]})), Some(0));
        for value in [serde_json::json!({}), serde_json::json!({"data":[{}]})] {
            assert_eq!(model_count(&value), None);
        }
    }
    #[test]
    fn v8_and_account_roster_are_read_only_aggregates() {
        let config: serde_yaml::Value =
            serde_yaml::from_str("server:\n  port: 8317\noauth:\n  auth-dir: /some/auth").unwrap();
        assert!(matches_config("http://localhost:8317/v1", &config));
        let dir = tempfile::tempdir().unwrap();
        for (name, disabled, weight) in [("one", false, 0), ("two", true, 1000)] {
            std::fs::write(dir.path().join(format!("{name}.json")), serde_json::to_vec(&serde_json::json!({"type":"codex", "disabled":disabled, "weight":weight,"email":"private@example.test","access_token":"secret"})).unwrap()).unwrap();
        }
        assert_eq!(account_counts(dir.path()), Some((2, 1)));
        std::fs::write(dir.path().join("broken.json"), "not json").unwrap();
        assert_eq!(account_counts(dir.path()), None);
    }
}

/// Tick-owned scheduling, never called from rendering. Coalesces all local apps.
pub fn poll_local() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let next = NEXT.load(Ordering::Relaxed);
    if now < next
        || NEXT
            .compare_exchange(next, now + 30, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async {
            set_remote(fetch().await);
        });
    }
}
