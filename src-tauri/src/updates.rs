use crate::i18n::collate_error;
use collate_core::error::AppError;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};
use url::Url;

#[derive(Deserialize)]
struct ReleaseConfig {
    feed: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseAsset {
    platform: String,
    arch: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseMetadata {
    version: String,
    notes: String,
    assets: Vec<ReleaseAsset>,
}

fn semver_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+\.\d+\.\d+$").unwrap())
}

pub fn release_feed() -> Option<String> {
    serde_json::from_str::<ReleaseConfig>(include_str!("../../shared/release.json"))
        .ok()
        .and_then(|c| c.feed)
}

pub fn newer(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> [u64; 3] {
        let mut out = [0u64; 3];
        for (idx, part) in s.split('.').take(3).enumerate() {
            out[idx] = part.parse().unwrap_or(0);
        }
        out
    };
    let a = parse(candidate);
    let b = parse(current);
    for i in 0..3 {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    false
}

pub async fn check_updates(
    feed: Option<&str>,
    current: &str,
    platform: &str,
    arch: &str,
) -> Result<Value, AppError> {
    check_updates_with_policy(feed, current, platform, arch, false).await
}

async fn check_updates_with_policy(
    feed: Option<&str>,
    current: &str,
    platform: &str,
    arch: &str,
    allow_loopback_http: bool,
) -> Result<Value, AppError> {
    let Some(feed_url) = feed.filter(|s| !s.trim().is_empty()) else {
        return Ok(json!({ "state": "unconfigured" }));
    };
    let url = Url::parse(feed_url)
        .map_err(|_| collate_error("UPDATE_CONFIG_ERROR", "updates.httpsRequired", &[]))?;
    let loopback_allowed = allow_loopback_http
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
    if (url.scheme() != "https" && !loopback_allowed)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(collate_error(
            "UPDATE_CONFIG_ERROR",
            "updates.httpsRequired",
            &[],
        ));
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| collate_error("UPDATE_CHECK_FAILED", "updates.checkFailed", &[]))?;

    let mut resp = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| collate_error("UPDATE_CHECK_FAILED", "updates.checkFailed", &[]))?;

    if !resp.status().is_success() {
        let status_str = resp.status().as_u16().to_string();
        return Err(collate_error(
            "UPDATE_CHECK_FAILED",
            "updates.httpError",
            &[("status", &status_str)],
        ));
    }

    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| collate_error("UPDATE_CHECK_FAILED", "updates.checkFailed", &[]))?
    {
        if body.len() + chunk.len() > 65_536 {
            return Err(collate_error(
                "UPDATE_CHECK_FAILED",
                "updates.metadataTooLarge",
                &[],
            ));
        }
        body.extend_from_slice(&chunk);
    }

    let meta: ReleaseMetadata = serde_json::from_slice(&body)
        .map_err(|_| collate_error("UPDATE_CHECK_FAILED", "updates.metadataInvalid", &[]))?;
    if !semver_re().is_match(&meta.version) || meta.notes.len() > 20_000 || meta.assets.len() > 10 {
        return Err(collate_error(
            "UPDATE_CHECK_FAILED",
            "updates.metadataInvalid",
            &[],
        ));
    }

    let Some(asset) = meta.assets.iter().find(|a| {
        matches!(a.platform.as_str(), "darwin" | "win32")
            && matches!(a.arch.as_str(), "arm64" | "x64")
            && a.platform == platform
            && a.arch == arch
    }) else {
        return Ok(json!({ "state": "current" }));
    };

    if !newer(&meta.version, current) {
        return Ok(json!({ "state": "current" }));
    }

    let download = Url::parse(&asset.url)
        .map_err(|_| collate_error("UPDATE_CHECK_FAILED", "updates.downloadUrlInvalid", &[]))?;
    if download.scheme() != "https"
        || !download.username().is_empty()
        || download.password().is_some()
    {
        return Err(collate_error(
            "UPDATE_CHECK_FAILED",
            "updates.downloadUrlInvalid",
            &[],
        ));
    }

    Ok(json!({
        "state": "available",
        "version": meta.version,
        "url": download.as_str(),
        "notes": meta.notes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn spawn_once(status: &str, extra_headers: &str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        let extra_headers = extra_headers.to_string();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 2048];
            let _ = socket.read(&mut req_buf).await;
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
                body.len()
            );
            let _ = socket.write_all(header.as_bytes()).await;
            let _ = socket.write_all(&body).await;
            let _ = socket.shutdown().await;
        });
        format!("http://127.0.0.1:{}/feed.json", addr.port())
    }

    #[test]
    fn compares_semver_versions() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.0.9", "0.1.0"));
    }

    #[tokio::test]
    async fn handles_unconfigured_feed_and_rejects_unsafe_feed_urls() {
        assert_eq!(
            check_updates(None, "0.1.0", "darwin", "arm64")
                .await
                .unwrap(),
            json!({ "state": "unconfigured" })
        );
        assert_eq!(
            check_updates(Some("   "), "0.1.0", "darwin", "arm64")
                .await
                .unwrap(),
            json!({ "state": "unconfigured" })
        );

        let http_err = check_updates(
            Some("http://updates.example.com/feed.json"),
            "0.1.0",
            "darwin",
            "arm64",
        )
        .await
        .unwrap_err();
        assert_eq!(http_err.code, "UPDATE_CONFIG_ERROR");
        assert_eq!(http_err.i18n_key.as_deref(), Some("updates.httpsRequired"));

        let cred_err = check_updates(
            Some("https://user:pass@updates.example.com/feed.json"),
            "0.1.0",
            "darwin",
            "arm64",
        )
        .await
        .unwrap_err();
        assert_eq!(cred_err.code, "UPDATE_CONFIG_ERROR");
        assert_eq!(cred_err.i18n_key.as_deref(), Some("updates.httpsRequired"));
    }

    #[tokio::test]
    async fn enforces_update_feed_trust_boundaries() {
        // 1. 禁止自动跟随重定向（302 返回 HTTP 错误）
        let redirect_url = spawn_once(
            "302 Found",
            "Location: https://evil.example.com/feed.json\r\n",
            Vec::new(),
        )
        .await;
        let redirect_err =
            check_updates_with_policy(Some(&redirect_url), "0.1.0", "darwin", "arm64", true)
                .await
                .unwrap_err();
        assert_eq!(redirect_err.code, "UPDATE_CHECK_FAILED");
        assert_eq!(redirect_err.i18n_key.as_deref(), Some("updates.httpError"));

        // 2. 超过 64 KiB 响应体拒绝
        let oversize_url = spawn_once("200 OK", "", vec![b'x'; 65_537]).await;
        let oversize_err =
            check_updates_with_policy(Some(&oversize_url), "0.1.0", "darwin", "arm64", true)
                .await
                .unwrap_err();
        assert_eq!(oversize_err.code, "UPDATE_CHECK_FAILED");
        assert_eq!(
            oversize_err.i18n_key.as_deref(),
            Some("updates.metadataTooLarge")
        );

        // 3. 未知字段被 deny_unknown_fields 拒绝
        let unknown_field_body = serde_json::to_vec(&json!({
            "version": "0.2.0",
            "notes": "release",
            "assets": [],
            "extra": true
        }))
        .unwrap();
        let unknown_url = spawn_once("200 OK", "", unknown_field_body).await;
        let unknown_err =
            check_updates_with_policy(Some(&unknown_url), "0.1.0", "darwin", "arm64", true)
                .await
                .unwrap_err();
        assert_eq!(unknown_err.code, "UPDATE_CHECK_FAILED");
        assert_eq!(
            unknown_err.i18n_key.as_deref(),
            Some("updates.metadataInvalid")
        );

        // 4. 非 https 下载链接被拒绝
        let http_download_body = serde_json::to_vec(&json!({
            "version": "0.2.0",
            "notes": "release",
            "assets": [{
                "platform": "darwin",
                "arch": "arm64",
                "url": "http://downloads.example.com/Collate.dmg"
            }]
        }))
        .unwrap();
        let bad_dl_url = spawn_once("200 OK", "", http_download_body).await;
        let bad_dl_err =
            check_updates_with_policy(Some(&bad_dl_url), "0.1.0", "darwin", "arm64", true)
                .await
                .unwrap_err();
        assert_eq!(bad_dl_err.code, "UPDATE_CHECK_FAILED");
        assert_eq!(
            bad_dl_err.i18n_key.as_deref(),
            Some("updates.downloadUrlInvalid")
        );

        // 5. 合法新版本返回 available，同版本返回 current
        let valid_body = serde_json::to_vec(&json!({
            "version": "0.2.0",
            "notes": "bug fixes",
            "assets": [{
                "platform": "darwin",
                "arch": "arm64",
                "url": "https://downloads.example.com/Collate-0.2.0.dmg"
            }]
        }))
        .unwrap();
        let ok_url = spawn_once("200 OK", "", valid_body.clone()).await;
        let available = check_updates_with_policy(Some(&ok_url), "0.1.0", "darwin", "arm64", true)
            .await
            .unwrap();
        assert_eq!(available["state"], json!("available"));
        assert_eq!(available["version"], json!("0.2.0"));

        let same_url = spawn_once("200 OK", "", valid_body).await;
        let current = check_updates_with_policy(Some(&same_url), "0.2.0", "darwin", "arm64", true)
            .await
            .unwrap();
        assert_eq!(current, json!({ "state": "current" }));
    }
}
