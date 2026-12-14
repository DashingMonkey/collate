use super::{
    DependencyAuditResult, DependencyVulnerability, LockfileAuditSummary, MAX_DETAILS_CHARS,
    MAX_QUERY_PACKAGES, MAX_SUMMARY_CHARS, OSV_BATCH_SIZE, OSV_DEFAULT_BASE_URL,
    OSV_DETAIL_CONCURRENCY, OSV_MAX_BATCH_PAGES, OSV_MAX_VULN_DETAILS, RepoLockfileBundle,
    cvss::{
        normalize_severity_label, parse_severity_entry_parts, severity_rank, update_best_severity,
    },
    lockfile_ecosystem,
    parsers::{is_valid_version, parse_lockfile},
};
use crate::i18n::collate_error;
use collate_core::error::AppError;
use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Deserialize)]
struct OsvBatchResponse {
    #[serde(default)]
    results: Vec<OsvBatchResult>,
}

#[derive(Deserialize)]
struct OsvBatchResult {
    #[serde(default)]
    vulns: Vec<OsvBatchVulnRef>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct OsvBatchVulnRef {
    id: String,
}

#[derive(Deserialize)]
pub(super) struct OsvVulnDetail {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    details: Option<String>,
    #[serde(default)]
    severity: Vec<OsvSeverityEntry>,
    #[serde(default)]
    database_specific: Option<Value>,
    #[serde(default)]
    ecosystem_specific: Option<Value>,
    #[serde(default)]
    affected: Vec<OsvAffected>,
    #[serde(default)]
    references: Vec<OsvReference>,
}

#[derive(Deserialize)]
pub(super) struct OsvSeverityEntry {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    score: String,
}

#[derive(Deserialize)]
pub(super) struct OsvAffected {
    #[serde(default)]
    package: Option<OsvPackage>,
    #[serde(default)]
    ranges: Vec<OsvRange>,
    #[serde(default)]
    severity: Vec<OsvSeverityEntry>,
    #[serde(default)]
    database_specific: Option<Value>,
    #[serde(default)]
    ecosystem_specific: Option<Value>,
}

#[derive(Deserialize)]
pub(super) struct OsvPackage {
    #[serde(default)]
    ecosystem: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
pub(super) struct OsvRange {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    events: Vec<OsvEvent>,
}

#[derive(Deserialize)]
pub(super) struct OsvEvent {
    #[serde(default)]
    fixed: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct OsvReference {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
}

fn normalize_pypi_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_sep {
                out.push('-');
                prev_sep = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    out
}

fn normalize_cargo_name(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch == '_' {
                '-'
            } else {
                ch.to_ascii_lowercase()
            }
        })
        .collect()
}

fn canonical_package_key_name(ecosystem: &str, name: &str) -> String {
    if ecosystem.eq_ignore_ascii_case("PyPI") {
        normalize_pypi_name(name)
    } else if ecosystem.eq_ignore_ascii_case("crates.io") {
        normalize_cargo_name(name)
    } else {
        name.to_string()
    }
}

fn affected_package_matches(aff: &OsvAffected, ecosystem: &str, package: &str) -> bool {
    let Some(ref pkg) = aff.package else {
        return true;
    };
    if !pkg.ecosystem.eq_ignore_ascii_case(ecosystem) {
        return false;
    }
    if ecosystem.eq_ignore_ascii_case("PyPI") || ecosystem.eq_ignore_ascii_case("crates.io") {
        canonical_package_key_name(ecosystem, &pkg.name)
            == canonical_package_key_name(ecosystem, package)
    } else {
        pkg.name.eq_ignore_ascii_case(package)
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum VersionSeg {
    Num(usize, String),
    Alpha(String),
}

fn tokenize_version_part(part: &str) -> Vec<VersionSeg> {
    let mut segs = Vec::new();
    for piece in part.split(['.', '-', '_']) {
        if piece.is_empty() {
            continue;
        }
        let bytes = piece.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            if bytes[i].is_ascii_digit() {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let raw = &piece[start..i];
                let trimmed = raw.trim_start_matches('0');
                let canonical = if trimmed.is_empty() { "0" } else { trimmed };
                segs.push(VersionSeg::Num(canonical.len(), canonical.to_string()));
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_digit() {
                    i += 1;
                }
                segs.push(VersionSeg::Alpha(piece[start..i].to_ascii_lowercase()));
            }
        }
    }
    segs
}

fn version_sort_key(v: &str) -> (Vec<VersionSeg>, bool, Vec<VersionSeg>, &str) {
    let trimmed = v.trim();
    let no_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .filter(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .unwrap_or(trimmed);
    let without_build = no_v.split('+').next().unwrap_or(no_v);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let core_segs = tokenize_version_part(core);
    let is_release = pre.is_none();
    let pre_segs = pre.map(tokenize_version_part).unwrap_or_default();
    (core_segs, is_release, pre_segs, trimmed)
}

pub(super) fn compare_version_strings(a: &str, b: &str) -> Ordering {
    version_sort_key(a).cmp(&version_sort_key(b))
}

#[cfg(test)]
pub(super) fn extract_vuln_severity(vuln: &OsvVulnDetail) -> &'static str {
    extract_vuln_severity_inner(vuln, None)
}

pub(super) fn extract_vuln_severity_for_package(
    vuln: &OsvVulnDetail,
    ecosystem: &str,
    package: &str,
) -> &'static str {
    extract_vuln_severity_inner(vuln, Some((ecosystem, package)))
}

fn extract_vuln_severity_inner(vuln: &OsvVulnDetail, target: Option<(&str, &str)>) -> &'static str {
    let mut best: Option<&'static str> = None;
    update_best_severity(
        &mut best,
        vuln.database_specific
            .as_ref()
            .and_then(|v| v.get("severity"))
            .and_then(Value::as_str)
            .and_then(normalize_severity_label),
    );
    update_best_severity(
        &mut best,
        vuln.ecosystem_specific
            .as_ref()
            .and_then(|v| v.get("severity"))
            .and_then(Value::as_str)
            .and_then(normalize_severity_label),
    );
    for entry in &vuln.severity {
        update_best_severity(
            &mut best,
            parse_severity_entry_parts(&entry.kind, &entry.score),
        );
    }
    for aff in &vuln.affected {
        if let Some((ecosystem, package)) = target
            && !affected_package_matches(aff, ecosystem, package)
        {
            continue;
        }
        for entry in &aff.severity {
            update_best_severity(
                &mut best,
                parse_severity_entry_parts(&entry.kind, &entry.score),
            );
        }
        update_best_severity(
            &mut best,
            aff.database_specific
                .as_ref()
                .and_then(|v| v.get("severity"))
                .and_then(Value::as_str)
                .and_then(normalize_severity_label),
        );
        update_best_severity(
            &mut best,
            aff.ecosystem_specific
                .as_ref()
                .and_then(|v| v.get("severity"))
                .and_then(Value::as_str)
                .and_then(normalize_severity_label),
        );
    }
    best.unwrap_or("unknown")
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect::<String>();
    let trimmed = collapsed.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn extract_advisory_url(vuln: &OsvVulnDetail) -> Option<String> {
    let pick = |wanted: &str| {
        vuln.references
            .iter()
            .find(|r| r.kind.eq_ignore_ascii_case(wanted) && r.url.starts_with("https://"))
            .map(|r| r.url.clone())
    };
    pick("ADVISORY").or_else(|| pick("WEB")).or_else(|| {
        vuln.references
            .iter()
            .find(|r| r.url.starts_with("https://"))
            .map(|r| r.url.clone())
    })
}

fn extract_fixed_versions_and_commits(
    vuln: &OsvVulnDetail,
    ecosystem: &str,
    package: &str,
) -> (Vec<String>, Vec<String>) {
    let mut fixed_versions = BTreeSet::new();
    let mut fixed_commits = BTreeSet::new();
    for aff in &vuln.affected {
        if !affected_package_matches(aff, ecosystem, package) {
            continue;
        }
        for range in &aff.ranges {
            let is_git = range.kind.eq_ignore_ascii_case("GIT");
            let is_version_range = range.kind.is_empty()
                || range.kind.eq_ignore_ascii_case("SEMVER")
                || range.kind.eq_ignore_ascii_case("ECOSYSTEM");
            for ev in &range.events {
                if let Some(ref f) = ev.fixed {
                    let t = f.trim();
                    if !is_valid_version(t) {
                        continue;
                    }
                    if is_git {
                        fixed_commits.insert(t.to_string());
                    } else if is_version_range {
                        fixed_versions.insert(t.to_string());
                    }
                }
            }
        }
    }
    let mut sorted_versions: Vec<String> = fixed_versions.into_iter().collect();
    sorted_versions.sort_by(|a, b| compare_version_strings(a, b));
    (sorted_versions, fixed_commits.into_iter().collect())
}

fn id_preference_rank(id: &str) -> u8 {
    if id.starts_with("CVE-") {
        5
    } else if id.starts_with("GHSA-") {
        4
    } else if id.starts_with("RUSTSEC-") || id.starts_with("GO-") || id.starts_with("PYSEC-") {
        3
    } else {
        1
    }
}

pub(super) struct PackageScanEntry {
    pub(super) ecosystem: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) dev: bool,
    pub(super) introduced_in_change: Option<bool>,
    pub(super) lockfiles: BTreeSet<String>,
}

fn introduced_rank(v: Option<bool>) -> u8 {
    match v {
        Some(true) => 2,
        None => 1,
        Some(false) => 0,
    }
}

fn merge_introduced(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, _) | (_, None) => None,
        (Some(false), Some(false)) => Some(false),
    }
}

pub async fn run_dependency_audit(
    bundles: Vec<RepoLockfileBundle>,
    app_version: &str,
    cancel: &CancellationToken,
) -> Result<DependencyAuditResult, AppError> {
    run_dependency_audit_with_base(bundles, app_version, OSV_DEFAULT_BASE_URL, cancel).await
}

pub(super) fn is_valid_osv_id(vid: &str) -> bool {
    !vid.is_empty()
        && vid.len() <= 128
        && !vid.starts_with('.')
        && !vid.contains("..")
        && vid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn build_osv_endpoint_url(base_url: &Url, segments: &[&str]) -> Option<Url> {
    let mut url = base_url.clone();
    {
        let mut segs = url.path_segments_mut().ok()?;
        segs.pop_if_empty();
        for seg in segments {
            segs.push(seg);
        }
    }
    Some(url)
}

const OSV_MAX_RETRIES: usize = 2;

enum OsvRequestError {
    Cancelled,
    Failed,
}

fn is_retryable_osv_status(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS
            | reqwest::StatusCode::BAD_GATEWAY
            | reqwest::StatusCode::SERVICE_UNAVAILABLE
            | reqwest::StatusCode::GATEWAY_TIMEOUT
    )
}

fn osv_retry_backoff_delay(attempt: usize) -> Duration {
    match attempt {
        0 => Duration::from_millis(200),
        1 => Duration::from_millis(500),
        _ => Duration::from_secs(1),
    }
}

fn osv_retry_delay_for_response(resp: &reqwest::Response, attempt: usize) -> Duration {
    if let Some(secs) = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(secs).min(Duration::from_secs(3));
    }
    osv_retry_backoff_delay(attempt)
}

async fn send_osv_with_retry<F>(
    cancel: &CancellationToken,
    mut build_req: F,
) -> Result<reqwest::Response, OsvRequestError>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    for attempt in 0..=OSV_MAX_RETRIES {
        if cancel.is_cancelled() {
            return Err(OsvRequestError::Cancelled);
        }
        let req = build_req();
        let res = tokio::select! {
            _ = cancel.cancelled() => return Err(OsvRequestError::Cancelled),
            r = req.send() => r,
        };
        match res {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) if attempt < OSV_MAX_RETRIES && is_retryable_osv_status(resp.status()) => {
                let delay = osv_retry_delay_for_response(&resp, attempt);
                drop(resp);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(OsvRequestError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            Ok(_) => return Err(OsvRequestError::Failed),
            Err(err) if attempt < OSV_MAX_RETRIES && (err.is_timeout() || err.is_connect()) => {
                let delay = osv_retry_backoff_delay(attempt);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(OsvRequestError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            Err(_) => return Err(OsvRequestError::Failed),
        }
    }
    Err(OsvRequestError::Failed)
}

fn osv_http_client() -> Result<&'static reqwest::Client, AppError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(6))
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))
}

pub(crate) async fn run_dependency_audit_with_base(
    bundles: Vec<RepoLockfileBundle>,
    app_version: &str,
    osv_base_url: &str,
    cancel: &CancellationToken,
) -> Result<DependencyAuditResult, AppError> {
    let started = Instant::now();

    let mut lockfile_summaries = Vec::new();
    let mut skipped_lockfiles = Vec::new();
    let mut truncated_paths = false;
    let mut truncated_lockfiles = false;
    let mut skipped_private_packages = 0usize;
    let mut skipped_unpinned_packages = 0usize;
    let mut pkg_map: HashMap<(String, String, String), PackageScanEntry> = HashMap::new();

    for bundle in bundles {
        if bundle.paths_truncated {
            truncated_paths = true;
        }
        if bundle.lockfile_cap_truncated {
            truncated_lockfiles = true;
        }
        for sk in &bundle.skipped {
            skipped_lockfiles.push(format!("{}:{} ({})", bundle.repo_name, sk.path, sk.reason));
        }
        for lf in bundle.lockfiles {
            let eco = lockfile_ecosystem(&lf.path).to_string();
            let parsed = parse_lockfile(&lf.path, &lf.content);
            let (prev_keys, effective_prev_unavailable) =
                if let Some(prev) = lf.previous_content.as_deref() {
                    if prev.is_empty() {
                        (Some(HashSet::<(String, String, String)>::new()), None)
                    } else {
                        let prev_parsed = parse_lockfile(&lf.path, prev);
                        if prev_parsed.parse_error.is_some() {
                            (None, Some("parse_error".to_string()))
                        } else {
                            let keys: HashSet<(String, String, String)> = prev_parsed
                                .dependencies
                                .into_iter()
                                .map(|d| {
                                    let canonical_name =
                                        canonical_package_key_name(&d.ecosystem, &d.name);
                                    (d.ecosystem, canonical_name, d.version)
                                })
                                .collect();
                            (Some(keys), None)
                        }
                    }
                } else if let Some(reason) = lf.previous_unavailable.clone() {
                    (None, Some(reason))
                } else if lf.touched_in_diff {
                    (None, Some("unavailable".to_string()))
                } else {
                    (None, None)
                };

            skipped_private_packages += parsed.skipped_private;
            skipped_unpinned_packages += parsed.unpinned_count;
            lockfile_summaries.push(LockfileAuditSummary {
                repo_name: bundle.repo_name.clone(),
                path: lf.path.clone(),
                ecosystem: eco,
                package_count: parsed.dependencies.len(),
                skipped_private: parsed.skipped_private,
                unpinned_count: parsed.unpinned_count,
                touched_in_diff: lf.touched_in_diff,
                parse_error: parsed.parse_error,
                previous_unavailable: effective_prev_unavailable.clone(),
                unfollowed_includes: parsed.unfollowed_includes,
            });

            let lockfile_label = format!("{}:{}", bundle.repo_name, lf.path);
            for dep in parsed.dependencies {
                let key = (
                    dep.ecosystem.clone(),
                    canonical_package_key_name(&dep.ecosystem, &dep.name),
                    dep.version.clone(),
                );
                let introduced = if let Some(ref prev) = prev_keys {
                    Some(!prev.contains(&key))
                } else if effective_prev_unavailable.is_some() {
                    None
                } else {
                    Some(false)
                };
                pkg_map
                    .entry(key)
                    .and_modify(|e| {
                        e.dev = e.dev && dep.dev;
                        e.introduced_in_change =
                            merge_introduced(e.introduced_in_change, introduced);
                        e.lockfiles.insert(lockfile_label.clone());
                    })
                    .or_insert_with(|| {
                        let mut lfs = BTreeSet::new();
                        lfs.insert(lockfile_label.clone());
                        PackageScanEntry {
                            ecosystem: dep.ecosystem,
                            name: dep.name,
                            version: dep.version,
                            dev: dep.dev,
                            introduced_in_change: introduced,
                            lockfiles: lfs,
                        }
                    });
            }
        }
    }

    let total_packages = pkg_map.len();
    let mut entries: Vec<PackageScanEntry> = pkg_map.into_values().collect();
    // Prioritize diff-introduced (and diff-baseline-unavailable), production dependencies first before applying cap.
    entries.sort_by(|a, b| {
        introduced_rank(b.introduced_in_change)
            .cmp(&introduced_rank(a.introduced_in_change))
            .then_with(|| a.dev.cmp(&b.dev))
            .then_with(|| a.ecosystem.cmp(&b.ecosystem))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.version.cmp(&b.version))
    });

    let truncated_packages = entries.len() > MAX_QUERY_PACKAGES;
    if truncated_packages {
        entries.truncate(MAX_QUERY_PACKAGES);
    }

    let mut ecosystem_counts = BTreeMap::new();
    for entry in &entries {
        *ecosystem_counts.entry(entry.ecosystem.clone()).or_insert(0) += 1;
    }

    let queried_packages = entries.len();
    if entries.is_empty() {
        return Ok(DependencyAuditResult {
            lockfiles: lockfile_summaries,
            skipped_lockfiles,
            ecosystem_counts,
            total_packages: 0,
            queried_packages: 0,
            skipped_private_packages,
            skipped_unpinned_packages,
            truncated_packages: false,
            truncated_advisories: false,
            truncated_advisory_count: 0,
            failed_advisory_detail_count: 0,
            pagination_truncated: false,
            truncated_paths,
            truncated_lockfiles,
            vulnerabilities: Vec::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let client = osv_http_client()?.clone();

    let base_url = Url::parse(osv_base_url.trim_end_matches('/'))
        .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?;
    let batch_url = build_osv_endpoint_url(&base_url, &["v1", "querybatch"])
        .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?;
    let ua = format!("Collate/{app_version}");

    let mut matches_by_entry: Vec<Vec<String>> = vec![Vec::new(); entries.len()];
    let mut matches_seen_by_entry: Vec<HashSet<String>> = vec![HashSet::new(); entries.len()];
    let mut pagination_truncated = false;

    for (chunk_idx, chunk) in entries.chunks(OSV_BATCH_SIZE).enumerate() {
        let base_offset = chunk_idx * OSV_BATCH_SIZE;
        let mut pending: Vec<(usize, Option<String>)> =
            (0..chunk.len()).map(|i| (base_offset + i, None)).collect();

        for page in 0..OSV_MAX_BATCH_PAGES {
            if pending.is_empty() {
                break;
            }
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let queries: Vec<Value> = pending
                .iter()
                .map(|(entry_idx, page_token)| {
                    let e = &entries[*entry_idx];
                    let mut q = json!({
                        "package": {
                            "name": e.name,
                            "ecosystem": e.ecosystem,
                        },
                        "version": e.version,
                    });
                    if let Some(tok) = page_token
                        && let Some(obj) = q.as_object_mut()
                    {
                        obj.insert("page_token".to_string(), json!(tok));
                    }
                    q
                })
                .collect();
            let body = json!({ "queries": queries });
            let resp = send_osv_with_retry(cancel, || {
                client
                    .post(batch_url.clone())
                    .header(USER_AGENT, &ua)
                    .header(ACCEPT, "application/json")
                    .header(CONTENT_TYPE, "application/json")
                    .json(&body)
            })
            .await
            .map_err(|e| match e {
                OsvRequestError::Cancelled => collate_error("CANCELLED", "core.cancelled", &[]),
                OsvRequestError::Failed => {
                    collate_error("NETWORK_ERROR", "dependencyAudit.osvFetchFailed", &[])
                }
            })?;
            let parsed: OsvBatchResponse = tokio::select! {
                _ = cancel.cancelled() => return Err(collate_error("CANCELLED", "core.cancelled", &[])),
                b = resp.json() => b.map_err(|_| {
                    collate_error("NETWORK_ERROR", "dependencyAudit.osvFetchFailed", &[])
                })?,
            };
            if parsed.results.len() != pending.len() {
                return Err(collate_error(
                    "NETWORK_ERROR",
                    "dependencyAudit.osvFetchFailed",
                    &[],
                ));
            }
            let mut next_pending: Vec<(usize, Option<String>)> = Vec::new();
            for ((entry_idx, _), res) in pending.into_iter().zip(parsed.results) {
                for v in res.vulns {
                    let vid = v.id.trim().to_string();
                    if !is_valid_osv_id(&vid) {
                        continue;
                    }
                    if matches_seen_by_entry[entry_idx].insert(vid.clone()) {
                        matches_by_entry[entry_idx].push(vid);
                    }
                }
                if let Some(tok) = res.next_page_token {
                    let trimmed = tok.trim();
                    if !trimmed.is_empty() {
                        next_pending.push((entry_idx, Some(trimmed.to_string())));
                    }
                }
            }
            pending = next_pending;
            if page + 1 == OSV_MAX_BATCH_PAGES && !pending.is_empty() {
                pagination_truncated = true;
            }
        }
    }

    // Select up to OSV_MAX_VULN_DETAILS unique advisory IDs via round-robin across matched
    // packages (already prioritized: diff-introduced -> production -> dev) so a single noisy
    // legacy package with 60+ advisories cannot starve advisories on other packages.
    let mut all_unique_ids: HashSet<&str> = HashSet::new();
    let mut max_pkg_matches = 0usize;
    for ids in &matches_by_entry {
        max_pkg_matches = max_pkg_matches.max(ids.len());
        for vid in ids {
            all_unique_ids.insert(vid.as_str());
        }
    }
    let total_unique_advisories = all_unique_ids.len();

    if total_unique_advisories == 0 {
        return Ok(DependencyAuditResult {
            lockfiles: lockfile_summaries,
            skipped_lockfiles,
            ecosystem_counts,
            total_packages,
            queried_packages,
            skipped_private_packages,
            skipped_unpinned_packages,
            truncated_packages,
            truncated_advisories: pagination_truncated,
            truncated_advisory_count: 0,
            failed_advisory_detail_count: 0,
            pagination_truncated,
            truncated_paths,
            truncated_lockfiles,
            vulnerabilities: Vec::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let mut selected_vuln_ids: Vec<String> =
        Vec::with_capacity(total_unique_advisories.min(OSV_MAX_VULN_DETAILS));
    let mut selected_seen: HashSet<String> = HashSet::new();
    'round_robin: for round in 0..max_pkg_matches {
        for ids in &matches_by_entry {
            if let Some(vid) = ids.get(round)
                && selected_seen.insert(vid.clone())
            {
                selected_vuln_ids.push(vid.clone());
                if selected_vuln_ids.len() >= OSV_MAX_VULN_DETAILS {
                    break 'round_robin;
                }
            }
        }
    }

    let truncated_advisory_count = total_unique_advisories.saturating_sub(selected_vuln_ids.len());
    let truncated_advisories = truncated_advisory_count > 0 || pagination_truncated;
    let requested_detail_count = selected_vuln_ids.len();

    // Fetch advisory details concurrently with bounded parallelism.
    let sem = Arc::new(Semaphore::new(OSV_DETAIL_CONCURRENCY));
    let mut join_set = tokio::task::JoinSet::new();
    for vid in selected_vuln_ids {
        let Some(url) = build_osv_endpoint_url(&base_url, &["v1", "vulns", &vid]) else {
            continue;
        };
        let sem = Arc::clone(&sem);
        let client = client.clone();
        let ua = ua.clone();
        let cancel_task = cancel.clone();
        join_set.spawn(async move {
            let _permit = tokio::select! {
                _ = cancel_task.cancelled() => return (vid, None),
                p = sem.acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => return (vid, None),
                },
            };
            let resp = match send_osv_with_retry(&cancel_task, || {
                client
                    .get(url.clone())
                    .header(USER_AGENT, &ua)
                    .header(ACCEPT, "application/json")
            })
            .await
            {
                Ok(resp) => resp,
                Err(_) => return (vid, None),
            };
            let detail = tokio::select! {
                _ = cancel_task.cancelled() => None,
                d = resp.json::<OsvVulnDetail>() => d.ok(),
            };
            (vid, detail)
        });
    }

    let mut details_by_id: HashMap<String, OsvVulnDetail> = HashMap::new();
    while let Some(res) = join_set.join_next().await {
        if cancel.is_cancelled() {
            join_set.abort_all();
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        if let Ok((vid, Some(detail))) = res {
            details_by_id.insert(vid, detail);
        }
    }

    let failed_advisory_detail_count = requested_detail_count.saturating_sub(details_by_id.len());
    // Never falsely fall through to a 0-vulnerability report when OSV reported advisories
    // but all detail fetches failed (e.g. OSV 429/503 outage).
    if details_by_id.is_empty() {
        return Err(collate_error(
            "NETWORK_ERROR",
            "dependencyAudit.osvFetchFailed",
            &[],
        ));
    }

    // Build deduplicated vulnerability list per package using only advisories with fetched details
    // (avoiding un-deduplicated placeholder "medium" noise from truncated or failed detail lookups).
    let mut vulnerabilities = Vec::new();
    for (entry, raw_ids) in entries.into_iter().zip(matches_by_entry) {
        if raw_ids.is_empty() {
            continue;
        }
        let merged = merge_package_advisories(&entry, &raw_ids, &details_by_id);
        vulnerabilities.extend(merged);
    }

    if vulnerabilities.is_empty() {
        return Err(collate_error(
            "NETWORK_ERROR",
            "dependencyAudit.osvFetchFailed",
            &[],
        ));
    }

    vulnerabilities.sort_by(|a, b| {
        introduced_rank(b.introduced_in_change)
            .cmp(&introduced_rank(a.introduced_in_change))
            .then_with(|| severity_rank(&b.severity).cmp(&severity_rank(&a.severity)))
            .then_with(|| a.dev.cmp(&b.dev))
            .then_with(|| a.ecosystem.cmp(&b.ecosystem))
            .then_with(|| a.package.cmp(&b.package))
            .then_with(|| a.primary_id.cmp(&b.primary_id))
    });

    Ok(DependencyAuditResult {
        lockfiles: lockfile_summaries,
        skipped_lockfiles,
        ecosystem_counts,
        total_packages,
        queried_packages,
        skipped_private_packages,
        skipped_unpinned_packages,
        truncated_packages,
        truncated_advisories,
        truncated_advisory_count,
        failed_advisory_detail_count,
        pagination_truncated,
        truncated_paths,
        truncated_lockfiles,
        vulnerabilities,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub(super) fn merge_package_advisories(
    entry: &PackageScanEntry,
    raw_ids: &[String],
    details_by_id: &HashMap<String, OsvVulnDetail>,
) -> Vec<DependencyVulnerability> {
    let fetched_ids: Vec<&String> = raw_ids
        .iter()
        .filter(|vid| details_by_id.contains_key(*vid))
        .collect();
    if fetched_ids.is_empty() {
        return Vec::new();
    }

    // Group fetched raw_ids that share any identifier in `{id} ∪ aliases`.
    let mut groups: Vec<(BTreeSet<String>, Vec<String>)> = Vec::new();
    for vid in fetched_ids {
        let mut id_set = BTreeSet::new();
        id_set.insert(vid.clone());
        if let Some(detail) = details_by_id.get(vid) {
            id_set.insert(detail.id.clone());
            for alias in &detail.aliases {
                let a = alias.trim();
                if !a.is_empty() {
                    id_set.insert(a.to_string());
                }
            }
        }

        let mut matching_indices = Vec::new();
        for (idx, (existing_ids, _)) in groups.iter().enumerate() {
            if !existing_ids.is_disjoint(&id_set) {
                matching_indices.push(idx);
            }
        }
        if matching_indices.is_empty() {
            groups.push((id_set, vec![vid.clone()]));
        } else {
            let primary_idx = matching_indices[0];
            groups[primary_idx].0.extend(id_set);
            groups[primary_idx].1.push(vid.clone());
            // Merge any additional overlapping groups into primary_idx
            for &extra_idx in matching_indices[1..].iter().rev() {
                let (extra_ids, extra_vids) = groups.remove(extra_idx);
                groups[primary_idx].0.extend(extra_ids);
                groups[primary_idx].1.extend(extra_vids);
            }
        }
    }

    let lockfiles: Vec<String> = entry.lockfiles.iter().cloned().collect();
    let mut out = Vec::with_capacity(groups.len());
    for (all_ids, mut member_vids) in groups {
        // Order member advisories by the same priority used for `primary_id` so summary,
        // details, and advisory_url deterministically prefer the primary advisory source.
        member_vids.sort_by(|a, b| {
            id_preference_rank(b)
                .cmp(&id_preference_rank(a))
                .then_with(|| a.cmp(b))
        });
        let primary_id = all_ids
            .iter()
            .max_by(|a, b| {
                id_preference_rank(a)
                    .cmp(&id_preference_rank(b))
                    .then_with(|| b.cmp(a))
            })
            .cloned()
            .unwrap_or_else(|| member_vids[0].clone());
        let aliases: Vec<String> = all_ids.into_iter().filter(|id| id != &primary_id).collect();

        let mut best_sev = "unknown";
        let mut summary = String::new();
        let mut details: Option<String> = None;
        let mut advisory_url: Option<String> = None;
        let mut fixed_versions = BTreeSet::new();
        let mut fixed_commits = BTreeSet::new();

        for vid in &member_vids {
            if let Some(d) = details_by_id.get(vid) {
                let sev = extract_vuln_severity_for_package(d, &entry.ecosystem, &entry.name);
                if severity_rank(sev) > severity_rank(best_sev) {
                    best_sev = sev;
                }
                if summary.is_empty()
                    && let Some(ref s) = d.summary
                    && !s.trim().is_empty()
                {
                    summary = sanitize_text(s, MAX_SUMMARY_CHARS);
                }
                if details.is_none()
                    && let Some(ref det) = d.details
                    && !det.trim().is_empty()
                {
                    details = Some(sanitize_text(det, MAX_DETAILS_CHARS));
                }
                if advisory_url.is_none() {
                    advisory_url = extract_advisory_url(d);
                }
                let (fvs, fcs) =
                    extract_fixed_versions_and_commits(d, &entry.ecosystem, &entry.name);
                for fv in fvs {
                    fixed_versions.insert(fv);
                }
                for fc in fcs {
                    fixed_commits.insert(fc);
                }
            }
        }
        if summary.is_empty() {
            summary = primary_id.clone();
        }
        let mut sorted_fixed_versions: Vec<String> = fixed_versions.into_iter().collect();
        sorted_fixed_versions.sort_by(|a, b| compare_version_strings(a, b));
        out.push(DependencyVulnerability {
            primary_id,
            aliases,
            severity: best_sev.to_string(),
            ecosystem: entry.ecosystem.clone(),
            package: entry.name.clone(),
            version: entry.version.clone(),
            fixed_versions: sorted_fixed_versions,
            fixed_commits: fixed_commits.into_iter().collect(),
            dev: entry.dev,
            introduced_in_change: entry.introduced_in_change,
            lockfiles: lockfiles.clone(),
            summary,
            details,
            advisory_url,
        });
    }
    out
}
