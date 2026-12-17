use crate::{
    i18n::{Locale, collate_error, current_locale},
    skills::{
        CatalogPullHint, CatalogPullLookup, GitImportOptions, Skill, SkillStore,
        is_full_commit_sha, normalize_git_identity, validate_subpath_lexical,
    },
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use collate_core::{error::AppError, lease::NamedFileLock};
use regex::Regex;
use reqwest::header::{ACCEPT, ETAG, HeaderValue, IF_NONE_MATCH, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use url::Url;
use uuid::Uuid;

pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;
pub const MAX_REGISTRY_BYTES: usize = 1_048_576;
pub const MAX_REGISTRY_SKILLS: usize = 500;
pub const CACHE_TTL_SECS: i64 = 6 * 3600;

const MAX_ETAG_BYTES: usize = 256;
const MAX_NAME_CHARS: usize = 80;
const MAX_DESC_CHARS: usize = 300;
const MAX_AUTHOR_CHARS: usize = 64;
const MAX_LICENSE_CHARS: usize = 32;
const MAX_VERSION_CHARS: usize = 32;
const MAX_GIT_REF_CHARS: usize = 128;
const MAX_TAGS_COUNT: usize = 5;
const MAX_REQUIRES_COUNT: usize = 16;
const MAX_REQUIRES_ITEM_CHARS: usize = 40;
const MAX_LOCALES_COUNT: usize = 10;

const MARKETPLACE_CACHE_FILE: &str = "marketplace_cache.json";
const MARKETPLACE_LOCK_NAME: &str = "marketplace-cache";
const MARKETPLACE_LOCK_TIMEOUT: Duration = Duration::from_secs(3);

const ALLOWED_CAPS: &[&str] = &[
    "readonly",
    "subagent",
    "bash",
    "write",
    "interactive",
    "sandbox",
];
const MAX_DISK_CACHE_BYTES: usize = MAX_REGISTRY_BYTES + 16 * 1024;
const FLOATING_BRANCH_REFS: &[&str] = &["main", "master", "head"];

const DEFAULT_MARKETPLACE_CONFIG_JSON: &str = include_str!("../../shared/marketplace.json");
const DEFAULT_SNAPSHOT_JSON: &str = include_str!("../../shared/skills-registry.snapshot.json");

fn semver_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+\.\d+\.\d+$").unwrap())
}

fn item_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(official|community)/[a-z0-9][a-z0-9._-]{1,63}$").unwrap())
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,31}$").unwrap())
}

/// 判断是否为纯 `x.y.z` 语义版本号。
pub fn is_valid_semver(raw: &str) -> bool {
    semver_re().is_match(raw)
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedSemver<'a> {
    core: [u64; 3],
    prerelease: Option<&'a str>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver<'_>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core_str, prerelease) = match without_build.split_once('-') {
        Some((core, pre)) => {
            if pre.is_empty() || pre.split('.').any(str::is_empty) {
                return None;
            }
            (core, Some(pre))
        }
        None => (without_build, None),
    };
    let mut parts = core_str.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedSemver {
        core: [major, minor, patch],
        prerelease,
    })
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let segs_a: Vec<&str> = a.split('.').collect();
    let segs_b: Vec<&str> = b.split('.').collect();
    for (sa, sb) in segs_a.iter().zip(segs_b.iter()) {
        let num_a = sa
            .bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| sa.parse::<u128>().ok())
            .flatten();
        let num_b = sb
            .bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| sb.parse::<u128>().ok())
            .flatten();
        let ord = match (num_a, num_b) {
            (Some(na), Some(nb)) => na.cmp(&nb),
            // SemVer 2.0.0 §11.4.3：纯数字预发布标识符优先级低于非数字标识符。
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => sa.cmp(sb),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    segs_a.len().cmp(&segs_b.len())
}

fn compare_semver(a: &ParsedSemver<'_>, b: &ParsedSemver<'_>) -> Ordering {
    match a.core.cmp(&b.core) {
        Ordering::Equal => match (a.prerelease, b.prerelease) {
            (None, None) => Ordering::Equal,
            // SemVer 2.0.0 §11.3：正式版优先级高于同核心版本的预发布版。
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(pa), Some(pb)) => compare_prerelease(pa, pb),
        },
        other => other,
    }
}

/// 按 SemVer 2.0.0 规则比较版本号（支持 `-prerelease` 与 `+build`）：当 `candidate > current` 时返回 `true`。
/// 同时供 `src-tauri/src/updates.rs` 复用，并与前端 `shared/marketplace.ts` 保持严格同构。
pub fn semver_newer(candidate: &str, current: &str) -> bool {
    let (Some(a), Some(b)) = (parse_semver(candidate), parse_semver(current)) else {
        return false;
    };
    compare_semver(&a, &b) == Ordering::Greater
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MarketplaceWarningCode {
    Offline,
    FetchFailed,
    InvalidRemote,
    SchemaUnsupported,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MarketplaceListMode {
    Cached,
    #[default]
    Auto,
    Refresh,
}

impl MarketplaceListMode {
    pub fn parse_opt(raw: Option<&str>) -> Result<Self, AppError> {
        match raw {
            None | Some("auto") => Ok(Self::Auto),
            Some("cached") => Ok(Self::Cached),
            Some("refresh") => Ok(Self::Refresh),
            Some(_) => Err(collate_error(
                "INVALID_ARGUMENT",
                "generic.invalidArgument",
                &[],
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceSkillItem {
    pub id: String,
    pub tier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub name: BTreeMap<String, String>,
    pub description: BTreeMap<String, String>,
    pub author: String,
    pub license: String,
    pub tags: Vec<String>,
    pub git_url: String,
    pub git_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    pub caps: Vec<String>,
    pub requires: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_app_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceCatalogResponse {
    pub items: Vec<MarketplaceSkillItem>,
    pub source: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning_code: Option<MarketplaceWarningCode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketplaceConfig {
    registry_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidatedRegistry {
    schema_version: u32,
    updated_at: String,
    skills: Vec<MarketplaceSkillItem>,
}

impl ValidatedRegistry {
    fn updated_at_dt(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.updated_at)
            .ok()
            .map(|dt| dt.with_timezone(&Utc))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskMarketplaceCache {
    source_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    fetched_at: String,
    registry: ValidatedRegistry,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDiskMarketplaceCache {
    source_url: String,
    #[serde(default)]
    etag: Option<String>,
    fetched_at: String,
    registry: RawRegistry,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRegistry {
    schema_version: u32,
    updated_at: String,
    skills: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSkillItem {
    id: String,
    tier: String,
    #[serde(default)]
    version: Option<String>,
    name: BTreeMap<String, String>,
    description: BTreeMap<String, String>,
    author: String,
    license: String,
    tags: Vec<String>,
    git_url: String,
    git_ref: String,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    subpath: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    caps: Vec<String>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    min_app_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegistryParseError {
    SchemaUnsupported,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchFailureKind {
    Offline,
    FetchFailed,
    InvalidRemote,
    SchemaUnsupported,
}

impl FetchFailureKind {
    fn severity(self) -> u8 {
        match self {
            Self::Offline => 1,
            Self::FetchFailed => 2,
            Self::InvalidRemote => 3,
            Self::SchemaUnsupported => 4,
        }
    }

    fn into_warning(self) -> MarketplaceWarningCode {
        match self {
            Self::Offline => MarketplaceWarningCode::Offline,
            Self::FetchFailed => MarketplaceWarningCode::FetchFailed,
            Self::InvalidRemote => MarketplaceWarningCode::InvalidRemote,
            Self::SchemaUnsupported => MarketplaceWarningCode::SchemaUnsupported,
        }
    }
}

enum LocalBase {
    Cache {
        cache: DiskMarketplaceCache,
        stale: bool,
    },
    Snapshot,
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn validate_localized_map(
    raw: &BTreeMap<String, String>,
    max_chars: usize,
) -> Option<BTreeMap<String, String>> {
    if raw.is_empty() || raw.len() > MAX_LOCALES_COUNT {
        return None;
    }
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() || key.len() > 16 || has_control_chars(key) {
            return None;
        }
        if val.is_empty() || has_control_chars(val) || val.chars().count() > max_chars {
            return None;
        }
        out.insert(key.to_string(), val.to_string());
    }
    (!out.is_empty()).then_some(out)
}

/// 市场专用严格 HTTPS Git 裸仓库 URL 校验（绝不复用宽松的 `parse_git_skill_url`）。
fn validate_marketplace_git_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || !trimmed.starts_with("https://")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() || host.starts_with('-') {
        return None;
    }
    let path = parsed.path();
    if path.ends_with('/') {
        return None;
    }
    let lower_path = path.to_ascii_lowercase();
    if lower_path.ends_with(".git")
        || lower_path.contains("/tree/")
        || lower_path.contains("/blob/")
    {
        return None;
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 {
        return None;
    }
    Some(trimmed.to_string())
}

fn validate_marketplace_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || !trimmed.starts_with("https://")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() || host.starts_with('-') {
        return None;
    }
    Some(trimmed.to_string())
}

fn is_floating_git_ref(git_ref: &str) -> bool {
    let lower = git_ref.to_ascii_lowercase();
    FLOATING_BRANCH_REFS.contains(&lower.as_str()) || lower.starts_with("refs/heads/")
}

fn is_cache_timestamp_stale(fetched: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    // 时钟回拨（fetched > now）或超过 6 小时 TTL 均判为过期。
    fetched > now || now.signed_duration_since(fetched) >= ChronoDuration::seconds(CACHE_TTL_SECS)
}

fn validate_marketplace_item(value: Value) -> Option<MarketplaceSkillItem> {
    let raw: RawSkillItem = serde_json::from_value(value).ok()?;
    let id = raw.id.trim().to_string();
    if !item_id_re().is_match(&id) {
        return None;
    }
    let tier = raw.tier.trim().to_string();
    if !matches!(tier.as_str(), "official" | "community") {
        return None;
    }
    if !id.starts_with(&format!("{tier}/")) {
        return None;
    }

    let version = match raw.version {
        Some(v) => {
            let t = v.trim();
            if t.is_empty() {
                None
            } else if t.chars().count() > MAX_VERSION_CHARS || has_control_chars(t) {
                return None;
            } else {
                Some(t.to_string())
            }
        }
        None => None,
    };

    let name = validate_localized_map(&raw.name, MAX_NAME_CHARS)?;
    let description = validate_localized_map(&raw.description, MAX_DESC_CHARS)?;

    let author = raw.author.trim().to_string();
    if author.is_empty() || author.chars().count() > MAX_AUTHOR_CHARS || has_control_chars(&author)
    {
        return None;
    }
    let license = raw.license.trim().to_string();
    if license.is_empty()
        || license.chars().count() > MAX_LICENSE_CHARS
        || has_control_chars(&license)
    {
        return None;
    }

    if raw.tags.is_empty() || raw.tags.len() > MAX_TAGS_COUNT {
        return None;
    }
    let mut tags = Vec::with_capacity(raw.tags.len());
    let mut seen_tags = HashSet::new();
    for raw_tag in &raw.tags {
        let tag = raw_tag.trim().to_ascii_lowercase();
        if !tag_re().is_match(&tag) {
            return None;
        }
        if seen_tags.insert(tag.clone()) {
            tags.push(tag);
        }
    }
    if tags.is_empty() {
        return None;
    }

    let git_url = validate_marketplace_git_url(&raw.git_url)?;
    let git_ref = raw.git_ref.trim().to_string();
    if git_ref.is_empty()
        || git_ref.chars().count() > MAX_GIT_REF_CHARS
        || git_ref.starts_with('-')
        || git_ref.contains("..")
        || git_ref.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let is_floating_ref = is_floating_git_ref(&git_ref);
    let git_ref_is_sha = is_full_commit_sha(&git_ref);
    if tier == "community" && is_floating_ref {
        return None;
    }

    let commit_sha = match raw.commit_sha {
        Some(sha) => {
            let t = sha.trim().to_ascii_lowercase();
            if t.is_empty() {
                None
            } else if is_full_commit_sha(&t) {
                Some(t)
            } else {
                return None;
            }
        }
        None => None,
    };

    // 社区精选强制锁定不可变提交（提供 40 位 commitSha，或 gitRef 本身为 40 位 SHA），
    // 防止第三方浮动分支或可变 tag 静默篡改，并与前端确认弹窗“锁定版本”承诺保持一致。
    if tier == "community" && commit_sha.is_none() && !git_ref_is_sha {
        return None;
    }

    // 锁定了 commitSha 时：禁止搭配浮动分支（分支推进后克隆必然失配）；
    // 若 gitRef 本身已是 40 位 SHA，则必须与 commitSha 一致。
    if let Some(ref sha) = commit_sha {
        if is_floating_ref {
            return None;
        }
        if git_ref_is_sha && !git_ref.eq_ignore_ascii_case(sha) {
            return None;
        }
    }

    let subpath = match raw.subpath {
        Some(sub) => {
            let t = sub.trim();
            if t.is_empty() {
                None
            } else {
                let segs = validate_subpath_lexical(t).ok()?;
                if segs.is_empty() {
                    None
                } else {
                    Some(segs.join("/"))
                }
            }
        }
        None => None,
    };

    let homepage = match raw.homepage {
        Some(hp) => {
            if hp.is_empty() {
                None
            } else {
                Some(validate_marketplace_https_url(&hp)?)
            }
        }
        None => None,
    };

    let mut caps = Vec::new();
    let mut seen_caps = HashSet::new();
    for c in &raw.caps {
        let norm = c.trim();
        if ALLOWED_CAPS.contains(&norm) && seen_caps.insert(norm) {
            caps.push(norm.to_string());
        }
    }
    if caps.is_empty() {
        caps.push("readonly".to_string());
    }

    if raw.requires.len() > MAX_REQUIRES_COUNT {
        return None;
    }
    let mut requires = Vec::with_capacity(raw.requires.len());
    let mut seen_req = HashSet::new();
    for r in &raw.requires {
        let t = r.trim();
        if t.is_empty() || t.chars().count() > MAX_REQUIRES_ITEM_CHARS || has_control_chars(t) {
            return None;
        }
        if seen_req.insert(t.to_string()) {
            requires.push(t.to_string());
        }
    }

    let min_app_version = match raw.min_app_version {
        Some(v) => {
            let t = v.trim();
            if t.is_empty() {
                None
            } else if is_valid_semver(t) {
                Some(t.to_string())
            } else {
                return None;
            }
        }
        None => None,
    };

    Some(MarketplaceSkillItem {
        id,
        tier,
        version,
        name,
        description,
        author,
        license,
        tags,
        git_url,
        git_ref,
        commit_sha,
        subpath,
        homepage,
        caps,
        requires,
        min_app_version,
    })
}

fn validate_raw_registry(raw: RawRegistry) -> Result<ValidatedRegistry, RegistryParseError> {
    if raw.schema_version > SUPPORTED_SCHEMA_VERSION {
        return Err(RegistryParseError::SchemaUnsupported);
    }
    if raw.schema_version != SUPPORTED_SCHEMA_VERSION {
        return Err(RegistryParseError::Invalid);
    }
    if DateTime::parse_from_rfc3339(&raw.updated_at).is_err() {
        return Err(RegistryParseError::Invalid);
    }
    if raw.skills.len() > MAX_REGISTRY_SKILLS {
        return Err(RegistryParseError::Invalid);
    }

    let raw_non_empty = !raw.skills.is_empty();
    let mut items = Vec::with_capacity(raw.skills.len());
    let mut seen_ids = HashSet::new();
    let mut seen_identities = HashSet::new();
    for val in raw.skills {
        let Some(item) = validate_marketplace_item(val) else {
            continue;
        };
        let Some(identity) = normalize_git_identity(&item.git_url, item.subpath.as_deref()) else {
            continue;
        };
        if !seen_ids.insert(item.id.clone()) {
            continue;
        }
        if !seen_identities.insert(identity) {
            continue;
        }
        items.push(item);
    }
    // 若上游返回了非空数组但所有条目均未通过校验，拒绝静默覆盖本地有效缓存为空列表。
    if raw_non_empty && items.is_empty() {
        return Err(RegistryParseError::Invalid);
    }

    Ok(ValidatedRegistry {
        schema_version: raw.schema_version,
        updated_at: raw.updated_at,
        skills: items,
    })
}

fn validate_registry_bytes(bytes: &[u8]) -> Result<ValidatedRegistry, RegistryParseError> {
    if bytes.len() > MAX_REGISTRY_BYTES {
        return Err(RegistryParseError::Invalid);
    }
    let raw: RawRegistry =
        serde_json::from_slice(bytes).map_err(|_| RegistryParseError::Invalid)?;
    validate_raw_registry(raw)
}

fn sanitize_etag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ETAG_BYTES
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    HeaderValue::from_str(trimmed).ok()?;
    Some(trimmed.to_string())
}

fn resolve_localized_text(map: &BTreeMap<String, String>, locale: Locale) -> Option<String> {
    if let Some(v) = map.get(locale.code()).filter(|s| !s.trim().is_empty()) {
        return Some(v.clone());
    }
    if let Some(v) = map.get("en").filter(|s| !s.trim().is_empty()) {
        return Some(v.clone());
    }
    if let Some(v) = map.get("zh-CN").filter(|s| !s.trim().is_empty()) {
        return Some(v.clone());
    }
    map.values().find(|s| !s.trim().is_empty()).cloned()
}

fn default_registry_urls() -> Vec<String> {
    serde_json::from_str::<MarketplaceConfig>(DEFAULT_MARKETPLACE_CONFIG_JSON)
        .map(|cfg| {
            cfg.registry_urls
                .into_iter()
                .filter_map(|u| validate_marketplace_https_url(&u))
                .collect()
        })
        .unwrap_or_default()
}

fn default_snapshot() -> ValidatedRegistry {
    validate_registry_bytes(DEFAULT_SNAPSHOT_JSON.as_bytes())
        .expect("embedded shared/skills-registry.snapshot.json must be valid")
}

fn read_disk_cache_at(cache_path: &Path) -> Option<DiskMarketplaceCache> {
    let meta = fs::metadata(cache_path).ok()?;
    if meta.len() as usize > MAX_DISK_CACHE_BYTES {
        return None;
    }
    let raw = fs::read(cache_path).ok()?;
    if raw.len() > MAX_DISK_CACHE_BYTES {
        return None;
    }
    // 单次反序列化为 RawDiskMarketplaceCache 后直接走内存态严格校验，避免无意义的二次 JSON 编解码。
    let parsed: RawDiskMarketplaceCache = serde_json::from_slice(&raw).ok()?;
    let validated = validate_raw_registry(parsed.registry).ok()?;
    let etag = parsed.etag.as_deref().and_then(sanitize_etag);
    Some(DiskMarketplaceCache {
        source_url: parsed.source_url,
        etag,
        fetched_at: parsed.fetched_at,
        registry: validated,
    })
}

fn resolve_local_base_at(
    cache_path: &Path,
    snapshot: &ValidatedRegistry,
    now: DateTime<Utc>,
) -> LocalBase {
    let Some(cache) = read_disk_cache_at(cache_path) else {
        return LocalBase::Snapshot;
    };
    let Some(cache_updated) = cache.registry.updated_at_dt() else {
        return LocalBase::Snapshot;
    };
    let Some(snap_updated) = snapshot.updated_at_dt() else {
        return LocalBase::Snapshot;
    };
    // 当显式提供了非空内置快照且其 updatedAt 新于本地陈旧缓存时，优先快照并忽略旧 ETag。
    if !snapshot.skills.is_empty() && snap_updated > cache_updated {
        return LocalBase::Snapshot;
    }
    let stale = match DateTime::parse_from_rfc3339(&cache.fetched_at) {
        Ok(dt) => is_cache_timestamp_stale(dt.with_timezone(&Utc), now),
        Err(_) => true,
    };
    LocalBase::Cache { cache, stale }
}

fn clear_disk_cache_at(data_root: &Path, cache_path: &Path, timeout: Duration) {
    if !cache_path.exists() {
        return;
    }
    let Ok(_lock) = NamedFileLock::lock_with_timeout_i18n(
        data_root,
        MARKETPLACE_LOCK_NAME,
        timeout,
        "skills.registryLockBusy",
        "marketplace cache busy",
    ) else {
        return;
    };
    let _ = fs::remove_file(cache_path);
}

#[derive(Clone)]
struct MemoryCatalogEntry {
    registry: ValidatedRegistry,
    fetched_at: DateTime<Utc>,
}

struct InFlightInstallGuard {
    set: Arc<std::sync::Mutex<HashSet<String>>>,
    item_id: String,
}

impl Drop for InFlightInstallGuard {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.item_id);
    }
}

pub struct SkillMarketplace {
    data_root: PathBuf,
    app_version: String,
    registry_urls: Vec<String>,
    snapshot: ValidatedRegistry,
    http: reqwest::Client,
    refresh_lock: tokio::sync::Mutex<()>,
    memory_catalog: std::sync::Mutex<Option<MemoryCatalogEntry>>,
    installing_items: Arc<std::sync::Mutex<HashSet<String>>>,
    #[cfg(test)]
    allow_loopback_http: bool,
}

impl SkillMarketplace {
    pub fn new(data_root: PathBuf, app_version: impl Into<String>) -> Self {
        Self::build(
            data_root,
            app_version.into(),
            default_registry_urls(),
            default_snapshot(),
            #[cfg(test)]
            false,
        )
    }

    fn build(
        data_root: PathBuf,
        app_version: String,
        registry_urls: Vec<String>,
        snapshot: ValidatedRegistry,
        #[cfg(test)] allow_loopback_http: bool,
    ) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("failed to build marketplace reqwest client");
        Self {
            data_root,
            app_version,
            registry_urls,
            snapshot,
            http,
            refresh_lock: tokio::sync::Mutex::new(()),
            memory_catalog: std::sync::Mutex::new(None),
            installing_items: Arc::new(std::sync::Mutex::new(HashSet::new())),
            #[cfg(test)]
            allow_loopback_http,
        }
    }

    fn cache_path(&self) -> PathBuf {
        self.data_root.join(MARKETPLACE_CACHE_FILE)
    }

    #[cfg(test)]
    fn read_disk_cache(&self) -> Option<DiskMarketplaceCache> {
        read_disk_cache_at(&self.cache_path())
    }

    async fn persist_disk_cache(&self, cache: DiskMarketplaceCache) {
        let data_root = self.data_root.clone();
        let cache_path = self.cache_path();
        let _ = tokio::task::spawn_blocking(move || -> Result<(), ()> {
            fs::create_dir_all(&data_root).map_err(|_| ())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&data_root, fs::Permissions::from_mode(0o700));
            }
            let _lock = NamedFileLock::lock_with_timeout_i18n(
                &data_root,
                MARKETPLACE_LOCK_NAME,
                MARKETPLACE_LOCK_TIMEOUT,
                "skills.registryLockBusy",
                "marketplace cache busy",
            )
            .map_err(|_| ())?;
            let text = serde_json::to_string_pretty(&cache).map_err(|_| ())?;
            let tmp = data_root.join(format!(".marketplace_cache.{}.tmp", Uuid::new_v4()));
            let write_res: std::io::Result<()> = (|| {
                let mut opts = fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let mut f = opts.open(&tmp)?;
                f.write_all(text.as_bytes())?;
                f.sync_all()?;
                Ok(())
            })();
            if write_res.is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(());
            }
            if fs::rename(&tmp, &cache_path).is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(());
            }
            Ok(())
        })
        .await;
    }

    async fn clear_disk_cache(&self) {
        let data_root = self.data_root.clone();
        let cache_path = self.cache_path();
        let _ = tokio::task::spawn_blocking(move || {
            clear_disk_cache_at(&data_root, &cache_path, MARKETPLACE_LOCK_TIMEOUT);
        })
        .await;
    }

    async fn resolve_local_base_async(&self, now: DateTime<Utc>) -> LocalBase {
        let cache_path = self.cache_path();
        let snapshot = self.snapshot.clone();
        tokio::task::spawn_blocking(move || resolve_local_base_at(&cache_path, &snapshot, now))
            .await
            .unwrap_or(LocalBase::Snapshot)
    }

    fn remember_catalog(&self, registry: &ValidatedRegistry, fetched_at: DateTime<Utc>) {
        *self
            .memory_catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(MemoryCatalogEntry {
            registry: registry.clone(),
            fetched_at,
        });
    }

    /// 仅当内存目录为空/已过期，或新缓存的 `fetched_at` 严格新于当前内存条目时才更新，
    /// 避免不持 `refresh_lock` 的 `Cached`/`Auto` 请求用旧缓存覆盖并发 `Refresh` 的最新目录。
    fn remember_catalog_if_newer(&self, registry: &ValidatedRegistry, fetched_at: DateTime<Utc>) {
        let now = Utc::now();
        let mut guard = self
            .memory_catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let should_replace = match guard.as_ref() {
            None => true,
            Some(existing) => {
                is_cache_timestamp_stale(existing.fetched_at, now)
                    || fetched_at > existing.fetched_at
            }
        };
        if should_replace {
            *guard = Some(MemoryCatalogEntry {
                registry: registry.clone(),
                fetched_at,
            });
        }
    }

    fn clear_memory_catalog(&self) {
        *self
            .memory_catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn lookup_memory_catalog(&self, now: DateTime<Utc>) -> Option<ValidatedRegistry> {
        let mut guard = self
            .memory_catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.as_ref()?;
        if is_cache_timestamp_stale(entry.fetched_at, now) {
            *guard = None;
            return None;
        }
        Some(entry.registry.clone())
    }

    async fn empty_failure_response(
        &self,
        warning: MarketplaceWarningCode,
    ) -> MarketplaceCatalogResponse {
        // 拉取远程清单失败时不做任何本地回退：清空失效磁盘缓存与内存可信目录，直接展示空列表。
        self.clear_disk_cache().await;
        self.clear_memory_catalog();
        MarketplaceCatalogResponse {
            items: Vec::new(),
            source: "remote".to_string(),
            updated_at: String::new(),
            fetched_at: None,
            stale: true,
            warning_code: Some(warning),
        }
    }

    fn response_from_base(
        &self,
        base: &LocalBase,
        stale_override: Option<bool>,
        warning_code: Option<MarketplaceWarningCode>,
    ) -> MarketplaceCatalogResponse {
        match base {
            LocalBase::Cache {
                cache,
                stale: false,
            } => {
                let fetched_at = DateTime::parse_from_rfc3339(&cache.fetched_at)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                self.remember_catalog_if_newer(&cache.registry, fetched_at);
                MarketplaceCatalogResponse {
                    items: cache.registry.skills.clone(),
                    source: "cache".to_string(),
                    updated_at: cache.registry.updated_at.clone(),
                    fetched_at: Some(cache.fetched_at.clone()),
                    stale: stale_override.unwrap_or(false),
                    warning_code,
                }
            }
            // 无新鲜缓存（过期、损坏、时钟回拨或首次启动）不展示旧缓存数据，
            // 且绝不将空快照/过期状态写入 memory_catalog，避免覆盖并发 Refresh 或屏蔽跨进程新缓存。
            LocalBase::Cache { stale: true, .. } | LocalBase::Snapshot => {
                MarketplaceCatalogResponse {
                    items: self.snapshot.skills.clone(),
                    source: "snapshot".to_string(),
                    updated_at: if self.snapshot.skills.is_empty() {
                        String::new()
                    } else {
                        self.snapshot.updated_at.clone()
                    },
                    fetched_at: None,
                    stale: stale_override.unwrap_or(true),
                    warning_code,
                }
            }
        }
    }

    fn is_allowed_registry_url(&self, raw: &str) -> bool {
        let Ok(url) = Url::parse(raw) else {
            return false;
        };
        if !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        if url.scheme() == "https" {
            return url.host_str().is_some_and(|h| !h.is_empty());
        }
        #[cfg(test)]
        if self.allow_loopback_http
            && url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        {
            return true;
        }
        false
    }

    pub async fn list(
        &self,
        mode: MarketplaceListMode,
    ) -> Result<MarketplaceCatalogResponse, AppError> {
        let now = Utc::now();
        match mode {
            MarketplaceListMode::Cached => {
                let base = self.resolve_local_base_async(now).await;
                Ok(self.response_from_base(&base, None, None))
            }
            MarketplaceListMode::Auto => {
                let base = self.resolve_local_base_async(now).await;
                if matches!(base, LocalBase::Cache { stale: false, .. }) {
                    return Ok(self.response_from_base(&base, Some(false), None));
                }
                Ok(self.refresh_internal(false).await)
            }
            MarketplaceListMode::Refresh => Ok(self.refresh_internal(true).await),
        }
    }

    async fn refresh_internal(&self, force: bool) -> MarketplaceCatalogResponse {
        let _refresh_guard = self.refresh_lock.lock().await;
        let now = Utc::now();
        let base = self.resolve_local_base_async(now).await;
        // Singleflight：非强制刷新时，若等待锁期间已有其他请求完成刷新，直接复用最新缓存。
        if !force && matches!(base, LocalBase::Cache { stale: false, .. }) {
            return self.response_from_base(&base, Some(false), None);
        }

        let mut worst_failure: Option<FetchFailureKind> = None;
        let mut record_failure = |kind: FetchFailureKind| {
            let replace = worst_failure.is_none_or(|prev| kind.severity() > prev.severity());
            if replace {
                worst_failure = Some(kind);
            }
        };

        if self.registry_urls.is_empty() {
            let warning = FetchFailureKind::Offline.into_warning();
            return self.empty_failure_response(warning).await;
        }

        for url in &self.registry_urls {
            if !self.is_allowed_registry_url(url) {
                record_failure(FetchFailureKind::FetchFailed);
                continue;
            }
            let matching_cache_etag = match &base {
                LocalBase::Cache { cache, .. } if cache.source_url == *url => {
                    cache.etag.as_deref().and_then(sanitize_etag)
                }
                _ => None,
            };

            let mut req = self
                .http
                .get(url)
                .header(USER_AGENT, format!("Collate/{}", self.app_version))
                .header(ACCEPT, "application/json");
            if let Some(ref etag) = matching_cache_etag {
                req = req.header(IF_NONE_MATCH, etag);
            }

            let mut resp = match req.send().await {
                Ok(r) => r,
                Err(_) => {
                    record_failure(FetchFailureKind::Offline);
                    continue;
                }
            };

            if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
                if matching_cache_etag.is_some()
                    && let LocalBase::Cache { mut cache, .. } = base
                {
                    let fetched_at_dt = Utc::now();
                    let fetched_at = fetched_at_dt.to_rfc3339();
                    cache.fetched_at = fetched_at.clone();
                    if let Some(next_etag) = resp
                        .headers()
                        .get(ETAG)
                        .and_then(|v| v.to_str().ok())
                        .and_then(sanitize_etag)
                    {
                        cache.etag = Some(next_etag);
                    }
                    self.persist_disk_cache(cache.clone()).await;
                    self.remember_catalog(&cache.registry, fetched_at_dt);
                    return MarketplaceCatalogResponse {
                        items: cache.registry.skills,
                        source: "cache".to_string(),
                        updated_at: cache.registry.updated_at,
                        fetched_at: Some(fetched_at),
                        stale: false,
                        warning_code: None,
                    };
                }
                record_failure(FetchFailureKind::FetchFailed);
                continue;
            }

            if !resp.status().is_success() {
                record_failure(FetchFailureKind::FetchFailed);
                continue;
            }

            let mut body = Vec::new();
            let mut body_err: Option<FetchFailureKind> = None;
            loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        if body.len().saturating_add(chunk.len()) > MAX_REGISTRY_BYTES {
                            body_err = Some(FetchFailureKind::InvalidRemote);
                            break;
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(_) => {
                        body_err = Some(FetchFailureKind::Offline);
                        break;
                    }
                }
            }
            if let Some(kind) = body_err {
                record_failure(kind);
                continue;
            }

            match validate_registry_bytes(&body) {
                Ok(validated) => {
                    let fetched_at_dt = Utc::now();
                    let fetched_at = fetched_at_dt.to_rfc3339();
                    let etag = resp
                        .headers()
                        .get(ETAG)
                        .and_then(|v| v.to_str().ok())
                        .and_then(sanitize_etag);
                    let disk_cache = DiskMarketplaceCache {
                        source_url: url.clone(),
                        etag,
                        fetched_at: fetched_at.clone(),
                        registry: validated.clone(),
                    };
                    self.persist_disk_cache(disk_cache).await;
                    self.remember_catalog(&validated, fetched_at_dt);
                    return MarketplaceCatalogResponse {
                        items: validated.skills,
                        source: "remote".to_string(),
                        updated_at: validated.updated_at,
                        fetched_at: Some(fetched_at),
                        stale: false,
                        warning_code: None,
                    };
                }
                Err(RegistryParseError::SchemaUnsupported) => {
                    record_failure(FetchFailureKind::SchemaUnsupported);
                }
                Err(RegistryParseError::Invalid) => {
                    record_failure(FetchFailureKind::InvalidRemote);
                }
            }
        }

        let warning = worst_failure
            .unwrap_or(FetchFailureKind::Offline)
            .into_warning();
        self.empty_failure_response(warning).await
    }

    /// 查询当前新鲜可信目录（内存目录或未过期的本地缓存）中指定精选条目的能力与版本提示，
    /// 不回退到可能陈旧的内置快照，供 `skills.pull` 在校验版本/提交一致后同步刷新 `caps`。
    pub async fn lookup_item_pull_caps_async(&self, item_id: &str) -> CatalogPullLookup {
        let trimmed = item_id.trim();
        if trimmed.is_empty() {
            return CatalogPullLookup::Unavailable;
        }
        let now = Utc::now();
        let fresh_skills = if let Some(reg) = self.lookup_memory_catalog(now) {
            Some(reg.skills)
        } else {
            match self.resolve_local_base_async(now).await {
                LocalBase::Cache {
                    cache,
                    stale: false,
                } => Some(cache.registry.skills),
                LocalBase::Cache { stale: true, .. } | LocalBase::Snapshot => None,
            }
        };
        let Some(skills) = fresh_skills else {
            return CatalogPullLookup::Unavailable;
        };
        let Some(item) = skills.into_iter().find(|it| it.id == trimmed) else {
            return CatalogPullLookup::NotInCatalog;
        };
        let expected_commit_sha = item
            .commit_sha
            .clone()
            .or_else(|| is_full_commit_sha(&item.git_ref).then(|| item.git_ref.clone()));
        CatalogPullLookup::Found(CatalogPullHint {
            caps: item.caps,
            expected_commit_sha,
            git_ref: item.git_ref,
            catalog_version: item.version,
        })
    }

    /// 仅从当前生效的单一权威目录查找条目，禁止跨层穿透，确保已下架、过期或拉取失败的技能无法回退旧快照/过期缓存。
    async fn lookup_trusted_item_async(&self, item_id: &str) -> Option<MarketplaceSkillItem> {
        let now = Utc::now();
        if let Some(reg) = self.lookup_memory_catalog(now) {
            return reg.skills.into_iter().find(|it| it.id == item_id);
        }
        match self.resolve_local_base_async(now).await {
            LocalBase::Cache {
                cache,
                stale: false,
            } => cache
                .registry
                .skills
                .into_iter()
                .find(|it| it.id == item_id),
            LocalBase::Cache { stale: true, .. } | LocalBase::Snapshot => self
                .snapshot
                .skills
                .iter()
                .find(|it| it.id == item_id)
                .cloned(),
        }
    }

    #[cfg(test)]
    fn lookup_trusted_item_at(
        &self,
        item_id: &str,
        now: DateTime<Utc>,
    ) -> Option<MarketplaceSkillItem> {
        if let Some(reg) = self.lookup_memory_catalog(now) {
            return reg.skills.into_iter().find(|it| it.id == item_id);
        }
        match resolve_local_base_at(&self.cache_path(), &self.snapshot, now) {
            LocalBase::Cache {
                cache,
                stale: false,
            } => cache
                .registry
                .skills
                .into_iter()
                .find(|it| it.id == item_id),
            LocalBase::Cache { stale: true, .. } | LocalBase::Snapshot => self
                .snapshot
                .skills
                .iter()
                .find(|it| it.id == item_id)
                .cloned(),
        }
    }

    #[cfg(test)]
    fn lookup_trusted_item(&self, item_id: &str) -> Option<MarketplaceSkillItem> {
        self.lookup_trusted_item_at(item_id, Utc::now())
    }

    pub async fn install_item(
        &self,
        item_id: &str,
        skills: &SkillStore,
        git_bin: Option<&Path>,
    ) -> Result<Skill, AppError> {
        let trimmed_id = item_id.trim();
        if trimmed_id.is_empty() {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.marketplaceItemNotFound",
                &[],
            ));
        }

        {
            let mut inflight = self
                .installing_items
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !inflight.insert(trimmed_id.to_string()) {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "skills.marketplaceAlreadyInstalling",
                    &[],
                ));
            }
        }
        let _inflight_guard = InFlightInstallGuard {
            set: Arc::clone(&self.installing_items),
            item_id: trimmed_id.to_string(),
        };

        let item = self
            .lookup_trusted_item_async(trimmed_id)
            .await
            .ok_or_else(|| {
                collate_error("INVALID_ARGUMENT", "skills.marketplaceItemNotFound", &[])
            })?;

        if let Some(min_ver) = item.min_app_version.as_deref()
            && semver_newer(min_ver, &self.app_version)
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.marketplaceRequiresNewerApp",
                &[("version", min_ver)],
            ));
        }

        // 网络克隆前通过 spawn_blocking 做注册表健康与防重预检，既不阻塞 Tokio 工作线程，
        // 也避免损坏注册表或已安装条目浪费网络耗时。
        let existing = skills.list_async().await?;
        let target_identity = normalize_git_identity(&item.git_url, item.subpath.as_deref());
        let already_installed = existing.iter().any(|s| {
            s.catalog_id.as_deref() == Some(item.id.as_str())
                || (target_identity.is_some()
                    && s.git_url
                        .as_deref()
                        .and_then(|u| normalize_git_identity(u, s.subpath.as_deref()))
                        == target_identity)
        });
        if already_installed {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.marketplaceAlreadyInstalled",
                &[],
            ));
        }

        let locale = current_locale();
        let fallback_name = resolve_localized_text(&item.name, locale);
        let fallback_description = resolve_localized_text(&item.description, locale);
        let expected_commit_sha = item
            .commit_sha
            .as_deref()
            .or_else(|| is_full_commit_sha(&item.git_ref).then_some(item.git_ref.as_str()));

        skills
            .import_git_with_options(GitImportOptions {
                git_url: &item.git_url,
                git_ref: Some(&item.git_ref),
                subpath: item.subpath.as_deref(),
                expected_commit_sha,
                strict_subpath: true,
                https_only_protocol: true,
                origin: item.homepage.as_deref(),
                catalog_id: Some(&item.id),
                catalog_tier: Some(&item.tier),
                catalog_version: item.version.as_deref(),
                catalog_caps: Some(&item.caps),
                fallback_name: fallback_name.as_deref(),
                fallback_description: fallback_description.as_deref(),
                dedup_by_catalog: true,
                git_bin,
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn sample_registry_json(updated_at: &str, id: &str, min_ver: Option<&str>) -> String {
        let mut skill = json!({
            "id": id,
            "tier": if id.starts_with("official/") { "official" } else { "community" },
            "version": "1.0.0",
            "name": { "zh-CN": "测试技能", "en": "Test Skill" },
            "description": { "zh-CN": "测试描述", "en": "Test description" },
            "author": "Collate",
            "license": "MIT",
            "tags": ["security"],
            "gitUrl": "https://github.com/DashingMonkey/collate-skills",
            "gitRef": if id.starts_with("official/") { "main" } else { "v1.0.0" },
            "subpath": "skills/test-skill",
            "homepage": "https://github.com/DashingMonkey/collate-skills/tree/main/skills/test-skill",
            "caps": ["readonly"],
            "requires": []
        });
        if !id.starts_with("official/") {
            skill["commitSha"] = json!("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678");
        }
        if let Some(v) = min_ver {
            skill["minAppVersion"] = json!(v);
        }
        json!({
            "schemaVersion": 1,
            "updatedAt": updated_at,
            "skills": [skill]
        })
        .to_string()
    }

    async fn spawn_mock_http(
        responses: Vec<(&'static str, String, Vec<u8>)>,
    ) -> (String, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hits_bg = Arc::clone(&hits);
        let reqs_bg = Arc::clone(&requests);
        tokio::spawn(async move {
            for (status, extra_headers, body) in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                reqs_bg
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            }
        });
        (
            format!("http://127.0.0.1:{}/registry.json", addr.port()),
            hits,
            requests,
        )
    }

    #[test]
    fn validates_embedded_config_and_snapshot() {
        let urls = default_registry_urls();
        assert!(!urls.is_empty());
        assert!(urls.iter().all(|u| u.starts_with("https://")));
        let snap = default_snapshot();
        assert_eq!(snap.schema_version, 1);
        assert!(snap.skills.is_empty());
    }

    #[test]
    fn semver_newer_matches_expected_order() {
        assert!(semver_newer("1.5.0", "1.4.0"));
        assert!(semver_newer("2.0.0", "1.9.9"));
        assert!(!semver_newer("1.4.0", "1.4.0"));
        assert!(!semver_newer("1.3.9", "1.4.0"));
        // SemVer 2.0.0 预发布与构建元数据规则
        assert!(semver_newer("1.4.1", "1.4.1-rc.1"));
        assert!(!semver_newer("1.4.1-rc.1", "1.4.1"));
        assert!(!semver_newer("1.4.1", "1.4.2-beta.1"));
        assert!(semver_newer("1.4.2-beta.1", "1.4.1"));
        assert!(semver_newer("1.4.1-rc.10", "1.4.1-rc.2"));
        assert!(!semver_newer("1.4.1-rc.2", "1.4.1-rc.10"));
        assert!(semver_newer("1.4.1-beta", "1.4.1-alpha"));
        assert!(semver_newer("1.4.1-alpha.1", "1.4.1-alpha"));
        assert!(semver_newer("1.4.1-alpha.beta", "1.4.1-alpha.1"));
        assert!(!semver_newer("1.4.0", "1.4.0+build.1"));
        assert!(!semver_newer("1.4.0+build.2", "1.4.0"));
        assert!(!semver_newer("invalid", "1.4.0"));
        assert!(is_valid_semver("1.4.0"));
        assert!(!is_valid_semver("v1.4.0"));
    }

    #[test]
    fn in_flight_guard_releases_synchronously_without_tokio_runtime() {
        let set = Arc::new(std::sync::Mutex::new(HashSet::new()));
        set.lock().unwrap().insert("official/test".to_string());
        {
            let _guard = InFlightInstallGuard {
                set: Arc::clone(&set),
                item_id: "official/test".to_string(),
            };
            assert!(set.lock().unwrap().contains("official/test"));
        }
        assert!(!set.lock().unwrap().contains("official/test"));
    }

    #[test]
    fn strict_validator_drops_unsafe_and_duplicate_entries() {
        let payload = json!({
            "schemaVersion": 1,
            "updatedAt": "2026-12-13T00:00:00Z",
            "skills": [
                {
                    "id": "official/valid-one",
                    "tier": "official",
                    "name": { "en": "Valid One" },
                    "description": { "en": "Good item" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security", "SECURITY"],
                    "gitUrl": "https://github.com/DashingMonkey/collate-skills",
                    "gitRef": "main",
                    "subpath": "skills/valid-one",
                    "caps": ["readonly", "unknown"],
                    "requires": []
                },
                // 重复 (gitUrl, subpath) 归一化身份，必须丢弃
                {
                    "id": "official/dup-identity",
                    "tier": "official",
                    "name": { "en": "Dup" },
                    "description": { "en": "Dup" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://GITHUB.COM/DashingMonkey/collate-skills",
                    "gitRef": "main",
                    "subpath": "skills/valid-one/",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 绝对路径 subpath 拒绝
                {
                    "id": "official/abs-subpath",
                    "tier": "official",
                    "name": { "en": "Abs" },
                    "description": { "en": "Abs" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other-abs",
                    "gitRef": "main",
                    "subpath": "/skills/abs",
                    "caps": ["readonly"],
                    "requires": []
                },
                // HTTP 协议拒绝
                {
                    "id": "official/bad-http",
                    "tier": "official",
                    "name": { "en": "Bad" },
                    "description": { "en": "Bad" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "http://github.com/DashingMonkey/collate-skills",
                    "gitRef": "main",
                    "caps": ["readonly"],
                    "requires": []
                },
                // SSH 协议拒绝
                {
                    "id": "official/bad-ssh",
                    "tier": "official",
                    "name": { "en": "Bad" },
                    "description": { "en": "Bad" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "git@github.com:DashingMonkey/collate-skills.git",
                    "gitRef": "main",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 社区浮动分支 main 拒绝
                {
                    "id": "community/floating-branch",
                    "tier": "community",
                    "name": { "en": "Floating" },
                    "description": { "en": "Floating" },
                    "author": "someone",
                    "license": "MIT",
                    "tags": ["frontend"],
                    "gitUrl": "https://github.com/someone/repo",
                    "gitRef": "main",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 社区未提供 commitSha 且 gitRef 非 40 位 SHA（包括普通分支 develop 或可变 tag）必须拒绝
                {
                    "id": "community/unpinned-tag",
                    "tier": "community",
                    "name": { "en": "Unpinned Tag" },
                    "description": { "en": "Missing SHA" },
                    "author": "someone",
                    "license": "MIT",
                    "tags": ["frontend"],
                    "gitUrl": "https://github.com/someone/unpinned-tag",
                    "gitRef": "v1.0.0",
                    "caps": ["readonly"],
                    "requires": []
                },
                {
                    "id": "community/unpinned-develop",
                    "tier": "community",
                    "name": { "en": "Unpinned Develop" },
                    "description": { "en": "Branch without SHA" },
                    "author": "someone",
                    "license": "MIT",
                    "tags": ["frontend"],
                    "gitUrl": "https://github.com/someone/unpinned-dev",
                    "gitRef": "develop",
                    "caps": ["readonly"],
                    "requires": []
                },
                // refs/heads/* 视为浮动引用，禁止与 commitSha 组合
                {
                    "id": "community/refs-heads-with-sha",
                    "tier": "community",
                    "name": { "en": "Refs Heads" },
                    "description": { "en": "Floating full ref" },
                    "author": "someone",
                    "license": "MIT",
                    "tags": ["frontend"],
                    "gitUrl": "https://github.com/someone/refs-heads",
                    "gitRef": "refs/heads/main",
                    "commitSha": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 社区直接将 40 位 SHA 作为 gitRef（无显式 commitSha）允许通过
                {
                    "id": "community/direct-sha-ref",
                    "tier": "community",
                    "name": { "en": "Direct SHA Ref" },
                    "description": { "en": "Pinned via gitRef" },
                    "author": "bob",
                    "license": "MIT",
                    "tags": ["rust"],
                    "gitUrl": "https://github.com/bob/rust-skill",
                    "gitRef": "4444444444444444444444444444444444444444",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 路径穿越 subpath 拒绝
                {
                    "id": "official/bad-subpath",
                    "tier": "official",
                    "name": { "en": "Bad" },
                    "description": { "en": "Bad" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other",
                    "gitRef": "main",
                    "subpath": "../escape",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 前缀与 tier 不一致拒绝
                {
                    "id": "community/wrong-tier",
                    "tier": "official",
                    "name": { "en": "Wrong" },
                    "description": { "en": "Wrong" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other2",
                    "gitRef": "v1.0.0",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 超长名称拒绝
                {
                    "id": "official/too-long-name",
                    "tier": "official",
                    "name": { "en": "a".repeat(81) },
                    "description": { "en": "Ok" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other3",
                    "gitRef": "main",
                    "caps": ["readonly"],
                    "requires": []
                },
                // 合法社区锁定版本条目保留
                {
                    "id": "community/good-pinned",
                    "tier": "community",
                    "version": "1.2.0",
                    "name": { "en": "Good Community" },
                    "description": { "en": "Pinned" },
                    "author": "alice",
                    "license": "Apache-2.0",
                    "tags": ["frontend", "typescript"],
                    "gitUrl": "https://github.com/alice/skills",
                    "gitRef": "v1.2.0",
                    "commitSha": "A1B2C3D4E5F60718293A4B5C6D7E8F9012345678",
                    "subpath": "skills/hooks",
                    "caps": ["readonly"],
                    "requires": ["eslint"]
                },
                // 官方浮动分支 main 搭配 commitSha 必须拒绝（避免分支推进后必然失配）
                {
                    "id": "official/floating-with-sha",
                    "tier": "official",
                    "name": { "en": "Floating SHA" },
                    "description": { "en": "Bad combo" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other4",
                    "gitRef": "main",
                    "commitSha": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
                    "caps": ["readonly"],
                    "requires": []
                },
                // gitRef 与 commitSha 均为 40 位 SHA 但互不一致必须拒绝
                {
                    "id": "official/mismatched-sha",
                    "tier": "official",
                    "name": { "en": "Mismatch SHA" },
                    "description": { "en": "Bad combo" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other5",
                    "gitRef": "1111111111111111111111111111111111111111",
                    "commitSha": "2222222222222222222222222222222222222222",
                    "caps": ["readonly"],
                    "requires": []
                },
                // homepage 含首尾空白必须拒绝（与 gitUrl 保持同一严格空白口径）
                {
                    "id": "official/whitespace-homepage",
                    "tier": "official",
                    "name": { "en": "Whitespace Homepage" },
                    "description": { "en": "Bad url" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other6",
                    "gitRef": "v1.0.0",
                    "homepage": " https://github.com/DashingMonkey/other6 ",
                    "caps": ["readonly"],
                    "requires": []
                },
                // gitRef 与 commitSha 均为同一 40 位 SHA（大小写不敏感）允许通过
                {
                    "id": "official/matching-sha",
                    "tier": "official",
                    "name": { "en": "Matching SHA" },
                    "description": { "en": "Consistent SHA" },
                    "author": "Collate",
                    "license": "MIT",
                    "tags": ["security"],
                    "gitUrl": "https://github.com/DashingMonkey/other7",
                    "gitRef": "3333333333333333333333333333333333333333",
                    "commitSha": "3333333333333333333333333333333333333333",
                    "caps": ["readonly"],
                    "requires": []
                }
            ]
        });

        let validated = validate_registry_bytes(payload.to_string().as_bytes()).unwrap();
        assert_eq!(validated.skills.len(), 4);
        assert_eq!(validated.skills[0].id, "official/valid-one");
        assert_eq!(validated.skills[0].tags, vec!["security"]);
        assert_eq!(validated.skills[0].caps, vec!["readonly"]);
        assert_eq!(validated.skills[1].id, "community/direct-sha-ref");
        assert_eq!(validated.skills[2].id, "community/good-pinned");
        assert_eq!(
            validated.skills[2].commit_sha.as_deref(),
            Some("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678")
        );
        assert_eq!(validated.skills[3].id, "official/matching-sha");

        // 原数组非空但所有条目非法时必须判为 Invalid，防止静默清空本地有效缓存
        let all_invalid = json!({
            "schemaVersion": 1,
            "updatedAt": "2026-12-13T00:00:00Z",
            "skills": [{ "id": "bad/id", "tier": "official" }]
        });
        assert_eq!(
            validate_registry_bytes(all_invalid.to_string().as_bytes()).unwrap_err(),
            RegistryParseError::Invalid
        );

        // 显式合法空列表仍然放行
        let explicit_empty = json!({
            "schemaVersion": 1,
            "updatedAt": "2026-12-13T00:00:00Z",
            "skills": []
        });
        assert!(
            validate_registry_bytes(explicit_empty.to_string().as_bytes())
                .unwrap()
                .skills
                .is_empty()
        );
    }

    #[tokio::test]
    async fn fetches_remote_writes_cache_and_renews_on_304() {
        let dir = tempdir().unwrap();
        let body = sample_registry_json("2026-12-14T00:00:00Z", "official/remote-item", None);
        let (url, hits, requests) = spawn_mock_http(vec![
            (
                "200 OK",
                "ETag: \"v1-etag\"\r\n".to_string(),
                body.into_bytes(),
            ),
            ("304 Not Modified", String::new(), Vec::new()),
        ])
        .await;

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![url],
            default_snapshot(),
            true,
        );

        let first = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(first.source, "remote");
        assert!(!first.stale);
        assert_eq!(first.warning_code, None);
        assert_eq!(first.items[0].id, "official/remote-item");

        // 缓存未过期时 auto 模式零网络开销
        let auto_cached = mp.list(MarketplaceListMode::Auto).await.unwrap();
        assert_eq!(auto_cached.source, "cache");
        assert!(!auto_cached.stale);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 手动 refresh 携带 If-None-Match 收到 304 后续期返回 cache
        let renewed = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(renewed.source, "cache");
        assert!(!renewed.stale);
        assert_eq!(renewed.warning_code, None);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let second_req = &requests.lock().unwrap()[1];
        assert!(
            second_req
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1-etag\"")
        );
    }

    #[tokio::test]
    async fn blocks_redirect_oversize_corrupt_and_clears_cache_on_errors() {
        let dir = tempdir().unwrap();
        let valid_body = sample_registry_json("2026-12-14T00:00:00Z", "official/cached-good", None);
        let schema_v2 = json!({
            "schemaVersion": 2,
            "updatedAt": "2026-12-15T00:00:00Z",
            "skills": []
        })
        .to_string();
        let all_invalid_body = json!({
            "schemaVersion": 1,
            "updatedAt": "2026-12-15T00:00:00Z",
            "skills": [
                {
                    "id": "official/broken-entry",
                    "tier": "official",
                    "gitUrl": "http://insecure.example/repo"
                }
            ]
        })
        .to_string();
        let oversize = vec![b' '; MAX_REGISTRY_BYTES + 16];

        let (url, _, _) = spawn_mock_http(vec![
            ("200 OK", String::new(), valid_body.into_bytes()),
            (
                "302 Found",
                "Location: https://evil.example/reg.json\r\n".to_string(),
                Vec::new(),
            ),
            ("200 OK", String::new(), oversize),
            ("200 OK", String::new(), b"{not-json".to_vec()),
            ("200 OK", String::new(), all_invalid_body.into_bytes()),
            ("200 OK", String::new(), schema_v2.into_bytes()),
        ])
        .await;

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![url],
            default_snapshot(),
            true,
        );

        let initial = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(initial.source, "remote");
        assert_eq!(initial.items.len(), 1);
        assert!(mp.read_disk_cache().is_some());

        // 302 重定向被拒 → 不回退本地缓存，直接清空目录与磁盘缓存并报 FetchFailed
        let redirected = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert!(redirected.items.is_empty());
        assert!(redirected.stale);
        assert_eq!(redirected.updated_at, "");
        assert_eq!(
            redirected.warning_code,
            Some(MarketplaceWarningCode::FetchFailed)
        );
        assert!(mp.read_disk_cache().is_none());
        assert!(mp.lookup_trusted_item("official/cached-good").is_none());

        // 超 1 MiB → 空列表 + InvalidRemote
        let big = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert!(big.items.is_empty());
        assert_eq!(
            big.warning_code,
            Some(MarketplaceWarningCode::InvalidRemote)
        );

        // 损坏 JSON → 空列表 + InvalidRemote
        let bad_json = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert!(bad_json.items.is_empty());
        assert_eq!(
            bad_json.warning_code,
            Some(MarketplaceWarningCode::InvalidRemote)
        );

        // 全员非法条目 → 空列表 + InvalidRemote
        let all_invalid = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert!(all_invalid.items.is_empty());
        assert_eq!(
            all_invalid.warning_code,
            Some(MarketplaceWarningCode::InvalidRemote)
        );

        // schemaVersion: 2 → 空列表 + SchemaUnsupported
        let v2 = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert!(v2.items.is_empty());
        assert_eq!(
            v2.warning_code,
            Some(MarketplaceWarningCode::SchemaUnsupported)
        );
    }

    #[tokio::test]
    async fn stale_or_corrupt_cache_returns_empty_and_fresh_cache_is_served() {
        let dir = tempdir().unwrap();
        // 新鲜有效磁盘缓存在 Cached 模式下可直接命中（不受空快照 updatedAt 影响）
        let fresh_cache = DiskMarketplaceCache {
            source_url: "https://example.invalid/registry.json".to_string(),
            etag: Some("\"fresh-etag\"".to_string()),
            fetched_at: Utc::now().to_rfc3339(),
            registry: validate_registry_bytes(
                sample_registry_json("2026-01-01T00:00:00Z", "official/fresh-cached", None)
                    .as_bytes(),
            )
            .unwrap(),
        };
        fs::write(
            dir.path().join(MARKETPLACE_CACHE_FILE),
            serde_json::to_string(&fresh_cache).unwrap(),
        )
        .unwrap();

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![],
            default_snapshot(),
            true,
        );
        let res = mp.list(MarketplaceListMode::Cached).await.unwrap();
        assert_eq!(res.source, "cache");
        assert!(!res.stale);
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].id, "official/fresh-cached");

        // 时钟回拨（fetched_at 落在未来）判 stale=true，Cached 模式不展示过期/可疑缓存，直接返回空列表
        let future_cache = DiskMarketplaceCache {
            source_url: "https://example.invalid/registry.json".to_string(),
            etag: Some("bad\r\netag".to_string()),
            fetched_at: (Utc::now() + ChronoDuration::hours(2)).to_rfc3339(),
            registry: validate_registry_bytes(
                sample_registry_json("2026-12-20T00:00:00Z", "official/future-cache", None)
                    .as_bytes(),
            )
            .unwrap(),
        };
        fs::write(
            dir.path().join(MARKETPLACE_CACHE_FILE),
            serde_json::to_string(&future_cache).unwrap(),
        )
        .unwrap();

        let rollback_res = mp.list(MarketplaceListMode::Cached).await.unwrap();
        assert!(rollback_res.stale);
        assert!(rollback_res.items.is_empty());
        assert_eq!(rollback_res.updated_at, "");
        // 非法 ETag 被清洗为 None
        assert_eq!(mp.read_disk_cache().unwrap().etag, None);

        // 损坏磁盘缓存静默返回空列表
        fs::write(dir.path().join(MARKETPLACE_CACHE_FILE), b"{corrupt").unwrap();
        let healed = mp.list(MarketplaceListMode::Cached).await.unwrap();
        assert!(healed.items.is_empty());
        assert!(healed.stale);
    }

    #[tokio::test]
    async fn multi_source_falls_back_to_secondary_and_offline_returns_empty() {
        let dir = tempdir().unwrap();
        let secondary_body =
            sample_registry_json("2026-12-15T00:00:00Z", "official/from-mirror", None);
        let (bad_url, _, _) = spawn_mock_http(vec![(
            "500 Internal Server Error",
            String::new(),
            Vec::new(),
        )])
        .await;
        let (good_url, _, _) =
            spawn_mock_http(vec![("200 OK", String::new(), secondary_body.into_bytes())]).await;

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![bad_url, good_url],
            default_snapshot(),
            true,
        );
        let res = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(res.source, "remote");
        assert_eq!(res.warning_code, None);
        assert_eq!(res.items[0].id, "official/from-mirror");

        // 全源不可达 → 直接返回空列表 + Offline，不做本地回退
        let dir2 = tempdir().unwrap();
        let offline_mp = SkillMarketplace::build(
            dir2.path().to_path_buf(),
            "1.4.0".to_string(),
            vec!["http://127.0.0.1:1/registry.json".to_string()],
            default_snapshot(),
            true,
        );
        let degraded = offline_mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert!(degraded.items.is_empty());
        assert!(degraded.stale);
        assert_eq!(degraded.updated_at, "");
        assert_eq!(degraded.warning_code, Some(MarketplaceWarningCode::Offline));
    }

    #[tokio::test]
    async fn install_rejects_incompatible_min_app_version_and_unknown_item() {
        let dir = tempdir().unwrap();
        let snap = validate_registry_bytes(
            sample_registry_json(
                "2026-12-13T00:00:00Z",
                "official/future-only",
                Some("2.0.0"),
            )
            .as_bytes(),
        )
        .unwrap();
        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![],
            snap,
            true,
        );
        let store = SkillStore::new(dir.path().to_path_buf());

        let err = mp
            .install_item("official/future-only", &store, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("skills.marketplaceRequiresNewerApp")
        );
        assert_eq!(
            err.params
                .as_ref()
                .and_then(|p| p.get("version"))
                .map(String::as_str),
            Some("2.0.0")
        );

        let missing = mp
            .install_item("official/does-not-exist", &store, None)
            .await
            .unwrap_err();
        assert_eq!(
            missing.i18n_key.as_deref(),
            Some("skills.marketplaceItemNotFound")
        );

        // 预发布版本客户端 1.4.1-rc.1 安装要求 1.4.1 的技能应被拒（与前端 SemVer 2.0.0 规则一致）
        let snap_141 = validate_registry_bytes(
            sample_registry_json("2026-12-13T00:00:00Z", "official/req-141", Some("1.4.1"))
                .as_bytes(),
        )
        .unwrap();
        let pre_mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.1-rc.1".to_string(),
            vec![],
            snap_141,
            true,
        );
        let pre_err = pre_mp
            .install_item("official/req-141", &store, None)
            .await
            .unwrap_err();
        assert_eq!(
            pre_err.i18n_key.as_deref(),
            Some("skills.marketplaceRequiresNewerApp")
        );
    }

    #[tokio::test]
    async fn lookup_trusted_item_blocks_removed_items_and_respects_snapshot_precedence() {
        // 1. 远端刷新下架了内置快照中的旧条目后，install_item 不得穿透回退到内置快照。
        let dir = tempdir().unwrap();
        let snap = validate_registry_bytes(
            sample_registry_json("2026-12-13T00:00:00Z", "official/revoked-skill", None).as_bytes(),
        )
        .unwrap();
        let remote_body =
            sample_registry_json("2026-12-14T00:00:00Z", "official/active-skill", None);
        let (url, _, _) =
            spawn_mock_http(vec![("200 OK", String::new(), remote_body.into_bytes())]).await;
        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![url],
            snap,
            true,
        );
        let refreshed = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(refreshed.items.len(), 1);
        assert_eq!(refreshed.items[0].id, "official/active-skill");
        assert!(mp.lookup_trusted_item("official/revoked-skill").is_none());

        let store = SkillStore::new(dir.path().to_path_buf());
        let err = mp
            .install_item("official/revoked-skill", &store, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("skills.marketplaceItemNotFound")
        );

        // 2. 冷启动未调 list() 时，若内置快照 updatedAt 新于磁盘旧缓存，
        // lookup_trusted_item 必须仅查胜出的内置快照，不能命中旧缓存或过期元数据。
        let dir2 = tempdir().unwrap();
        let old_cache = DiskMarketplaceCache {
            source_url: "https://example.invalid/registry.json".to_string(),
            etag: None,
            fetched_at: Utc::now().to_rfc3339(),
            registry: validate_registry_bytes(
                sample_registry_json("2026-01-01T00:00:00Z", "official/old-only", None).as_bytes(),
            )
            .unwrap(),
        };
        fs::write(
            dir2.path().join(MARKETPLACE_CACHE_FILE),
            serde_json::to_string(&old_cache).unwrap(),
        )
        .unwrap();

        let newer_snap = validate_registry_bytes(
            sample_registry_json("2026-12-13T00:00:00Z", "official/snap-new", None).as_bytes(),
        )
        .unwrap();
        let cold_mp = SkillMarketplace::build(
            dir2.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![],
            newer_snap,
            true,
        );
        assert!(cold_mp.lookup_trusted_item("official/old-only").is_none());
        assert_eq!(
            cold_mp
                .lookup_trusted_item("official/snap-new")
                .map(|it| it.id)
                .as_deref(),
            Some("official/snap-new")
        );
    }

    #[test]
    fn clear_disk_cache_skips_deletion_when_lock_is_held() {
        let dir = tempdir().unwrap();
        let cache_path = dir.path().join(MARKETPLACE_CACHE_FILE);
        fs::write(&cache_path, b"{\"fresh\":true}").unwrap();

        let holder = NamedFileLock::try_lock(dir.path(), MARKETPLACE_LOCK_NAME)
            .unwrap()
            .expect("lock should be acquired");
        clear_disk_cache_at(dir.path(), &cache_path, Duration::from_millis(40));
        assert!(
            cache_path.exists(),
            "clear_disk_cache must not delete cache file when lock times out"
        );

        drop(holder);
        clear_disk_cache_at(dir.path(), &cache_path, Duration::from_millis(200));
        assert!(
            !cache_path.exists(),
            "clear_disk_cache should delete cache file once lock is free"
        );
    }

    #[tokio::test]
    async fn memory_catalog_expires_after_ttl_and_reloads_fresh_disk_cache() {
        let dir = tempdir().unwrap();
        let body = sample_registry_json("2026-12-14T00:00:00Z", "official/mem-old", None);
        let (url, _, _) = spawn_mock_http(vec![("200 OK", String::new(), body.into_bytes())]).await;

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![url],
            default_snapshot(),
            true,
        );
        let first = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(first.items[0].id, "official/mem-old");
        assert!(mp.lookup_trusted_item("official/mem-old").is_some());

        // 超过 6 小时 TTL 后，内存目录和旧磁盘缓存均过期，不再命中过期条目
        let after_ttl = Utc::now() + ChronoDuration::seconds(CACHE_TTL_SECS + 10);
        assert!(
            mp.lookup_trusted_item_at("official/mem-old", after_ttl)
                .is_none()
        );

        // 若另一进程此时刷新了磁盘缓存，TTL 失效后应能重新从新鲜磁盘缓存命中新条目
        let newer_cache = DiskMarketplaceCache {
            source_url: "https://example.invalid/registry.json".to_string(),
            etag: None,
            fetched_at: (after_ttl - ChronoDuration::minutes(5)).to_rfc3339(),
            registry: validate_registry_bytes(
                sample_registry_json("2026-12-15T00:00:00Z", "official/disk-new", None).as_bytes(),
            )
            .unwrap(),
        };
        fs::write(
            dir.path().join(MARKETPLACE_CACHE_FILE),
            serde_json::to_string(&newer_cache).unwrap(),
        )
        .unwrap();

        assert_eq!(
            mp.lookup_trusted_item_at("official/disk-new", after_ttl)
                .map(|it| it.id)
                .as_deref(),
            Some("official/disk-new")
        );
    }

    #[tokio::test]
    async fn stale_cached_response_does_not_clobber_newer_memory_catalog() {
        let dir = tempdir().unwrap();
        let remote_body =
            sample_registry_json("2026-12-15T00:00:00Z", "official/fresh-remote", None);
        let (url, _, _) =
            spawn_mock_http(vec![("200 OK", String::new(), remote_body.into_bytes())]).await;

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![url],
            default_snapshot(),
            true,
        );

        // 1. 冷启动 Cached 命中空快照时不得写入 memory_catalog，以免屏蔽其他进程刚刷新的磁盘缓存。
        let initial_cached = mp.list(MarketplaceListMode::Cached).await.unwrap();
        assert!(initial_cached.items.is_empty());

        let cross_proc_cache = DiskMarketplaceCache {
            source_url: "https://example.invalid/registry.json".to_string(),
            etag: None,
            fetched_at: (Utc::now() - ChronoDuration::minutes(1)).to_rfc3339(),
            registry: validate_registry_bytes(
                sample_registry_json("2026-12-14T00:00:00Z", "official/from-other-proc", None)
                    .as_bytes(),
            )
            .unwrap(),
        };
        fs::write(
            dir.path().join(MARKETPLACE_CACHE_FILE),
            serde_json::to_string(&cross_proc_cache).unwrap(),
        )
        .unwrap();
        assert_eq!(
            mp.lookup_trusted_item("official/from-other-proc")
                .map(|it| it.id)
                .as_deref(),
            Some("official/from-other-proc")
        );

        // 2. Refresh 写入最新远端目录后，后到达的空快照或较旧磁盘缓存响应均不得覆盖 memory_catalog。
        let refreshed = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        assert_eq!(refreshed.items[0].id, "official/fresh-remote");

        let late_snapshot_resp = mp.response_from_base(&LocalBase::Snapshot, None, None);
        assert!(late_snapshot_resp.items.is_empty());
        assert_eq!(
            mp.lookup_trusted_item("official/fresh-remote")
                .map(|it| it.id)
                .as_deref(),
            Some("official/fresh-remote")
        );

        let late_older_cache = LocalBase::Cache {
            cache: cross_proc_cache,
            stale: false,
        };
        let _ = mp.response_from_base(&late_older_cache, None, None);
        assert_eq!(
            mp.lookup_trusted_item("official/fresh-remote")
                .map(|it| it.id)
                .as_deref(),
            Some("official/fresh-remote")
        );
    }

    #[tokio::test]
    async fn lookup_item_pull_caps_uses_fresh_catalog_only() {
        let dir = tempdir().unwrap();
        let snapshot = validate_registry_bytes(
            sample_registry_json("2026-12-01T00:00:00Z", "community/snap-only", None).as_bytes(),
        )
        .unwrap();
        let remote_body =
            sample_registry_json("2026-12-16T00:00:00Z", "community/fresh-item", None);
        let (url, _, _) =
            spawn_mock_http(vec![("200 OK", String::new(), remote_body.into_bytes())]).await;

        let mp = SkillMarketplace::build(
            dir.path().to_path_buf(),
            "1.4.0".to_string(),
            vec![url],
            snapshot,
            true,
        );

        // 冷启动仅内置快照时必须返回 Unavailable，不能用陈旧快照覆盖已安装记录的 caps。
        assert_eq!(
            mp.lookup_item_pull_caps_async("community/snap-only").await,
            CatalogPullLookup::Unavailable
        );

        // 刷新远端目录后：命中项返回 Found（带 commitSha 与 caps），未命中项返回 NotInCatalog。
        let _ = mp.list(MarketplaceListMode::Refresh).await.unwrap();
        match mp.lookup_item_pull_caps_async("community/fresh-item").await {
            CatalogPullLookup::Found(hint) => {
                assert_eq!(hint.caps, vec!["readonly".to_string()]);
                assert_eq!(
                    hint.expected_commit_sha.as_deref(),
                    Some("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678")
                );
                assert_eq!(hint.catalog_version.as_deref(), Some("1.0.0"));
            }
            other => panic!("expected Found, got {other:?}"),
        }
        assert_eq!(
            mp.lookup_item_pull_caps_async("community/snap-only").await,
            CatalogPullLookup::NotInCatalog
        );
    }
}
