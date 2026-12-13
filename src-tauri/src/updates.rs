use collate_core::error::AppError;
use collate_engine::i18n::collate_error;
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

/// GitHub Releases API（`/repos/{owner}/{repo}/releases/latest`）的响应子集。
/// 直接把 feed 指向仓库时使用，避免再维护一份独立的 update 清单。
#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// 去掉 `v` / `V` 前缀；只接受纯 `x.y.z`，与 feed 的校验口径保持一致。
fn normalize_tag(tag: &str) -> &str {
    tag.trim()
        .strip_prefix('v')
        .or_else(|| tag.trim().strip_prefix('V'))
        .unwrap_or_else(|| tag.trim())
}

/// 按文件名挑出当前平台/架构的产物：架构标记优先，其次偏好安装包而非便携版。
fn pick_github_asset<'a>(
    release: &'a GithubRelease,
    platform: &str,
    arch: &str,
) -> Option<&'a GithubAsset> {
    fn score(name: &str, platform: &str, arch: &str) -> Option<i32> {
        let kind_ok = match platform {
            "darwin" => name.ends_with(".dmg"),
            "win32" => name.ends_with(".exe") && !name.contains("collate-cli"),
            _ => false,
        };
        if !kind_ok {
            return None;
        }
        let mut score = 0;
        let arm = name.contains("arm64") || name.contains("aarch64");
        let x64 = name.contains("x64") || name.contains("x86_64") || name.contains("amd64");
        if arm || x64 {
            if (arch == "arm64" && arm) || (arch == "x64" && x64) {
                score += 2;
            } else {
                return None;
            }
        }
        // 没有架构标记时按通用包处理（例如只发一个 Collate.exe 便携版），
        // 得分低于带架构标记的产物，不会抢掉安装包。既有分支保持不变。
        if name.contains("setup") || name.contains("installer") {
            score += 1;
        }
        Some(score)
    }

    release
        .assets
        .iter()
        .filter_map(|asset| {
            let name = asset.name.to_ascii_lowercase();
            score(&name, platform, arch).map(|s| (s, asset))
        })
        .max_by_key(|(s, _)| *s)
        .map(|(_, asset)| asset)
}

fn clamp_notes(notes: &str) -> String {
    const LIMIT: usize = 20_000;
    if notes.chars().count() <= LIMIT {
        return notes.to_string();
    }
    notes.chars().take(LIMIT).collect()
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
        // GitHub API 要求所有请求带 User-Agent；缺失时会直接返回 403。
        .header(
            reqwest::header::USER_AGENT,
            format!("Collate/{}", env!("CARGO_PKG_VERSION")),
        )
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

    // 两种 feed 形态：显式清单（version/notes/assets），或 GitHub Releases API 响应。
    // 后者让 feed 直接指向仓库，不必为每次发版额外维护一份清单文件。
    let (version, notes, download_url) =
        if let Ok(meta) = serde_json::from_slice::<ReleaseMetadata>(&body) {
            if !semver_re().is_match(&meta.version)
                || meta.notes.chars().count() > 20_000
                || meta.assets.len() > 10
            {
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
            (meta.version, meta.notes, asset.url.clone())
        } else if let Ok(release) = serde_json::from_slice::<GithubRelease>(&body) {
            let version = normalize_tag(&release.tag_name).to_string();
            if !semver_re().is_match(&version) {
                return Err(collate_error(
                    "UPDATE_CHECK_FAILED",
                    "updates.metadataInvalid",
                    &[],
                ));
            }
            let Some(asset) = pick_github_asset(&release, platform, arch) else {
                return Ok(json!({ "state": "current" }));
            };
            let notes = clamp_notes(release.body.as_deref().unwrap_or_default());
            (version, notes, asset.browser_download_url.clone())
        } else {
            return Err(collate_error(
                "UPDATE_CHECK_FAILED",
                "updates.metadataInvalid",
                &[],
            ));
        };

    if !newer(&version, current) {
        return Ok(json!({ "state": "current" }));
    }

    let download = Url::parse(&download_url)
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
        "version": version,
        "url": download.as_str(),
        "notes": notes,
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

    #[tokio::test]
    async fn sends_user_agent_required_by_github_api() {
        use std::sync::{Arc, Mutex};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&captured);
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            *sink.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"tag_name":"v1.0.0","assets":[]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });
        let url = format!("http://127.0.0.1:{}/feed.json", addr.port());
        check_updates_with_policy(Some(&url), "0.9.0", "windows", "x86_64", true)
            .await
            .unwrap();
        let req = captured.lock().unwrap().to_ascii_lowercase();
        assert!(req.contains("user-agent: collate/"), "{req}");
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

    #[tokio::test]
    async fn reads_github_release_payloads() {
        // feed 直接指向 api.github.com/.../releases/latest 时，按 tag 取版本、按文件名挑产物。
        let body = serde_json::to_vec(&json!({
            "tag_name": "v1.1.0",
            "name": "Collate v1.1.0",
            "body": "## 新增\n- 更新检查",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "Collate.exe",
                    "browser_download_url": "https://github.com/DashingMonkey/collate/releases/download/v1.1.0/Collate.exe"
                },
                {
                    "name": "Collate_1.1.0_x64-setup.exe",
                    "browser_download_url": "https://github.com/DashingMonkey/collate/releases/download/v1.1.0/Collate_1.1.0_x64-setup.exe"
                },
                {
                    "name": "Collate-1.1.0-mac-arm64.dmg",
                    "browser_download_url": "https://github.com/DashingMonkey/collate/releases/download/v1.1.0/Collate-1.1.0-mac-arm64.dmg"
                }
            ]
        }))
        .unwrap();

        let url = spawn_once("200 OK", "", body.clone()).await;
        let mac = check_updates_with_policy(Some(&url), "1.0.0", "darwin", "arm64", true)
            .await
            .unwrap();
        assert_eq!(mac["state"], json!("available"));
        assert_eq!(mac["version"], json!("1.1.0"));
        assert_eq!(
            mac["url"],
            json!(
                "https://github.com/DashingMonkey/collate/releases/download/v1.1.0/Collate-1.1.0-mac-arm64.dmg"
            )
        );
        assert_eq!(mac["notes"], json!("## 新增\n- 更新检查"));

        // Windows 侧应挑安装包而不是便携版 exe
        let win_url = spawn_once("200 OK", "", body).await;
        let win = check_updates_with_policy(Some(&win_url), "1.0.0", "win32", "x64", true)
            .await
            .unwrap();
        assert_eq!(
            win["url"],
            json!(
                "https://github.com/DashingMonkey/collate/releases/download/v1.1.0/Collate_1.1.0_x64-setup.exe"
            )
        );

        // 只挂便携版时也要能匹配（文件名无架构标记按通用包处理）
        let portable_body = serde_json::to_vec(&json!({
            "tag_name": "v1.1.0",
            "assets": [{
                "name": "Collate.exe",
                "browser_download_url": "https://example.com/Collate.exe"
            }]
        }))
        .unwrap();
        let portable_url = spawn_once("200 OK", "", portable_body).await;
        let portable =
            check_updates_with_policy(Some(&portable_url), "1.0.0", "win32", "x64", true)
                .await
                .unwrap();
        assert_eq!(portable["url"], json!("https://example.com/Collate.exe"));

        // 已是最新时返回 current
        let current_body = serde_json::to_vec(&json!({
            "tag_name": "v1.0.0",
            "assets": [{
                "name": "Collate-1.0.0-mac-arm64.dmg",
                "browser_download_url": "https://example.com/c.dmg"
            }]
        }))
        .unwrap();
        let current_url = spawn_once("200 OK", "", current_body).await;
        let current =
            check_updates_with_policy(Some(&current_url), "1.0.0", "darwin", "arm64", true)
                .await
                .unwrap();
        assert_eq!(current, json!({ "state": "current" }));
    }

    #[tokio::test]
    async fn release_metadata_notes_limit_counts_unicode_chars_consistently() {
        // 8,000 个中文字符约 24,000 UTF-8 字节，按字符数未超过 20,000 上限，应合法通过。
        let chinese_notes = "更".repeat(8_000);
        let body = serde_json::to_vec(&json!({
            "version": "1.2.0",
            "notes": chinese_notes,
            "assets": [{
                "platform": "darwin",
                "arch": "arm64",
                "url": "https://downloads.example.com/Collate-1.2.0.dmg"
            }]
        }))
        .unwrap();
        let url = spawn_once("200 OK", "", body).await;
        let res = check_updates_with_policy(Some(&url), "1.1.0", "darwin", "arm64", true)
            .await
            .unwrap();
        assert_eq!(res["state"], json!("available"));
        assert_eq!(res["notes"].as_str().unwrap().chars().count(), 8_000);
    }
}
