//! Read-only, bounded probes for explicitly configured local CLIProxy instances.
//! Management keys stay local and are sent only to the explicitly matched loopback instance.
//! Auth files contribute counts only. Quota snapshots use read-only GET requests.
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
    #[serde(default)]
    pub quota: Option<ProxyQuota>,
    /// Fixed, credential-free reason the quota probe could not supply data.
    #[serde(default)]
    pub quota_error: Option<String>,
}

/// Pool availability when supplied by CLIProxy, with legacy conservative fallback.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProxyQuota {
    pub five_hour: Option<f32>,
    pub five_hour_resets_at: Option<String>,
    pub seven_day: Option<f32>,
    pub seven_day_resets_at: Option<String>,
    pub stale: bool,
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

/// Read-only snapshot for UI reports. Remote clients use only daemon-published
/// values here, never their own local configuration or credential files.
pub fn snapshots() -> Vec<ProxyUsage> {
    REMOTE.get_or_init(Mutex::default).lock().unwrap().clone()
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

fn management_key(path: &Path) -> Option<String> {
    // Never use the bcrypt value from config.yaml as a credential.
    let contents = std::fs::read_to_string(path).ok()?;
    contents
        .lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
            let (name, value) = line.split_once('=')?;
            (name.trim() == "CLIPROXY_MANAGEMENT_KEY")
                .then(|| value.trim().trim_matches(['\'', '"']).to_owned())
        })
        .filter(|key| !key.is_empty() && !key.chars().any(char::is_control))
        .last()
}

fn parse_quota(payload: &serde_json::Value) -> Option<ProxyQuota> {
    // Overview windows describe the worst account, not the available pool.
    // Use the plugin's capacity-aware aggregate rather than averaging plans here.
    if let Some(pool) = payload.get("availability").and_then(|v| v.as_array()) {
        let pool = pool.iter().find(|row| row["key"] == "codex")?;
        let used = |field: &str| {
            pool[field]
                .as_f64()
                .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
                .map(|remaining| ((100.0 - remaining) / 100.0) as f32)
        };
        let quota = ProxyQuota {
            five_hour: used("short_remaining_percent"),
            seven_day: used("weekly_remaining_percent"),
            // Accounts reset independently. A worst-account reset is not a pool reset.
            stale: payload["stale"].as_bool().unwrap_or(true)
                || !payload["snapshot_complete"].as_bool().unwrap_or(false),
            ..Default::default()
        };
        return (quota.five_hour.is_some() || quota.seven_day.is_some()).then_some(quota);
    }
    let overview = payload
        .get("overview")?
        .as_array()?
        .iter()
        .find(|row| row["provider"] == "codex" && row["family"] == "gpt")?;
    let windows = overview.get("windows")?.as_array()?;
    let mut quota = ProxyQuota {
        stale: payload["stale"].as_bool().unwrap_or(true)
            || !payload["snapshot_complete"].as_bool().unwrap_or(false)
            || overview["stale"].as_bool().unwrap_or(true),
        ..Default::default()
    };
    for window in windows {
        let Some(percent) = window["used_percent"]
            .as_f64()
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        else {
            continue;
        };
        let reset = window["reset_at"]
            .as_str()
            .filter(|v| chrono::DateTime::parse_from_rfc3339(v).is_ok())
            .map(str::to_owned);
        let ratio = percent as f32 / 100.0;
        match window["name"].as_str() {
            Some("five-hour") => {
                quota.five_hour = Some(ratio);
                quota.five_hour_resets_at = reset;
            }
            Some("weekly") => {
                quota.seven_day = Some(ratio);
                quota.seven_day_resets_at = reset;
            }
            _ => {}
        }
    }
    (quota.five_hour.is_some() || quota.seven_day.is_some()).then_some(quota)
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

fn quota_status_error(status: reqwest::StatusCode) -> &'static str {
    match status.as_u16() {
        401 | 403 => "Management authentication failed",
        404 => "Quota monitor unavailable",
        429 => "Quota monitor rate limited",
        _ => "Quota request failed",
    }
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
            if value.online {
                if let Some(key) = management_key(&root.join("keys.env")) {
                    let endpoint = profile
                        .base_url
                        .trim_end_matches('/')
                        .trim_end_matches("/v1");
                    match client
                        .get(format!(
                            "{endpoint}/v0/management/plugins/quota-monitor/data/accounts"
                        ))
                        .bearer_auth(key)
                        .send()
                        .await
                    {
                        Ok(response) if response.status().is_success() => {
                            value.quota = response
                                .json::<serde_json::Value>()
                                .await
                                .ok()
                                .as_ref()
                                .and_then(parse_quota);
                            if value.quota.is_none() {
                                value.quota_error = Some("Quota data unavailable".into());
                            }
                        }
                        Ok(response) => {
                            value.quota_error = Some(quota_status_error(response.status()).into())
                        }
                        Err(_) => value.quota_error = Some("Quota monitor unreachable".into()),
                    }
                } else {
                    value.quota_error = Some("Management key unavailable".into());
                }
            } else {
                value.quota_error = Some("Proxy offline".into());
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
    fn quota_windows_are_conservative_and_unknown_is_not_zero() {
        let payload = serde_json::json!({"stale":false,"snapshot_complete":true,"overview":[{"provider":"codex","family":"gpt","stale":false,"windows":[{"name":"five-hour","used_percent":100,"reset_at":"2026-12-08T00:44:13Z"},{"name":"weekly","used_percent":50,"reset_at":"2026-12-12T10:15:14Z"}]}]});
        let quota = parse_quota(&payload).unwrap();
        assert_eq!(quota.five_hour, Some(1.0));
        assert_eq!(quota.seven_day, Some(0.5));
        assert!(!quota.stale);
        let mut unknown = payload.clone();
        unknown["overview"][0]["windows"][0]["used_percent"] = serde_json::Value::Null;
        let quota = parse_quota(&unknown).unwrap();
        assert_eq!(quota.five_hour, None);
        unknown["stale"] = true.into();
        assert!(parse_quota(&unknown).unwrap().stale);
        unknown["overview"][0]["windows"][1]["used_percent"] = 101.into();
        assert!(parse_quota(&unknown).is_none());
    }

    #[test]
    fn pool_availability_overrides_exhausted_account_overview() {
        let payload = serde_json::json!({
            "stale": false, "snapshot_complete": true,
            "availability": [{"key": "codex", "accounts": 5,
                "short_remaining_percent": 79.6, "weekly_remaining_percent": 41.2}],
            "overview": [{"provider": "codex", "family": "gpt", "stale": false,
                "windows": [{"name": "weekly", "used_percent": 100,
                    "reset_at": "2026-12-12T10:15:14Z"}]}]
        });
        let quota = parse_quota(&payload).unwrap();
        assert!((quota.five_hour.unwrap() - 0.204).abs() < 0.0001);
        assert!((quota.seven_day.unwrap() - 0.588).abs() < 0.0001);
        assert!(!quota.stale);
        assert!(quota.five_hour_resets_at.is_none());
        assert!(quota.seven_day_resets_at.is_none());
        let mut partial = payload.clone();
        partial["availability"][0]["short_remaining_percent"] = serde_json::Value::Null;
        partial["snapshot_complete"] = false.into();
        let quota = parse_quota(&partial).unwrap();
        assert!(quota.five_hour.is_none());
        assert!(quota.stale);
        partial["availability"][0]["weekly_remaining_percent"] = 101.into();
        assert!(parse_quota(&partial).is_none());
        partial["availability"] = serde_json::json!([]);
        assert!(parse_quota(&partial).is_none());
    }

    #[test]
    fn management_key_uses_explicit_name_and_never_config_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.env");
        std::fs::write(&path, "# CLIPROXY_MANAGEMENT_KEY=comment\nCLIPROXY_CLIENT_KEY=client\nexport CLIPROXY_MANAGEMENT_KEY='management'\n").unwrap();
        assert_eq!(management_key(&path).as_deref(), Some("management"));
        assert!(management_key(&dir.path().join("missing")).is_none());
    }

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
    fn quota_errors_are_bounded_and_do_not_include_response_bodies() {
        for (status, expected) in [
            (401, "Management authentication failed"),
            (403, "Management authentication failed"),
            (404, "Quota monitor unavailable"),
            (429, "Quota monitor rate limited"),
            (500, "Quota request failed"),
        ] {
            assert_eq!(
                quota_status_error(reqwest::StatusCode::from_u16(status).unwrap()),
                expected
            );
        }
        let legacy = serde_json::json!({"profile":"local","online":true,"endpoint":"http://127.0.0.1:8317/v1","models":2,"accounts":null,"disabled":null,"error":null,"checked_at":1});
        let snapshot: ProxyUsage = serde_json::from_value(legacy).unwrap();
        assert!(snapshot.quota_error.is_none());
    }

    #[test]
    fn quota_percentages_do_not_require_reset_metadata() {
        let payload = serde_json::json!({"stale":false,"snapshot_complete":true,"overview":[{"provider":"codex","family":"gpt","stale":false,"windows":[{"name":"five-hour","used_percent":25},{"name":"weekly","used_percent":null,"reset_at":"invalid"}]}]});
        let quota = parse_quota(&payload).unwrap();
        assert_eq!(quota.five_hour, Some(0.25));
        assert!(quota.five_hour_resets_at.is_none());
        assert!(quota.seven_day.is_none());
        assert!(!quota.stale);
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
