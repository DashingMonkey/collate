use super::cvss::{
    CVSS_V4_LOOKUP, parse_cvss_v2_base_score, parse_cvss_v3_base_score, parse_cvss_v4_score,
    score_to_severity, severity_rank,
};
use super::osv::{
    OsvVulnDetail, PackageScanEntry, extract_vuln_severity, merge_package_advisories,
};
use super::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

#[test]
fn parses_package_lock_v3_and_skips_private_registry() {
    let raw = r#"{
        "name": "demo",
        "lockfileVersion": 3,
        "packages": {
            "": { "name": "demo", "version": "1.0.0" },
            "node_modules/lodash": {
                "version": "4.17.20",
                "resolved": "https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"
            },
            "node_modules/vitest": {
                "version": "5.0.0",
                "dev": true,
                "resolved": "https://registry.npmmirror.com/vitest/-/vitest-5.0.0.tgz"
            },
            "node_modules/@corp/secret-auth": {
                "version": "2.1.0",
                "resolved": "https://npm.corp.internal/@corp/secret-auth/-/secret-auth-2.1.0.tgz"
            },
            "node_modules/local-pkg": {
                "resolved": "packages/local-pkg",
                "link": true
            }
        }
    }"#;
    let res = parse_lockfile("package-lock.json", raw);
    assert!(res.parse_error.is_none());
    assert_eq!(res.skipped_private, 1);
    assert_eq!(res.dependencies.len(), 2);
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "lodash" && d.version == "4.17.20" && !d.dev)
    );
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "vitest" && d.version == "5.0.0" && d.dev)
    );
}

#[test]
fn parses_pnpm_lock_v9_and_v6_and_skips_private_tarballs() {
    let raw = r#"lockfileVersion: '9.0'
packages:
  lodash@4.17.20:
    resolution: {integrity: sha512-xxx}
  '@types/react@19.0.0(react@19.0.0)':
    resolution: {integrity: sha512-yyy}
    dev: true
  '@corp/private@1.0.0':
    resolution: {tarball: https://npm.corp.internal/private-1.0.0.tgz}
  /axios@1.6.0:
    resolution: {integrity: sha512-zzz}
snapshots:
  lodash@4.17.20: {}
"#;
    let res = parse_lockfile("pnpm-lock.yaml", raw);
    assert_eq!(res.skipped_private, 1);
    assert_eq!(res.dependencies.len(), 3);
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "lodash" && d.version == "4.17.20")
    );
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "@types/react" && d.version == "19.0.0" && d.dev)
    );
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "axios" && d.version == "1.6.0")
    );
}

#[test]
fn parses_yarn_lock_classic_and_berry() {
    let raw = r#"# yarn lockfile v1

lodash@^4.17.20:
  version "4.17.20"
  resolved "https://registry.yarnpkg.com/lodash/-/lodash-4.17.20.tgz"

"@corp/internal@^1.0.0":
  version "1.0.0"
  resolved "https://npm.internal.corp/@corp/internal-1.0.0.tgz"

"axios@npm:^1.6.0":
  version: 1.6.2
  resolution: "axios@npm:1.6.2"
"#;
    let res = parse_lockfile("yarn.lock", raw);
    assert_eq!(res.skipped_private, 1);
    assert_eq!(res.dependencies.len(), 2);
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "lodash" && d.version == "4.17.20")
    );
    assert!(
        res.dependencies
            .iter()
            .any(|d| d.name == "axios" && d.version == "1.6.2")
    );
}

#[test]
fn parses_cargo_lock_filtering_local_and_private_crates() {
    let raw = r#"
version = 4

[[package]]
name = "collate-engine"
version = "1.4.0"

[[package]]
name = "reqwest"
version = "0.12.9"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "corp-internal"
version = "0.2.0"
source = "git+https://git.corp.internal/corp-internal.git"
"#;
    let res = parse_lockfile("Cargo.lock", raw);
    assert!(res.parse_error.is_none());
    assert_eq!(res.skipped_private, 2);
    assert_eq!(res.dependencies.len(), 1);
    assert_eq!(res.dependencies[0].ecosystem, "crates.io");
    assert_eq!(res.dependencies[0].name, "reqwest");
    assert_eq!(res.dependencies[0].version, "0.12.9");
}

#[test]
fn parses_go_sum_strips_v_prefix_and_skips_private_hosts() {
    let raw = r#"
golang.org/x/net v0.10.0 h1:abc=
golang.org/x/net v0.10.0/go.mod h1:def=
git.corp.internal/team/auth v1.2.3 h1:ghi=
localhost/demo v0.1.0 h1:jkl=
"#;
    let res = parse_lockfile("go.sum", raw);
    assert_eq!(res.skipped_private, 2);
    assert_eq!(res.dependencies.len(), 1);
    assert_eq!(res.dependencies[0].ecosystem, "Go");
    assert_eq!(res.dependencies[0].name, "golang.org/x/net");
    assert_eq!(res.dependencies[0].version, "0.10.0");
}

#[test]
fn parses_python_requirements_uv_and_poetry() {
    let req = r#"
# comment
requests[security]==2.31.0; python_version >= "3.8"
urllib3==2.0.7 --hash=sha256:abc
-r other.txt
internal-pkg @ git+https://git.corp.internal/pkg.git
unpinned>=1.0
"#;
    let r1 = parse_lockfile("requirements.txt", req);
    assert_eq!(r1.skipped_private, 1);
    assert_eq!(r1.dependencies.len(), 2);
    assert_eq!(r1.unfollowed_includes, vec!["other.txt"]);

    let uv = r#"
version = 1
[[package]]
name = "myapp"
version = "0.1.0"
source = { virtual = "." }

[[package]]
name = "fastapi"
version = "0.115.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "corp-sdk"
version = "1.0.0"
source = { registry = "https://pypi.corp.internal/simple" }
"#;
    let r2 = parse_lockfile("uv.lock", uv);
    assert_eq!(r2.skipped_private, 2);
    assert_eq!(r2.dependencies.len(), 1);
    assert_eq!(r2.dependencies[0].name, "fastapi");

    let poetry = r#"
[[package]]
name = "django"
version = "5.1.0"
category = "main"

[[package]]
name = "private-lib"
version = "0.3.0"
[package.source]
type = "git"
url = "https://git.corp.internal/private-lib.git"
"#;
    let r3 = parse_lockfile("poetry.lock", poetry);
    assert_eq!(r3.skipped_private, 1);
    assert_eq!(r3.dependencies.len(), 1);
    assert_eq!(r3.dependencies[0].name, "django");
}

#[test]
fn cvss_v3_base_score_matches_spec() {
    let crit = parse_cvss_v3_base_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H").unwrap();
    assert!((crit - 9.8).abs() < 0.01);
    assert_eq!(score_to_severity(crit), "critical");

    let high = parse_cvss_v3_base_score("CVSS:3.1/AV:N/AC:L/PR:H/UI:N/S:U/C:H/I:H/A:H").unwrap();
    assert!((high - 7.2).abs() < 0.01);
    assert_eq!(score_to_severity(high), "high");
}

async fn spawn_mock_osv(responses: HashMap<String, String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let responses = responses.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32 * 1024];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) = match responses.get(path) {
                    Some(b) => ("200 OK", b.as_str()),
                    None => ("404 Not Found", "{}"),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

#[tokio::test]
async fn end_to_end_osv_audit_merges_aliases_and_tags_diff_introduced() {
    let mut responses = HashMap::new();
    responses.insert(
        "/v1/querybatch".to_string(),
        json!({
            "results": [
                { "vulns": [{ "id": "GHSA-35jh-r3h4-6jhm" }, { "id": "CVE-2021-23337" }] }
            ]
        })
        .to_string(),
    );
    responses.insert(
        "/v1/vulns/GHSA-35jh-r3h4-6jhm".to_string(),
        json!({
            "id": "GHSA-35jh-r3h4-6jhm",
            "aliases": ["CVE-2021-23337"],
            "summary": "Command Injection in lodash",
            "database_specific": { "severity": "HIGH" },
            "affected": [{
                "package": { "ecosystem": "npm", "name": "lodash" },
                "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": "4.17.21" }] }]
            }],
            "references": [{ "type": "ADVISORY", "url": "https://nvd.nist.gov/vuln/detail/CVE-2021-23337" }]
        })
        .to_string(),
    );
    responses.insert(
        "/v1/vulns/CVE-2021-23337".to_string(),
        json!({
            "id": "CVE-2021-23337",
            "aliases": ["GHSA-35jh-r3h4-6jhm"],
            "summary": "Lodash template command injection",
            "severity": [{ "type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:H/UI:N/S:U/C:H/I:H/A:H" }]
        })
        .to_string(),
    );

    let base_url = spawn_mock_osv(responses).await;
    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#.to_string(),
            touched_in_diff: true,
            previous_content: Some(r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"}}}"#.to_string()),
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    assert_eq!(res.queried_packages, 1);
    assert_eq!(res.vulnerabilities.len(), 1);
    let v = &res.vulnerabilities[0];
    assert_eq!(v.primary_id, "CVE-2021-23337");
    assert_eq!(v.aliases, vec!["GHSA-35jh-r3h4-6jhm"]);
    assert_eq!(v.severity, "high");
    assert_eq!(v.fixed_versions, vec!["4.17.21"]);
    assert_eq!(v.introduced_in_change, Some(true));
}

#[tokio::test]
async fn zero_vuln_scan_generates_clean_short_circuit_report() {
    let mut responses = HashMap::new();
    responses.insert(
        "/v1/querybatch".to_string(),
        json!({ "results": [{}] }).to_string(),
    );
    let base_url = spawn_mock_osv(responses).await;
    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "Cargo.lock".to_string(),
            content: "version = 4\n[[package]]\nname = \"serde\"\nversion = \"1.0.215\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n".to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    assert!(res.vulnerabilities.is_empty());
    let (md_zh, st_zh) = render_zero_vuln_report(&res, Locale::ZhCn);
    assert!(md_zh.contains("0 漏洞"));
    assert!(st_zh.findings.is_empty());
    let (md_en, st_en) = render_zero_vuln_report(&res, Locale::En);
    assert!(md_en.contains("0 known vulnerabilities"));
    assert!(st_en.findings.is_empty());
}

#[test]
fn parses_pnpm_keys_with_underscores_and_v5_v6_v9_peer_suffixes() {
    let raw = r#"lockfileVersion: '9.0'
packages:
  lodash_es@4.17.21:
    resolution: {integrity: sha512-a}
  '@scope/my_pkg@1.0.0':
    resolution: {integrity: sha512-b}
  '/foo_bar@1.2.3_react@18.0.0':
    resolution: {integrity: sha512-c}
  '/@scope/my_pkg@1.2.3_@types+react@18.0.0':
    resolution: {integrity: sha512-d}
  '/@scope/v5_pkg/2.0.0_react@18.0.0':
    resolution: {integrity: sha512-e}
  '/plain_v5/3.1.4':
    resolution: {integrity: sha512-f}
  'custom.registry.internal/ignored_pkg/1.0.0':
    resolution: {integrity: sha512-g}
"#;
    let res = parse_lockfile("pnpm-lock.yaml", raw);
    let pairs: HashSet<(&str, &str)> = res
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), d.version.as_str()))
        .collect();
    assert_eq!(pairs.len(), 6);
    assert_eq!(res.skipped_private, 1);
    assert!(pairs.contains(&("lodash_es", "4.17.21")));
    assert!(pairs.contains(&("@scope/my_pkg", "1.0.0")));
    assert!(pairs.contains(&("foo_bar", "1.2.3")));
    assert!(pairs.contains(&("@scope/my_pkg", "1.2.3")));
    assert!(pairs.contains(&("@scope/v5_pkg", "2.0.0")));
    assert!(pairs.contains(&("plain_v5", "3.1.4")));
    assert!(!pairs.iter().any(|(n, _)| *n == "@scope"));
}

#[test]
fn parses_yarn_npm_aliases_and_skips_private_resolutions() {
    let raw = r#"# yarn lockfile v1

"my-alias@npm:lodash@^4.17.20":
  version "4.17.20"
  resolved "https://registry.yarnpkg.com/lodash/-/lodash-4.17.20.tgz"

"scoped-alias@npm:@scope/real-pkg@^2.0.0":
  version "2.1.0"
  resolved "https://registry.npmjs.org/@scope/real-pkg/-/real-pkg-2.1.0.tgz"

"berry-alias@npm:axios":
  version: 1.6.2
  resolution: "axios@npm:1.6.2"

"private-tarball@https://npm.corp.internal/private-1.0.0.tgz":
  version: 1.0.0
  resolution: "private-tarball@https://npm.corp.internal/private-1.0.0.tgz"
"#;
    let res = parse_lockfile("yarn.lock", raw);
    assert_eq!(res.skipped_private, 1);
    let pairs: HashSet<(&str, &str)> = res
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), d.version.as_str()))
        .collect();
    assert_eq!(pairs.len(), 3);
    assert!(pairs.contains(&("lodash", "4.17.20")));
    assert!(pairs.contains(&("@scope/real-pkg", "2.1.0")));
    assert!(pairs.contains(&("axios", "1.6.2")));
}

#[test]
fn zero_vuln_report_escapes_multiline_and_pipe_parse_errors_and_notes_go_sum() {
    let broken_toml = parse_lockfile("Cargo.lock", "[[package]\nname =");
    assert!(broken_toml.parse_error.is_some());
    let res = DependencyAuditResult {
        lockfiles: vec![
            LockfileAuditSummary {
                repo_name: "my|repo".to_string(),
                path: "sub|dir/Cargo.lock".to_string(),
                ecosystem: "crates.io".to_string(),
                package_count: 0,
                skipped_private: 0,
                unpinned_count: 0,
                touched_in_diff: false,
                parse_error: broken_toml.parse_error,
                previous_unavailable: None,
                unfollowed_includes: Vec::new(),
            },
            LockfileAuditSummary {
                repo_name: "my|repo".to_string(),
                path: "go.sum".to_string(),
                ecosystem: "Go".to_string(),
                package_count: 1,
                skipped_private: 0,
                unpinned_count: 0,
                touched_in_diff: false,
                parse_error: None,
                previous_unavailable: None,
                unfollowed_includes: Vec::new(),
            },
        ],
        skipped_lockfiles: Vec::new(),
        ecosystem_counts: BTreeMap::from([("Go".to_string(), 1)]),
        total_packages: 1,
        queried_packages: 1,
        skipped_private_packages: 0,
        skipped_unpinned_packages: 0,
        truncated_packages: false,
        truncated_advisories: false,
        truncated_advisory_count: 0,
        failed_advisory_detail_count: 0,
        pagination_truncated: false,
        truncated_paths: false,
        truncated_lockfiles: false,
        vulnerabilities: Vec::new(),
        elapsed_ms: 12,
    };
    for locale in [Locale::ZhCn, Locale::En] {
        let (md, _) = render_zero_vuln_report(&res, locale);
        let cargo_row = md
            .lines()
            .find(|l| l.contains("Cargo.lock"))
            .expect("cargo lockfile row");
        assert!(cargo_row.starts_with("| "));
        assert!(cargo_row.ends_with(" |"));
        assert!(cargo_row.contains("my\\|repo"));
        assert!(cargo_row.contains("sub\\|dir/Cargo.lock"));
        assert!(!cargo_row.contains('\n'));
        let lims = res.audit_limitations(locale);
        assert!(
            lims.iter()
                .any(|s| s.contains("go.sum") && s.contains("go.mod"))
        );
    }
}

async fn spawn_mock_osv_handler<F>(handler: F) -> String
where
    F: Fn(&str, &str) -> (&'static str, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut content_len: Option<usize> = None;
                let mut header_end: Option<usize> = None;
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse::<usize>().ok();
                            }
                        }
                    }
                    if let Some(he) = header_end {
                        let expected = he + content_len.unwrap_or(0);
                        if buf.len() >= expected {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf);
                let first_line = text.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let body = header_end
                    .map(|he| String::from_utf8_lossy(&buf[he..]).to_string())
                    .unwrap_or_default();
                let (status, resp_body) = (handler)(path, &body);
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(resp_body.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

#[tokio::test]
async fn osv_truncation_and_partial_detail_failure_omit_unfetched_and_report_limitations() {
    let base_url = spawn_mock_osv_handler(|path, _body| {
        if path == "/v1/querybatch" {
            let vulns: Vec<Value> = (1..=65)
                .map(|i| json!({ "id": format!("GHSA-test-{i:04}") }))
                .collect();
            (
                "200 OK",
                json!({ "results": [{ "vulns": vulns }] }).to_string(),
            )
        } else if path == "/v1/vulns/GHSA-test-0001" {
            ("503 Service Unavailable", "{}".to_string())
        } else if let Some(vid) = path.strip_prefix("/v1/vulns/") {
            (
                "200 OK",
                json!({
                    "id": vid,
                    "summary": format!("Advisory {vid}"),
                    "database_specific": { "severity": "LOW" }
                })
                .to_string(),
            )
        } else {
            ("404 Not Found", "{}".to_string())
        }
    })
    .await;

    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#.to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    // 65 matched -> 60 requested (5 truncated), 1 failed detail fetch -> exactly 59 real advisories, zero fake "medium" rows.
    assert_eq!(res.vulnerabilities.len(), 59);
    assert!(res.vulnerabilities.iter().all(|v| v.severity == "low"));
    assert!(res.truncated_advisories);
    assert_eq!(res.truncated_advisory_count, 5);
    assert_eq!(res.failed_advisory_detail_count, 1);

    let lims_zh = res.audit_limitations(Locale::ZhCn);
    assert!(lims_zh.iter().any(|s| s.contains("5 条")));
    assert!(lims_zh.iter().any(|s| s.contains("1 条")));
    let lims_en = res.audit_limitations(Locale::En);
    assert!(lims_en.iter().any(|s| s.contains("omitted 5 additional")));
    assert!(lims_en.iter().any(|s| s.contains("for 1 matched")));
}

#[tokio::test]
async fn osv_all_detail_fetches_failed_returns_error_not_zero_vulns() {
    let base_url = spawn_mock_osv_handler(|path, _body| {
        if path == "/v1/querybatch" {
            (
                "200 OK",
                json!({ "results": [{ "vulns": [{ "id": "GHSA-fail-0001" }] }] }).to_string(),
            )
        } else {
            ("429 Too Many Requests", "{}".to_string())
        }
    })
    .await;

    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#.to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let err = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .expect_err("must fail loudly when all detail fetches fail");
    assert_eq!(err.code, "NETWORK_ERROR");
    assert_eq!(
        err.i18n_key.as_deref(),
        Some("dependencyAudit.osvFetchFailed")
    );
}

#[tokio::test]
async fn osv_querybatch_follows_next_page_token_pagination() {
    let base_url = spawn_mock_osv_handler(|path, body| {
        if path == "/v1/querybatch" {
            if body.contains("\"page_token\":\"page-2\"") {
                (
                    "200 OK",
                    json!({ "results": [{ "vulns": [{ "id": "GHSA-page-0002" }] }] }).to_string(),
                )
            } else {
                (
                    "200 OK",
                    json!({
                        "results": [{
                            "vulns": [{ "id": "GHSA-page-0001" }],
                            "next_page_token": "page-2"
                        }]
                    })
                    .to_string(),
                )
            }
        } else if let Some(vid) = path.strip_prefix("/v1/vulns/") {
            (
                "200 OK",
                json!({
                    "id": vid,
                    "summary": format!("Paged {vid}"),
                    "database_specific": { "severity": "HIGH" }
                })
                .to_string(),
            )
        } else {
            ("404 Not Found", "{}".to_string())
        }
    })
    .await;

    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#.to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    assert!(!res.pagination_truncated);
    let ids: HashSet<&str> = res
        .vulnerabilities
        .iter()
        .map(|v| v.primary_id.as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains("GHSA-page-0001"));
    assert!(ids.contains("GHSA-page-0002"));
}

#[test]
fn requirements_txt_skips_packages_when_non_public_index_or_find_links_declared() {
    let priv_index = r#"
-i https://pypi.corp.internal/simple
corp-auth==1.2.3
requests==2.31.0
"#;
    let r_priv = parse_lockfile("requirements.txt", priv_index);
    assert!(r_priv.dependencies.is_empty());
    assert_eq!(r_priv.skipped_private, 2);

    let priv_extra = r#"
--extra-index-url=https://nexus.company.com/repository/pypi/simple --trusted-host nexus.company.com
internal-sdk==0.9.0
"#;
    let r_extra = parse_lockfile("requirements.txt", priv_extra);
    assert!(r_extra.dependencies.is_empty());
    assert_eq!(r_extra.skipped_private, 1);

    let no_index = r#"
--no-index
--find-links ./wheels
local-wheel==2.0.0
"#;
    let r_no_idx = parse_lockfile("requirements.txt", no_index);
    assert!(r_no_idx.dependencies.is_empty());
    assert_eq!(r_no_idx.skipped_private, 1);

    let public_mirror = r#"
-i https://pypi.tuna.tsinghua.edu.cn/simple
--extra-index-url https://download.pytorch.org/whl/cu121
torch==2.4.0
requests==2.32.3
"#;
    let r_pub = parse_lockfile("requirements.txt", public_mirror);
    assert_eq!(r_pub.skipped_private, 0);
    assert_eq!(r_pub.dependencies.len(), 2);
}

#[test]
fn parses_poetry_2x_groups_and_legacy_category_for_dev_flag() {
    let raw = r#"
[[package]]
name = "fastapi"
version = "0.115.0"
groups = ["main"]

[[package]]
name = "pytest"
version = "8.3.0"
groups = ["dev"]

[[package]]
name = "ruff"
version = "0.6.0"
groups = ["lint", "test"]

[[package]]
name = "pydantic"
version = "2.9.0"
groups = ["main", "dev"]

[[package]]
name = "legacy-dev"
version = "1.0.0"
category = "dev"
"#;
    let res = parse_lockfile("poetry.lock", raw);
    assert!(res.parse_error.is_none());
    let dev_by_name: HashMap<&str, bool> = res
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), d.dev))
        .collect();
    assert_eq!(dev_by_name.get("fastapi"), Some(&false));
    assert_eq!(dev_by_name.get("pytest"), Some(&true));
    assert_eq!(dev_by_name.get("ruff"), Some(&true));
    assert_eq!(dev_by_name.get("pydantic"), Some(&false));
    assert_eq!(dev_by_name.get("legacy-dev"), Some(&true));
}

#[test]
fn zero_vuln_report_warns_when_zero_queried_or_parse_error_and_lists_parse_errors_in_limitations() {
    let broken = parse_lockfile("Cargo.lock", "[[package]\nname =");
    assert!(broken.parse_error.is_some());

    // Case A: all lockfiles failed to parse (queried_packages == 0)
    let res_parse_fail = DependencyAuditResult {
        lockfiles: vec![LockfileAuditSummary {
            repo_name: "demo".to_string(),
            path: "Cargo.lock".to_string(),
            ecosystem: "crates.io".to_string(),
            package_count: 0,
            skipped_private: 0,
            unpinned_count: 0,
            touched_in_diff: false,
            parse_error: broken.parse_error.clone(),
            previous_unavailable: None,
            unfollowed_includes: Vec::new(),
        }],
        skipped_lockfiles: Vec::new(),
        ecosystem_counts: BTreeMap::new(),
        total_packages: 0,
        queried_packages: 0,
        skipped_private_packages: 0,
        skipped_unpinned_packages: 0,
        truncated_packages: false,
        truncated_advisories: false,
        truncated_advisory_count: 0,
        failed_advisory_detail_count: 0,
        pagination_truncated: false,
        truncated_paths: false,
        truncated_lockfiles: false,
        vulnerabilities: Vec::new(),
        elapsed_ms: 4,
    };
    for locale in [Locale::ZhCn, Locale::En] {
        let (md, st) = render_zero_vuln_report(&res_parse_fail, locale);
        assert!(md.contains("⚠️"), "must warn instead of green check: {md}");
        assert!(
            !md.contains("✅"),
            "must never show green check when 0 queried: {md}"
        );
        assert!(!st.summary.contains("0 漏洞"));
        let lims = res_parse_fail.audit_limitations(locale);
        assert!(
            lims.iter()
                .any(|s| s.contains("Cargo.lock") && !s.contains('\n')),
            "audit_limitations must list parse errors on a single line: {lims:?}"
        );
    }

    // Case B: only private/unpinned packages (queried_packages == 0, no parse errors)
    let res_private_only = DependencyAuditResult {
        lockfiles: vec![LockfileAuditSummary {
            repo_name: "demo".to_string(),
            path: "requirements.txt".to_string(),
            ecosystem: "PyPI".to_string(),
            package_count: 0,
            skipped_private: 3,
            unpinned_count: 0,
            touched_in_diff: false,
            parse_error: None,
            previous_unavailable: None,
            unfollowed_includes: Vec::new(),
        }],
        skipped_lockfiles: Vec::new(),
        ecosystem_counts: BTreeMap::new(),
        total_packages: 0,
        queried_packages: 0,
        skipped_private_packages: 3,
        skipped_unpinned_packages: 0,
        truncated_packages: false,
        truncated_advisories: false,
        truncated_advisory_count: 0,
        failed_advisory_detail_count: 0,
        pagination_truncated: false,
        truncated_paths: false,
        truncated_lockfiles: false,
        vulnerabilities: Vec::new(),
        elapsed_ms: 2,
    };
    for locale in [Locale::ZhCn, Locale::En] {
        let (md, _) = render_zero_vuln_report(&res_private_only, locale);
        assert!(
            md.contains("⚠️"),
            "must warn when 0 public packages queried: {md}"
        );
        assert!(!md.contains("✅"));
    }

    // Case C: partial parse error (some packages queried, another lockfile broken)
    let res_partial = DependencyAuditResult {
        lockfiles: vec![
            LockfileAuditSummary {
                repo_name: "demo".to_string(),
                path: "Cargo.lock".to_string(),
                ecosystem: "crates.io".to_string(),
                package_count: 0,
                skipped_private: 0,
                unpinned_count: 0,
                touched_in_diff: false,
                parse_error: broken.parse_error,
                previous_unavailable: None,
                unfollowed_includes: Vec::new(),
            },
            LockfileAuditSummary {
                repo_name: "demo".to_string(),
                path: "package-lock.json".to_string(),
                ecosystem: "npm".to_string(),
                package_count: 5,
                skipped_private: 0,
                unpinned_count: 0,
                touched_in_diff: false,
                parse_error: None,
                previous_unavailable: None,
                unfollowed_includes: Vec::new(),
            },
        ],
        skipped_lockfiles: Vec::new(),
        ecosystem_counts: BTreeMap::from([("npm".to_string(), 5)]),
        total_packages: 5,
        queried_packages: 5,
        skipped_private_packages: 0,
        skipped_unpinned_packages: 0,
        truncated_packages: false,
        truncated_advisories: false,
        truncated_advisory_count: 0,
        failed_advisory_detail_count: 0,
        pagination_truncated: false,
        truncated_paths: false,
        truncated_lockfiles: false,
        vulnerabilities: Vec::new(),
        elapsed_ms: 15,
    };
    for locale in [Locale::ZhCn, Locale::En] {
        let (md, _) = render_zero_vuln_report(&res_partial, locale);
        assert!(md.contains("⚠️"), "partial parse error must warn: {md}");
        assert!(!md.contains("✅"));
    }
}

#[tokio::test]
async fn osv_round_robin_detail_sampling_prevents_noisy_package_starving_other_packages() {
    let base_url = spawn_mock_osv_handler(|path, _body| {
        if path == "/v1/querybatch" {
            // Package 0 (`aaa-noisy`) has 65 low-severity advisories;
            // Package 1 (`zzz-critical`) has 2 critical advisories.
            let noisy_vulns: Vec<Value> = (1..=65)
                .map(|i| json!({ "id": format!("GHSA-noisy-{i:04}") }))
                .collect();
            let critical_vulns = vec![
                json!({ "id": "CVE-2025-9001" }),
                json!({ "id": "CVE-2025-9002" }),
            ];
            (
                "200 OK",
                json!({
                    "results": [
                        { "vulns": noisy_vulns },
                        { "vulns": critical_vulns }
                    ]
                })
                .to_string(),
            )
        } else if let Some(vid) = path.strip_prefix("/v1/vulns/") {
            let sev = if vid.starts_with("CVE-2025-90") {
                "CRITICAL"
            } else {
                "LOW"
            };
            (
                "200 OK",
                json!({
                    "id": vid,
                    "summary": format!("Advisory {vid}"),
                    "database_specific": { "severity": sev }
                })
                .to_string(),
            )
        } else {
            ("404 Not Found", "{}".to_string())
        }
    })
    .await;

    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/aaa-noisy":{"version":"1.0.0","resolved":"https://registry.npmjs.org/aaa-noisy/-/aaa-noisy-1.0.0.tgz"},"node_modules/zzz-critical":{"version":"2.0.0","resolved":"https://registry.npmjs.org/zzz-critical/-/zzz-critical-2.0.0.tgz"}}}"#.to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    // Total unique = 67 -> 60 fetched (7 truncated), and BOTH advisories of `zzz-critical` must be included!
    assert_eq!(res.vulnerabilities.len(), 60);
    assert_eq!(res.truncated_advisory_count, 7);
    let ids: HashSet<&str> = res
        .vulnerabilities
        .iter()
        .map(|v| v.primary_id.as_str())
        .collect();
    assert!(ids.contains("CVE-2025-9001"));
    assert!(ids.contains("CVE-2025-9002"));
    // Also verify table rendering helper escapes & formats cleanly.
    let tbl_zh = render_dependency_vulnerability_table(&res, Locale::ZhCn);
    assert!(tbl_zh.contains("依赖漏洞汇总表"));
    assert!(tbl_zh.contains("CVE-2025-9001"));
    let tbl_en = render_dependency_vulnerability_table(&res, Locale::En);
    assert!(tbl_en.contains("Dependency Vulnerability Summary"));
    assert!(tbl_en.contains("CVE-2025-9002"));
}

#[tokio::test]
async fn osv_git_range_commits_excluded_from_fixed_versions() {
    let mut responses = HashMap::new();
    responses.insert(
        "/v1/querybatch".to_string(),
        json!({
            "results": [
                { "vulns": [{ "id": "GHSA-both-ranges" }] },
                { "vulns": [{ "id": "GHSA-git-only" }] }
            ]
        })
        .to_string(),
    );
    responses.insert(
        "/v1/vulns/GHSA-both-ranges".to_string(),
        json!({
            "id": "GHSA-both-ranges",
            "summary": "Mixed ECOSYSTEM and GIT ranges",
            "database_specific": { "severity": "HIGH" },
            "affected": [{
                "package": { "ecosystem": "npm", "name": "alpha" },
                "ranges": [
                    { "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "2.1.0" }] },
                    { "type": "GIT", "events": [{ "introduced": "0" }, { "fixed": "a7a8f9b0c1d2e3f4a5b6c7d8e9f01234567890ab" }] }
                ]
            }]
        })
        .to_string(),
    );
    responses.insert(
        "/v1/vulns/GHSA-git-only".to_string(),
        json!({
            "id": "GHSA-git-only",
            "summary": "GIT range only",
            "database_specific": { "severity": "MEDIUM" },
            "affected": [{
                "package": { "ecosystem": "npm", "name": "beta" },
                "ranges": [
                    { "type": "GIT", "events": [{ "introduced": "0" }, { "fixed": "deadbeef1234567890abcdef1234567890abcdef" }] }
                ]
            }]
        })
        .to_string(),
    );

    let base_url = spawn_mock_osv(responses).await;
    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/alpha":{"version":"2.0.0","resolved":"https://registry.npmjs.org/alpha/-/alpha-2.0.0.tgz"},"node_modules/beta":{"version":"1.0.0","resolved":"https://registry.npmjs.org/beta/-/beta-1.0.0.tgz"}}}"#.to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    assert_eq!(res.vulnerabilities.len(), 2);

    let alpha = res
        .vulnerabilities
        .iter()
        .find(|v| v.package == "alpha")
        .unwrap();
    assert_eq!(alpha.fixed_versions, vec!["2.1.0"]);
    assert_eq!(
        alpha.fixed_commits,
        vec!["a7a8f9b0c1d2e3f4a5b6c7d8e9f01234567890ab"]
    );

    let beta = res
        .vulnerabilities
        .iter()
        .find(|v| v.package == "beta")
        .unwrap();
    assert!(
        beta.fixed_versions.is_empty(),
        "GIT commit SHA must never pollute fixed_versions: {:?}",
        beta.fixed_versions
    );
    assert_eq!(
        beta.fixed_commits,
        vec!["deadbeef1234567890abcdef1234567890abcdef"]
    );

    let tbl_zh = render_dependency_vulnerability_table(&res, Locale::ZhCn);
    assert!(tbl_zh.contains("`2.1.0`"));
    assert!(!tbl_zh.contains("a7a8f9b0c1d2"));
    assert!(tbl_zh.contains("修复提交：`deadbeef1234`"));
    let tbl_en = render_dependency_vulnerability_table(&res, Locale::En);
    assert!(tbl_en.contains("commit: `deadbeef1234`"));
}

#[tokio::test]
async fn diff_baseline_unavailable_marks_introduced_unknown_and_discloses_limitation() {
    let mut responses = HashMap::new();
    responses.insert(
        "/v1/querybatch".to_string(),
        json!({
            "results": [
                { "vulns": [{ "id": "GHSA-added-0001" }] },
                { "vulns": [{ "id": "GHSA-unavail-0001" }] },
                { "vulns": [{ "id": "GHSA-untouched-0001" }] }
            ]
        })
        .to_string(),
    );
    for id in [
        "GHSA-added-0001",
        "GHSA-unavail-0001",
        "GHSA-untouched-0001",
    ] {
        responses.insert(
            format!("/v1/vulns/{id}"),
            json!({
                "id": id,
                "summary": format!("Advisory {id}"),
                "database_specific": { "severity": "HIGH" }
            })
            .to_string(),
        );
    }

    let base_url = spawn_mock_osv(responses).await;
    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![
            CollectedLockfile {
                path: "added/package-lock.json".to_string(),
                content: r#"{"lockfileVersion":3,"packages":{"":{"name":"a"},"node_modules/pkg-added":{"version":"1.0.0","resolved":"https://registry.npmjs.org/pkg-added/-/pkg-added-1.0.0.tgz"}}}"#.to_string(),
                touched_in_diff: true,
                previous_content: Some(String::new()),
                previous_unavailable: None,
            },
            CollectedLockfile {
                path: "huge/package-lock.json".to_string(),
                content: r#"{"lockfileVersion":3,"packages":{"":{"name":"h"},"node_modules/pkg-unavail":{"version":"1.0.0","resolved":"https://registry.npmjs.org/pkg-unavail/-/pkg-unavail-1.0.0.tgz"}}}"#.to_string(),
                touched_in_diff: true,
                previous_content: None,
                previous_unavailable: Some("size_limit".to_string()),
            },
            CollectedLockfile {
                path: "clean/package-lock.json".to_string(),
                content: r#"{"lockfileVersion":3,"packages":{"":{"name":"c"},"node_modules/pkg-untouched":{"version":"1.0.0","resolved":"https://registry.npmjs.org/pkg-untouched/-/pkg-untouched-1.0.0.tgz"}}}"#.to_string(),
                touched_in_diff: false,
                previous_content: None,
                previous_unavailable: None,
            },
        ],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    assert_eq!(res.vulnerabilities.len(), 3);
    // Order: Some(true) first, None (baseline unavailable) second, Some(false) last.
    assert_eq!(res.vulnerabilities[0].package, "pkg-added");
    assert_eq!(res.vulnerabilities[0].introduced_in_change, Some(true));
    assert_eq!(res.vulnerabilities[1].package, "pkg-unavail");
    assert_eq!(res.vulnerabilities[1].introduced_in_change, None);
    assert_eq!(res.vulnerabilities[2].package, "pkg-untouched");
    assert_eq!(res.vulnerabilities[2].introduced_in_change, Some(false));

    let lims_zh = res.audit_limitations(Locale::ZhCn);
    assert!(
        lims_zh
            .iter()
            .any(|s| s.contains("huge/package-lock.json") && s.contains("size_limit")),
        "ZhCn limitations must disclose baseline unavailability: {lims_zh:?}"
    );
    let lims_en = res.audit_limitations(Locale::En);
    assert!(
        lims_en
            .iter()
            .any(|s| s.contains("huge/package-lock.json") && s.contains("size_limit")),
        "En limitations must disclose baseline unavailability: {lims_en:?}"
    );
    assert!(
        !lims_en
            .iter()
            .any(|s| s.contains("added/package-lock.json")),
        "newly added empty baseline must not be flagged as unavailable: {lims_en:?}"
    );

    let tbl_zh = render_dependency_vulnerability_table(&res, Locale::ZhCn);
    assert!(tbl_zh.contains("| 无法比对 |"));
    let tbl_en = render_dependency_vulnerability_table(&res, Locale::En);
    assert!(tbl_en.contains("| Unknown |"));
}

#[test]
fn cvss_v4_v2_ecosystem_and_unknown_severity_scoring() {
    // Verify lookup table is strictly sorted for binary search.
    assert_eq!(CVSS_V4_LOOKUP.len(), 270);
    assert!(CVSS_V4_LOOKUP.windows(2).all(|w| w[0].0 < w[1].0));

    // Official FIRST.org CVSS v4.0 test vectors.
    let v4_cases: &[(&str, f64, &str)] = &[
        (
            "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:H/SI:H/SA:H",
            10.0,
            "critical",
        ),
        (
            "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N",
            9.3,
            "critical",
        ),
        (
            "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:A/VC:N/VI:N/VA:N/SC:L/SI:L/SA:N",
            5.1,
            "medium",
        ),
        (
            "CVSS:4.0/AV:L/AC:H/AT:P/PR:L/UI:P/VC:H/VI:L/VA:N/SC:N/SI:N/SA:N",
            4.3,
            "medium",
        ),
        (
            "CVSS:4.0/AV:N/AC:L/AT:N/PR:L/UI:N/VC:H/VI:N/VA:N/SC:N/SI:N/SA:N",
            7.1,
            "high",
        ),
        (
            "CVSS:4.0/AV:P/AC:H/AT:P/PR:H/UI:A/VC:L/VI:N/VA:N/SC:N/SI:N/SA:N",
            1.0,
            "low",
        ),
        (
            "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:N/VI:N/VA:N/SC:N/SI:N/SA:N",
            0.0,
            "low",
        ),
        (
            "CVSS:4.0/AV:A/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N/E:P",
            7.4,
            "high",
        ),
        (
            "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:H/SI:H/SA:H/MSI:S",
            10.0,
            "critical",
        ),
    ];
    for &(vec_str, expected_score, expected_sev) in v4_cases {
        let score = parse_cvss_v4_score(vec_str)
            .unwrap_or_else(|| panic!("failed to score CVSS v4 vector: {vec_str}"));
        assert!(
            (score - expected_score).abs() < 1e-6,
            "CVSS v4 mismatch for {vec_str}: got {score}, expected {expected_score}"
        );
        assert_eq!(score_to_severity(score), expected_sev);
    }

    // CVSS v2.0 vectors.
    assert_eq!(
        parse_cvss_v2_base_score("AV:N/AC:L/Au:N/C:C/I:C/A:C"),
        Some(10.0)
    );
    assert_eq!(
        parse_cvss_v2_base_score("AV:N/AC:M/Au:N/C:P/I:P/A:N"),
        Some(5.8)
    );
    assert_eq!(
        parse_cvss_v2_base_score("(AV:L/AC:H/Au:M/C:P/I:N/A:N)"),
        Some(0.8)
    );

    // Full `extract_vuln_severity` coverage: CVSS_V4, ECOSYSTEM, affected.ecosystem_specific, and unknown fallback.
    let v4_vuln: OsvVulnDetail = serde_json::from_value(json!({
        "id": "CVE-2025-0001",
        "severity": [{
            "type": "CVSS_V4",
            "score": "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N"
        }]
    }))
    .unwrap();
    assert_eq!(extract_vuln_severity(&v4_vuln), "critical");

    let eco_vuln: OsvVulnDetail = serde_json::from_value(json!({
        "id": "OSV-2025-0002",
        "severity": [{ "type": "ECOSYSTEM", "score": "IMPORTANT" }]
    }))
    .unwrap();
    assert_eq!(extract_vuln_severity(&eco_vuln), "high");

    let aff_eco_vuln: OsvVulnDetail = serde_json::from_value(json!({
        "id": "RUSTSEC-2025-0003",
        "affected": [{
            "ecosystem_specific": { "severity": "MODERATE" }
        }]
    }))
    .unwrap();
    assert_eq!(extract_vuln_severity(&aff_eco_vuln), "medium");

    let unknown_vuln: OsvVulnDetail = serde_json::from_value(json!({
        "id": "OSV-2025-0004"
    }))
    .unwrap();
    assert_eq!(extract_vuln_severity(&unknown_vuln), "unknown");
    assert!(severity_rank("unknown") < severity_rank("low"));
}

#[tokio::test]
async fn osv_id_whitelist_blocks_url_injection_chars() {
    let seen_paths = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_paths_bg = Arc::clone(&seen_paths);
    let base_url = spawn_mock_osv_handler(move |path, _body| {
        seen_paths_bg.lock().unwrap().push(path.to_string());
        if path == "/v1/querybatch" {
            (
                "200 OK",
                json!({
                    "results": [{
                        "vulns": [
                            { "id": "GHSA-1234?foo=1" },
                            { "id": "GHSA-1234#frag" },
                            { "id": "GHSA%2fadmin" },
                            { "id": "GHSA\\evil" },
                            { "id": ".hidden" },
                            { "id": "GHSA-safe-0001" }
                        ]
                    }]
                })
                .to_string(),
            )
        } else if path == "/v1/vulns/GHSA-safe-0001" {
            (
                "200 OK",
                json!({
                    "id": "GHSA-safe-0001",
                    "summary": "Safe advisory",
                    "database_specific": { "severity": "HIGH" }
                })
                .to_string(),
            )
        } else {
            ("404 Not Found", "{}".to_string())
        }
    })
    .await;

    let bundle = RepoLockfileBundle {
        repo_id: "r1".to_string(),
        repo_name: "demo".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#.to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let res = run_dependency_audit_with_base(vec![bundle], "1.4.0", &base_url, &cancel)
        .await
        .unwrap();
    assert_eq!(res.vulnerabilities.len(), 1);
    assert_eq!(res.vulnerabilities[0].primary_id, "GHSA-safe-0001");
    let requested = seen_paths.lock().unwrap().clone();
    assert_eq!(
        requested,
        vec!["/v1/querybatch", "/v1/vulns/GHSA-safe-0001"]
    );
}

#[test]
fn package_lock_v1_skips_missing_resolved_unless_bundled() {
    let raw = r#"{
        "name": "legacy-app",
        "lockfileVersion": 1,
        "dependencies": {
            "lodash": {
                "version": "4.17.20",
                "resolved": "https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"
            },
            "corp-local-pkg": {
                "version": "1.2.3"
            },
            "corp-private-reg": {
                "version": "2.0.0",
                "resolved": "https://npm.corp.internal/corp-private-reg/-/corp-private-reg-2.0.0.tgz"
            },
            "bundled-helper": {
                "version": "0.5.0",
                "bundled": true,
                "dev": true
            },
            "inbundle-helper": {
                "version": "0.6.0",
                "inBundle": true
            }
        }
    }"#;
    let res = parse_lockfile("package-lock.json", raw);
    assert!(res.parse_error.is_none());
    assert_eq!(res.skipped_private, 2);
    let names: HashMap<&str, (&str, bool)> = res
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), (d.version.as_str(), d.dev)))
        .collect();
    assert_eq!(names.len(), 3);
    assert_eq!(names.get("lodash"), Some(&("4.17.20", false)));
    assert_eq!(names.get("bundled-helper"), Some(&("0.5.0", true)));
    assert_eq!(names.get("inbundle-helper"), Some(&("0.6.0", false)));
    assert!(!names.contains_key("corp-local-pkg"));
    assert!(!names.contains_key("corp-private-reg"));
}

#[test]
fn pnpm_v9_classifies_dev_deps_from_importers_and_snapshots_and_counts_custom_registries() {
    let raw = r#"lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      lodash:
        specifier: ^4.17.21
        version: 4.17.21
      shared-util:
        specifier: ^1.0.0
        version: 1.0.0
      aliased-axios:
        specifier: npm:axios@^1.6.0
        version: axios@1.6.0
    optionalDependencies:
      fsevents:
        specifier: ^2.3.3
        version: 2.3.3
    devDependencies:
      vitest:
        specifier: ^1.6.0
        version: 1.6.0(@types/node@20.0.0)

packages:

  lodash@4.17.21:
    resolution: {integrity: sha512-a}
  shared-util@1.0.0:
    resolution: {integrity: sha512-b}
  axios@1.6.0:
    resolution: {integrity: sha512-c}
  fsevents@2.3.3:
    resolution: {integrity: sha512-d}
  vitest@1.6.0:
    resolution: {integrity: sha512-e}
  vite@5.2.0:
    resolution: {integrity: sha512-f}
  'custom.registry.internal/secret-lib/1.0.0':
    resolution: {integrity: sha512-g}

snapshots:

  lodash@4.17.21: {}
  shared-util@1.0.0: {}
  axios@1.6.0: {}
  fsevents@2.3.3: {}
  vitest@1.6.0(@types/node@20.0.0):
    dependencies:
      vite: 5.2.0(@types/node@20.0.0)
      shared-util: 1.0.0
  vite@5.2.0(@types/node@20.0.0):
    dependencies:
      vitest: 1.6.0(@types/node@20.0.0)
"#;
    let res = parse_lockfile("pnpm-lock.yaml", raw);
    assert_eq!(res.skipped_private, 1);
    let dev_map: HashMap<&str, bool> = res
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), d.dev))
        .collect();
    assert_eq!(dev_map.get("lodash"), Some(&false));
    assert_eq!(dev_map.get("shared-util"), Some(&false));
    assert_eq!(dev_map.get("axios"), Some(&false));
    assert_eq!(dev_map.get("fsevents"), Some(&false));
    assert_eq!(dev_map.get("vitest"), Some(&true));
    assert_eq!(dev_map.get("vite"), Some(&true));
    assert_eq!(dev_map.len(), 6);
}

#[test]
fn requirements_txt_records_unfollowed_includes_and_separates_truncation_limitations() {
    let raw = r#"
-r base.txt
--requirement=extra.txt
-c constraints.txt
--constraint "prod-c.txt"
requests==2.32.3
"#;
    let parsed = parse_lockfile("requirements.txt", raw);
    assert_eq!(parsed.dependencies.len(), 1);
    assert_eq!(
        parsed.unfollowed_includes,
        vec!["base.txt", "extra.txt", "constraints.txt", "prod-c.txt"]
    );

    let res_paths_only = DependencyAuditResult {
        lockfiles: vec![LockfileAuditSummary {
            repo_name: "demo".to_string(),
            path: "requirements.txt".to_string(),
            ecosystem: "PyPI".to_string(),
            package_count: 1,
            skipped_private: 0,
            unpinned_count: 0,
            touched_in_diff: false,
            parse_error: None,
            previous_unavailable: None,
            unfollowed_includes: parsed.unfollowed_includes,
        }],
        skipped_lockfiles: Vec::new(),
        ecosystem_counts: BTreeMap::from([("PyPI".to_string(), 1)]),
        total_packages: 1,
        queried_packages: 1,
        skipped_private_packages: 0,
        skipped_unpinned_packages: 0,
        truncated_packages: false,
        truncated_advisories: false,
        truncated_advisory_count: 0,
        failed_advisory_detail_count: 0,
        pagination_truncated: false,
        truncated_paths: true,
        truncated_lockfiles: false,
        vulnerabilities: Vec::new(),
        elapsed_ms: 5,
    };
    let lims_zh = res_paths_only.audit_limitations(Locale::ZhCn);
    assert!(
        lims_zh.iter().any(|s| s.contains("文件遍历达到扫描上限")),
        "paths_truncated must report traversal limit: {lims_zh:?}"
    );
    assert!(
        !lims_zh
            .iter()
            .any(|s| s.contains("单仓库锁文件数量达到扫描上限")),
        "paths_truncated must NOT falsely claim lockfile cap: {lims_zh:?}"
    );
    assert!(
        lims_zh
            .iter()
            .any(|s| s.contains("base.txt") && s.contains("constraints.txt")),
        "unfollowed -r/-c includes must be disclosed: {lims_zh:?}"
    );
    let lims_en = res_paths_only.audit_limitations(Locale::En);
    assert!(lims_en.iter().any(|s| s.contains("file traversal reached")));
    assert!(
        !lims_en
            .iter()
            .any(|s| s.contains("lockfile scan limit reached"))
    );
    assert!(
        lims_en
            .iter()
            .any(|s| s.contains("Unfollowed include directives"))
    );

    let (md_zh, _) = render_zero_vuln_report(&res_paths_only, Locale::ZhCn);
    assert!(md_zh.contains("含未展开引用"));
    let (md_en, _) = render_zero_vuln_report(&res_paths_only, Locale::En);
    assert!(md_en.contains("unfollowed includes"));
}

#[tokio::test]
async fn requirements_txt_filters_wildcards_and_tracks_unpinned_limitations() {
    let raw = r#"
django==4.2.*
flask>=3.0,<4.0
pydantic~=2.5.0
urllib3!=1.26.0
pytest
requests[security]==2.32.3 ; python_version >= "3.10"
packaging>=23.0, ==24.1
"#;
    let parsed = parse_lockfile("requirements.txt", raw);
    let pairs: HashSet<(&str, &str)> = parsed
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), d.version.as_str()))
        .collect();
    assert_eq!(
        pairs,
        HashSet::from([("requests", "2.32.3"), ("packaging", "24.1")]),
        "wildcard ==4.2.* and range/bare specs must not be emitted as exact versions"
    );
    assert_eq!(parsed.unpinned_count, 5);
    assert_eq!(parsed.skipped_private, 0);

    // End-to-end zero-queried path when all entries in requirements.txt are wildcards/ranges:
    // must NOT call OSV, must warn, and must report unpinned count in limitations & report.
    let bundle = RepoLockfileBundle {
        repo_id: "r-unpinned".to_string(),
        repo_name: "pyapp".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "requirements.txt".to_string(),
            content: "django==4.2.*\nflask>=3.0\n".to_string(),
            touched_in_diff: false,
            previous_content: None,
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let audit =
        run_dependency_audit_with_base(vec![bundle], "1.4.0", "http://127.0.0.1:1", &cancel)
            .await
            .expect("all-unpinned requirements.txt should short-circuit without calling OSV");
    assert_eq!(audit.queried_packages, 0);
    assert_eq!(audit.skipped_unpinned_packages, 2);
    assert_eq!(audit.lockfiles[0].unpinned_count, 2);

    let lims_zh = audit.audit_limitations(Locale::ZhCn);
    assert!(
        lims_zh
            .iter()
            .any(|s| s.contains("未精确锁定依赖") && s.contains("2 条")),
        "zh limitations must disclose unpinned count: {lims_zh:?}"
    );
    let lims_en = audit.audit_limitations(Locale::En);
    assert!(
        lims_en
            .iter()
            .any(|s| s.contains("Unpinned dependencies") && s.contains("2 ")),
        "en limitations must disclose unpinned count: {lims_en:?}"
    );
    let (md_zh, _) = render_zero_vuln_report(&audit, Locale::ZhCn);
    assert!(md_zh.contains("⚠️") && md_zh.contains("跳过未精确锁定约束 2 条"));
    let (md_en, _) = render_zero_vuln_report(&audit, Locale::En);
    assert!(md_en.contains("⚠️") && md_en.contains("2 unpinned specifier(s) skipped"));
}

#[test]
fn merge_advisories_prefers_primary_id_source_and_takes_max_severity() {
    let entry = PackageScanEntry {
        ecosystem: "npm".to_string(),
        name: "demo-pkg".to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        introduced_in_change: Some(true),
        lockfiles: BTreeSet::from(["repo:package-lock.json".to_string()]),
    };

    // Pass GHSA before CVE in raw_ids: CVE must still win for primary_id, summary, and advisory_url,
    // while falling back to GHSA's details when CVE omits `details`.
    let ghsa_detail: OsvVulnDetail = serde_json::from_value(json!({
        "id": "GHSA-aaaa-bbbb-cccc",
        "aliases": ["CVE-2025-9999"],
        "summary": "Secondary GHSA summary",
        "details": "Detailed GHSA writeup",
        "severity": [{
            "type": "CVSS_V3",
            "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"
        }],
        "database_specific": {"severity": "MODERATE"},
        "references": [{
            "type": "ADVISORY",
            "url": "https://github.com/advisories/GHSA-aaaa-bbbb-cccc"
        }]
    }))
    .unwrap();
    let cve_detail: OsvVulnDetail = serde_json::from_value(json!({
        "id": "CVE-2025-9999",
        "aliases": ["GHSA-aaaa-bbbb-cccc"],
        "summary": "Primary CVE summary",
        "database_specific": {"severity": "LOW"},
        "references": [{
            "type": "ADVISORY",
            "url": "https://nvd.nist.gov/vuln/detail/CVE-2025-9999"
        }]
    }))
    .unwrap();

    // Qualitative MODERATE must not suppress a higher CVSS 9.8 (critical) vector on the same record.
    assert_eq!(extract_vuln_severity(&ghsa_detail), "critical");

    let mut details = HashMap::new();
    details.insert("GHSA-aaaa-bbbb-cccc".to_string(), ghsa_detail);
    details.insert("CVE-2025-9999".to_string(), cve_detail);

    let merged = merge_package_advisories(
        &entry,
        &[
            "GHSA-aaaa-bbbb-cccc".to_string(),
            "CVE-2025-9999".to_string(),
        ],
        &details,
    );
    assert_eq!(merged.len(), 1);
    let v = &merged[0];
    assert_eq!(v.primary_id, "CVE-2025-9999");
    assert_eq!(v.summary, "Primary CVE summary");
    assert_eq!(v.details.as_deref(), Some("Detailed GHSA writeup"));
    assert_eq!(
        v.advisory_url.as_deref(),
        Some("https://nvd.nist.gov/vuln/detail/CVE-2025-9999")
    );
    assert_eq!(v.severity, "critical");
}

#[test]
fn yarn_lock_ignores_nested_subdependency_named_version_or_resolved() {
    let yarn_v1 = r#"
# yarn lockfile v1

"my-pkg@^1.2.0":
  version "1.2.3"
  resolved "https://registry.yarnpkg.com/my-pkg/-/my-pkg-1.2.3.tgz#abc"
  dependencies:
    version "^0.1.0"
    resolved "^0.2.0"
    resolution "^0.3.0"
"#;
    let parsed_v1 = parse_lockfile("yarn.lock", yarn_v1);
    assert_eq!(parsed_v1.skipped_private, 0);
    assert_eq!(parsed_v1.dependencies.len(), 1);
    assert_eq!(parsed_v1.dependencies[0].name, "my-pkg");
    assert_eq!(parsed_v1.dependencies[0].version, "1.2.3");

    let yarn_berry = r#"
__metadata:
  version: 8

"berry-pkg@npm:^2.0.0":
  version: 2.4.1
  resolution: "berry-pkg@npm:2.4.1"
  dependencies:
    version: "npm:^0.9.0"
    resolved: "npm:^0.8.0"
    resolution: "workspace:*"
"#;
    let parsed_berry = parse_lockfile("yarn.lock", yarn_berry);
    assert_eq!(parsed_berry.skipped_private, 0);
    assert_eq!(parsed_berry.dependencies.len(), 1);
    assert_eq!(parsed_berry.dependencies[0].name, "berry-pkg");
    assert_eq!(parsed_berry.dependencies[0].version, "2.4.1");
}

#[test]
fn requirements_txt_handles_tab_inline_options_and_eof_continuation() {
    let content = concat!(
        "requests==2.31.0\t--hash=sha256:abcdef123456\n",
        "flask==3.0.2 ; python_version >= \"3.9\" \t --hash=sha256:9999\n",
        "urllib3==2.2.1 \\",
    );
    let parsed = parse_lockfile("requirements.txt", content);
    let mut deps: Vec<(String, String)> = parsed
        .dependencies
        .into_iter()
        .map(|d| (d.name, d.version))
        .collect();
    deps.sort();
    assert_eq!(
        deps,
        vec![
            ("flask".to_string(), "3.0.2".to_string()),
            ("requests".to_string(), "2.31.0".to_string()),
            ("urllib3".to_string(), "2.2.1".to_string()),
        ]
    );
    assert_eq!(parsed.unpinned_count, 0);
}

#[test]
fn osv_filters_affected_severity_normalizes_pypi_cargo_and_sorts_fixed_versions_numerically() {
    let npm_entry = PackageScanEntry {
        ecosystem: "npm".to_string(),
        name: "target-pkg".to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        introduced_in_change: Some(true),
        lockfiles: BTreeSet::from(["repo:package-lock.json".to_string()]),
    };
    let multi_pkg_detail: OsvVulnDetail = serde_json::from_value(json!({
        "id": "GHSA-multi-0001-0002",
        "summary": "Multi-package advisory",
        "affected": [
            {
                "package": { "ecosystem": "npm", "name": "other-pkg" },
                "database_specific": { "severity": "CRITICAL" },
                "ranges": [{ "type": "SEMVER", "events": [{ "fixed": "99.0.0" }] }]
            },
            {
                "package": { "ecosystem": "npm", "name": "target-pkg" },
                "database_specific": { "severity": "LOW" },
                "ranges": [{
                    "type": "SEMVER",
                    "events": [
                        { "fixed": "10.0.0" },
                        { "fixed": "2.0.0" },
                        { "fixed": "1.10.0" },
                        { "fixed": "1.2.0" },
                        { "fixed": "2.0.0-rc.1" }
                    ]
                }]
            }
        ]
    }))
    .unwrap();
    let mut details = HashMap::new();
    details.insert("GHSA-multi-0001-0002".to_string(), multi_pkg_detail);

    let merged_npm =
        merge_package_advisories(&npm_entry, &["GHSA-multi-0001-0002".to_string()], &details);
    assert_eq!(merged_npm.len(), 1);
    assert_eq!(merged_npm[0].severity, "low");
    assert_eq!(
        merged_npm[0].fixed_versions,
        vec!["1.2.0", "1.10.0", "2.0.0-rc.1", "2.0.0", "10.0.0"]
    );

    // PEP 503 consecutive separator collapsing (`foo__bar` == `Foo._-Bar`)
    let pypi_entry = PackageScanEntry {
        ecosystem: "PyPI".to_string(),
        name: "foo__bar".to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        introduced_in_change: Some(false),
        lockfiles: BTreeSet::from(["repo:requirements.txt".to_string()]),
    };
    let pypi_detail: OsvVulnDetail = serde_json::from_value(json!({
        "id": "PYSEC-2025-1",
        "summary": "PyPI PEP 503 test",
        "affected": [{
            "package": { "ecosystem": "PyPI", "name": "Foo._-Bar" },
            "ecosystem_specific": { "severity": "HIGH" },
            "ranges": [{ "type": "ECOSYSTEM", "events": [{ "fixed": "1.2.0" }] }]
        }]
    }))
    .unwrap();
    details.insert("PYSEC-2025-1".to_string(), pypi_detail);
    let merged_pypi =
        merge_package_advisories(&pypi_entry, &["PYSEC-2025-1".to_string()], &details);
    assert_eq!(merged_pypi.len(), 1);
    assert_eq!(merged_pypi[0].severity, "high");
    assert_eq!(merged_pypi[0].fixed_versions, vec!["1.2.0"]);

    // Cargo crates.io `-` vs `_` equivalence (`my_crate` == `my-crate`)
    let cargo_entry = PackageScanEntry {
        ecosystem: "crates.io".to_string(),
        name: "my_crate".to_string(),
        version: "0.5.0".to_string(),
        dev: false,
        introduced_in_change: Some(false),
        lockfiles: BTreeSet::from(["repo:Cargo.lock".to_string()]),
    };
    let cargo_detail: OsvVulnDetail = serde_json::from_value(json!({
        "id": "RUSTSEC-2025-0001",
        "summary": "Cargo hyphen/underscore test",
        "affected": [{
            "package": { "ecosystem": "crates.io", "name": "my-crate" },
            "database_specific": { "severity": "MODERATE" },
            "ranges": [{ "type": "SEMVER", "events": [{ "fixed": "0.5.1" }] }]
        }]
    }))
    .unwrap();
    details.insert("RUSTSEC-2025-0001".to_string(), cargo_detail);
    let merged_cargo =
        merge_package_advisories(&cargo_entry, &["RUSTSEC-2025-0001".to_string()], &details);
    assert_eq!(merged_cargo.len(), 1);
    assert_eq!(merged_cargo[0].severity, "medium");
    assert_eq!(merged_cargo[0].fixed_versions, vec!["0.5.1"]);
}

#[tokio::test]
async fn osv_retries_transient_429_and_503_on_batch_and_detail() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let detail_calls = Arc::new(AtomicUsize::new(0));
    let batch_calls_bg = Arc::clone(&batch_calls);
    let detail_calls_bg = Arc::clone(&detail_calls);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let bc = Arc::clone(&batch_calls_bg);
            let dc = Arc::clone(&detail_calls_bg);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let resp = if first_line.contains("/v1/querybatch") {
                    if bc.fetch_add(1, Ordering::SeqCst) == 0 {
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        let body = json!({
                            "results": [{ "vulns": [{ "id": "GHSA-retry-0001-0002" }] }]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                } else if first_line.contains("/v1/vulns/GHSA-retry-0001-0002") {
                    if dc.fetch_add(1, Ordering::SeqCst) == 0 {
                        "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        let body = json!({
                            "id": "GHSA-retry-0001-0002",
                            "aliases": ["CVE-2025-4290"],
                            "summary": "Recovered after retry",
                            "database_specific": { "severity": "HIGH" },
                            "affected": [{
                                "package": { "ecosystem": "npm", "name": "lodash" },
                                "ranges": [{ "type": "SEMVER", "events": [{ "fixed": "4.17.21" }] }]
                            }]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let bundle = RepoLockfileBundle {
        repo_id: "r-retry".to_string(),
        repo_name: "app".to_string(),
        lockfiles: vec![CollectedLockfile {
            path: "package-lock.json".to_string(),
            content: json!({
                "lockfileVersion": 3,
                "packages": {
                    "": { "name": "app" },
                    "node_modules/lodash": {
                        "version": "4.17.20",
                        "resolved": "https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"
                    }
                }
            })
            .to_string(),
            touched_in_diff: true,
            previous_content: Some(String::new()),
            previous_unavailable: None,
        }],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };
    let cancel = CancellationToken::new();
    let audit =
        run_dependency_audit_with_base(vec![bundle], "1.4.0", &format!("http://{addr}"), &cancel)
            .await
            .expect("transient 429 and 503 should recover after retry");
    assert_eq!(batch_calls.load(Ordering::SeqCst), 2);
    assert_eq!(detail_calls.load(Ordering::SeqCst), 2);
    assert_eq!(audit.failed_advisory_detail_count, 0);
    assert_eq!(audit.vulnerabilities.len(), 1);
    assert_eq!(audit.vulnerabilities[0].primary_id, "CVE-2025-4290");
    assert_eq!(audit.vulnerabilities[0].fixed_versions, vec!["4.17.21"]);

    server.abort();
}

#[test]
fn package_lock_v1_unwraps_npm_alias_dependencies() {
    let raw = json!({
        "name": "legacy-app",
        "lockfileVersion": 1,
        "dependencies": {
            "my-lodash": {
                "version": "npm:lodash@4.17.20",
                "resolved": "https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"
            },
            "my-scoped": {
                "version": "npm:@babel/core@7.24.0",
                "resolved": "https://registry.npmjs.org/@babel/core/-/core-7.24.0.tgz",
                "dev": true
            },
            "private-alias": {
                "version": "npm:corp-secret@1.0.0",
                "resolved": "https://npm.corp.internal/corp-secret/-/corp-secret-1.0.0.tgz"
            },
            "malformed-alias": {
                "version": "npm:@scope/missing-version",
                "resolved": "https://registry.npmjs.org/@scope/missing-version/-/x.tgz"
            }
        }
    })
    .to_string();

    let parsed = parse_lockfile("package-lock.json", &raw);
    assert_eq!(parsed.parse_error, None);
    assert_eq!(parsed.skipped_private, 1);
    let pairs: HashSet<(&str, &str, bool)> = parsed
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), d.version.as_str(), d.dev))
        .collect();
    assert_eq!(
        pairs,
        HashSet::from([
            ("lodash", "4.17.20", false),
            ("@babel/core", "7.24.0", true)
        ])
    );
}

#[tokio::test]
async fn osv_deduplicates_and_matches_baseline_with_pypi_and_cargo_name_normalization() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let queried_count = Arc::new(AtomicUsize::new(0));
    let qc_server = Arc::clone(&queried_count);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let qc = Arc::clone(&qc_server);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32768];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let resp = if first_line.starts_with("POST /v1/querybatch ") {
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                    let body_val: Value = serde_json::from_str(body_str).unwrap_or(json!({}));
                    let queries = body_val["queries"].as_array().cloned().unwrap_or_default();
                    qc.fetch_add(queries.len(), Ordering::SeqCst);
                    let results: Vec<Value> = queries
                        .iter()
                        .map(|q| {
                            let eco = q["package"]["ecosystem"].as_str().unwrap_or("");
                            if eco == "PyPI" {
                                json!({ "vulns": [{ "id": "PYSEC-2025-1001" }] })
                            } else if eco == "crates.io" {
                                json!({ "vulns": [{ "id": "RUSTSEC-2025-2002" }] })
                            } else {
                                json!({})
                            }
                        })
                        .collect();
                    let out = json!({ "results": results }).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                } else if first_line.contains("/v1/vulns/PYSEC-2025-1001") {
                    let out = json!({
                        "id": "PYSEC-2025-1001",
                        "summary": "PyPI vuln",
                        "database_specific": { "severity": "HIGH" },
                        "affected": [{
                            "package": { "ecosystem": "PyPI", "name": "typing-extensions" },
                            "ranges": [{ "type": "ECOSYSTEM", "events": [{ "fixed": "4.10.0" }] }]
                        }]
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                } else if first_line.contains("/v1/vulns/RUSTSEC-2025-2002") {
                    let out = json!({
                        "id": "RUSTSEC-2025-2002",
                        "summary": "Cargo vuln",
                        "database_specific": { "severity": "MODERATE" },
                        "affected": [{
                            "package": { "ecosystem": "crates.io", "name": "serde_json" },
                            "ranges": [{ "type": "SEMVER", "events": [{ "fixed": "1.0.120" }] }]
                        }]
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    // Two PyPI lockfiles spelling `typing_extensions` / `Typing..Extensions` differently (while baseline
    // already had `typing-extensions`), plus two Cargo.lock files spelling `serde_json` / `serde-json`.
    let bundle = RepoLockfileBundle {
        repo_id: "r-norm".to_string(),
        repo_name: "polyglot".to_string(),
        lockfiles: vec![
            CollectedLockfile {
                path: "requirements.txt".to_string(),
                content: "Typing__Extensions==4.9.0\n".to_string(),
                touched_in_diff: true,
                previous_content: Some("typing-extensions==4.9.0\n".to_string()),
                previous_unavailable: None,
            },
            CollectedLockfile {
                path: "service/requirements.txt".to_string(),
                content: "typing.extensions==4.9.0\n".to_string(),
                touched_in_diff: false,
                previous_content: None,
                previous_unavailable: None,
            },
            CollectedLockfile {
                path: "Cargo.lock".to_string(),
                content: r#"
version = 3
[[package]]
name = "serde_json"
version = "1.0.100"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#
                .to_string(),
                touched_in_diff: true,
                previous_content: Some(
                    r#"
version = 3
[[package]]
name = "serde-json"
version = "1.0.100"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#
                    .to_string(),
                ),
                previous_unavailable: None,
            },
            CollectedLockfile {
                path: "tools/Cargo.lock".to_string(),
                content: r#"
version = 3
[[package]]
name = "serde-json"
version = "1.0.100"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#
                .to_string(),
                touched_in_diff: false,
                previous_content: None,
                previous_unavailable: None,
            },
        ],
        skipped: Vec::new(),
        paths_truncated: false,
        lockfile_cap_truncated: false,
    };

    let cancel = CancellationToken::new();
    let audit =
        run_dependency_audit_with_base(vec![bundle], "1.4.0", &format!("http://{addr}"), &cancel)
            .await
            .expect("audit should succeed");

    // 4 lockfile entries across 2 ecosystems must deduplicate to exactly 2 OSV queries & 2 vulns.
    assert_eq!(audit.total_packages, 2);
    assert_eq!(audit.queried_packages, 2);
    assert_eq!(queried_count.load(Ordering::SeqCst), 2);
    assert_eq!(audit.vulnerabilities.len(), 2);

    let pypi = audit
        .vulnerabilities
        .iter()
        .find(|v| v.ecosystem == "PyPI")
        .expect("PyPI vuln");
    assert_eq!(
        pypi.introduced_in_change,
        Some(false),
        "case/separator-only rename in requirements.txt must not be marked introduced"
    );
    assert_eq!(
        pypi.lockfiles,
        vec![
            "polyglot:requirements.txt".to_string(),
            "polyglot:service/requirements.txt".to_string()
        ]
    );

    let cargo = audit
        .vulnerabilities
        .iter()
        .find(|v| v.ecosystem == "crates.io")
        .expect("Cargo vuln");
    assert_eq!(
        cargo.introduced_in_change,
        Some(false),
        "hyphen/underscore-only difference in Cargo.lock must not be marked introduced"
    );
    assert_eq!(
        cargo.lockfiles,
        vec![
            "polyglot:Cargo.lock".to_string(),
            "polyglot:tools/Cargo.lock".to_string()
        ]
    );

    server.abort();
}
