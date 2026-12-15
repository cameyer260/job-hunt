use crate::config::HttpConfig;
use anyhow::{Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

#[derive(Debug, Clone)]
pub struct FetchResponse {
    pub status: u16,
    pub body: String,
    pub from_cache: bool,
    pub final_url: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct CacheMeta {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    status: u16,
}

/// Shared polite HTTP client with per-host throttling and ETag/Last-Modified disk caching.
#[derive(Clone)]
pub struct HttpClient {
    client: Client,
    config: HttpConfig,
    cache_dir: PathBuf,
    host_locks: Arc<Mutex<HashMap<String, Instant>>>,
}

impl HttpClient {
    pub fn new(config: HttpConfig, cache_dir: PathBuf) -> Result<Self> {
        let _ = fs::create_dir_all(&cache_dir);
        let client = Client::builder()
            .cookie_store(true)
            .user_agent(&config.user_agent)
            .timeout(Duration::from_secs(config.timeout_secs))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .context("Failed to build reqwest HTTP client")?;
        Ok(Self {
            client,
            config,
            cache_dir,
            host_locks: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Build a fresh isolated reqwest client with its own cookie jar (useful for 2-step CSRF flows like Consider).
    pub fn new_session_client(&self) -> Result<Client> {
        Client::builder()
            .cookie_store(true)
            .user_agent(&self.config.user_agent)
            .timeout(Duration::from_secs(self.config.timeout_secs))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .context("Failed to build session reqwest client")
    }

    pub fn config(&self) -> &HttpConfig {
        &self.config
    }

    pub fn raw_client(&self) -> &Client {
        &self.client
    }

    fn ua_for_url(&self, url: &str) -> &str {
        if let Ok(parsed) = Url::parse(url) {
            if let Some(host) = parsed.host_str() {
                if host.ends_with("sec.gov") {
                    return &self.config.sec_user_agent;
                }
            }
        }
        &self.config.user_agent
    }

    pub async fn throttle_host(&self, url: &str) {
        let host = Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_lowercase()))
            .unwrap_or_else(|| "default".to_string());

        let min_delay_ms = if host.ends_with("sec.gov") {
            self.config.request_delay_ms.max(250) // SEC limit <= 10 req/s; keep <= 4 req/s
        } else {
            self.config.request_delay_ms
        };

        let delay = Duration::from_millis(min_delay_ms);
        let wait_for = {
            let mut map = self.host_locks.lock().await;
            let now = Instant::now();
            if let Some(&next_allowed) = map.get(&host) {
                if next_allowed > now {
                    let sleep_dur = next_allowed - now;
                    map.insert(host.clone(), next_allowed + delay);
                    Some(sleep_dur)
                } else {
                    map.insert(host.clone(), now + delay);
                    None
                }
            } else {
                map.insert(host.clone(), now + delay);
                None
            }
        };

        if let Some(dur) = wait_for {
            tokio::time::sleep(dur).await;
        }
    }

    fn cache_paths(&self, url: &str) -> (PathBuf, PathBuf) {
        let mut hasher = Sha256::new();
        hasher.update(url.as_bytes());
        let key = format!("{:x}", hasher.finalize());
        (
            self.cache_dir.join(format!("{key}.body")),
            self.cache_dir.join(format!("{key}.meta.json")),
        )
    }

    /// Fetch URL using conditional ETag/Last-Modified disk caching.
    pub async fn get_cached(&self, url: &str) -> Result<FetchResponse> {
        self.throttle_host(url).await;
        let (body_path, meta_path) = self.cache_paths(url);

        let cached_meta: Option<CacheMeta> = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let has_cached_body = body_path.exists();

        let mut req = self
            .client
            .get(url)
            .header(USER_AGENT, self.ua_for_url(url));

        if has_cached_body {
            if let Some(ref meta) = cached_meta {
                if let Some(ref etag) = meta.etag {
                    req = req.header(IF_NONE_MATCH, etag);
                }
                if let Some(ref lm) = meta.last_modified {
                    req = req.header(IF_MODIFIED_SINCE, lm);
                }
            }
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("HTTP GET failed for {url}"))?;
        let status = resp.status();
        let final_url = resp.url().to_string();

        if status == StatusCode::NOT_MODIFIED && has_cached_body {
            let body = fs::read_to_string(&body_path)
                .with_context(|| format!("Failed to read cached body for {url}"))?;
            return Ok(FetchResponse {
                status: 200,
                body,
                from_cache: true,
                final_url,
            });
        }

        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let last_modified = resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let body = resp
            .text()
            .await
            .with_context(|| format!("Failed to read HTTP body for {url}"))?;

        if status.is_success() && (etag.is_some() || last_modified.is_some()) {
            let _ = fs::create_dir_all(&self.cache_dir);
            let _ = fs::write(&body_path, &body);
            let meta = CacheMeta {
                url: url.to_string(),
                etag,
                last_modified,
                status: status.as_u16(),
            };
            if let Ok(json) = serde_json::to_string(&meta) {
                let _ = fs::write(&meta_path, json);
            }
        }

        Ok(FetchResponse {
            status: status.as_u16(),
            body,
            from_cache: false,
            final_url,
        })
    }

    /// Fetch URL without ETag cache, returning status + body text.
    pub async fn get_text(&self, url: &str) -> Result<FetchResponse> {
        self.get_text_with_headers(url, HeaderMap::new()).await
    }

    pub async fn get_text_with_headers(
        &self,
        url: &str,
        mut headers: HeaderMap,
    ) -> Result<FetchResponse> {
        self.throttle_host(url).await;
        if !headers.contains_key(USER_AGENT) {
            if let Ok(val) = HeaderValue::from_str(self.ua_for_url(url)) {
                headers.insert(USER_AGENT, val);
            }
        }
        let resp = self
            .client
            .get(url)
            .headers(headers)
            .send()
            .await
            .with_context(|| format!("HTTP GET failed for {url}"))?;
        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let body = resp
            .text()
            .await
            .with_context(|| format!("Failed to read HTTP body for {url}"))?;
        Ok(FetchResponse {
            status,
            body,
            from_cache: false,
            final_url,
        })
    }

    pub async fn post_json_with_headers(
        &self,
        url: &str,
        body: &serde_json::Value,
        mut headers: HeaderMap,
    ) -> Result<FetchResponse> {
        self.throttle_host(url).await;
        if !headers.contains_key(USER_AGENT) {
            if let Ok(val) = HeaderValue::from_str(self.ua_for_url(url)) {
                headers.insert(USER_AGENT, val);
            }
        }
        let resp = self
            .client
            .post(url)
            .headers(headers)
            .json(body)
            .send()
            .await
            .with_context(|| format!("HTTP POST failed for {url}"))?;
        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let text = resp
            .text()
            .await
            .with_context(|| format!("Failed to read HTTP POST body for {url}"))?;
        Ok(FetchResponse {
            status,
            body: text,
            from_cache: false,
            final_url,
        })
    }
}
