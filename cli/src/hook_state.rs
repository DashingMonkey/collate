use collate_core::{
    git::Git,
    lease::NamedFileLock,
    util::{digest, os, safe_relative},
};
use collate_engine::{
    config::ReviewDepth,
    findings::{FailOnThreshold, normalize_repo_rel_path},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

const HOOK_STATE_DIR: &str = "hook-state";
const MAX_PASSED_FINGERPRINTS: usize = 32;
const MAX_SHARED_PASS_ENTRIES: usize = 32;
const MAX_BASELINE_HASH_BYTES: u64 = 16 * 1024 * 1024;
/// PostToolUse/PreToolUse 等 5s 超时钩子的快速基线扫描总读取上限（超限时自动降级为 mtime+len 元数据，绝不卡死）。
const MAX_FAST_BASELINE_TOTAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FAST_BASELINE_HASHED_FILES: usize = 128;
const MAX_FAST_BASELINE_ELAPSED: Duration = Duration::from_millis(500);
const HOOK_STATE_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileBaseline {
    pub mtime_nanos: Option<u128>,
    pub len: u64,
    pub content_hash: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHookState {
    pub session_id: String,
    pub common_dir_identity: String,
    #[serde(default)]
    pub turn_edited: bool,
    #[serde(default)]
    pub turn_bash_ran: bool,
    #[serde(default)]
    pub baseline_initialized: bool,
    /// 若会话首个工具事件为执行后的 Bash/Shell（事前尚未初始化基线），标记此位防止首次 Shell 修改被当作历史脏区漏审。
    #[serde(default)]
    pub baseline_seeded_after_bash: bool,
    #[serde(default)]
    pub session_touched_paths: HashSet<String>,
    #[serde(default)]
    pub baseline_files: BTreeMap<String, FileBaseline>,
    #[serde(default)]
    pub passed_fingerprints: Vec<String>,
    #[serde(default)]
    pub last_blocked_fingerprint: Option<String>,
    #[serde(default)]
    pub block_count: u32,
    #[serde(default)]
    pub untrusted_hint_shown: bool,
    #[serde(default)]
    pub updated_at: String,
}

impl SessionHookState {
    pub fn record_passed(&mut self, fingerprint: String) {
        if !self.passed_fingerprints.contains(&fingerprint) {
            self.passed_fingerprints.push(fingerprint);
            if self.passed_fingerprints.len() > MAX_PASSED_FINGERPRINTS {
                let excess = self.passed_fingerprints.len() - MAX_PASSED_FINGERPRINTS;
                self.passed_fingerprints.drain(0..excess);
            }
        }
        self.block_count = 0;
        self.last_blocked_fingerprint = None;
    }

    pub fn has_passed(&self, fingerprint: &str) -> bool {
        self.passed_fingerprints.iter().any(|f| f == fingerprint)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedPassEntry {
    /// 兼容旧版单哈希摘要。
    #[serde(default)]
    pub content_hash: String,
    /// 审查时的 HEAD OID（无提交仓库为 `"UNBORN"`）。
    #[serde(default)]
    pub head_oid: String,
    /// 本次通过审查实际覆盖的文件逐路径内容签名（`path -> "<sha256>:F|D"`），
    /// 使全量 PASS 真正能够覆盖任意未改动子集（即使工作区存在其他无关历史脏文件）。
    #[serde(default)]
    pub file_hashes: BTreeMap<String, String>,
    pub depth: ReviewDepth,
    pub fail_on: FailOnThreshold,
    pub min_confidence: u8,
    pub profile: String,
    pub model: String,
    pub skill: String,
    /// 生效的排除规则集合摘要（变更排除规则时必须使旧缓存失效）。
    #[serde(default)]
    pub exclusions_hash: String,
    /// 生效的审查规则版本 ID（变更审查规则时必须使旧缓存失效）。
    #[serde(default)]
    pub review_rule_version_id: String,
    #[serde(default)]
    pub paths_subset_hash: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedPassCache {
    entries: Vec<SharedPassEntry>,
}

fn hook_state_dir(data_root: &Path) -> std::io::Result<PathBuf> {
    let dir = data_root.join(HOOK_STATE_DIR);
    fs::create_dir_all(&dir)?;
    restrict_dir_mode(&dir);
    Ok(dir)
}

pub fn session_state_key(session_id: &str, common_dir_identity: &str) -> String {
    digest(format!("{session_id}|{common_dir_identity}").as_bytes())
}

fn session_state_path(data_root: &Path, key: &str) -> std::io::Result<PathBuf> {
    Ok(hook_state_dir(data_root)?.join(format!("sess-{key}.json")))
}

fn shared_pass_path(data_root: &Path, common_dir_identity: &str) -> std::io::Result<PathBuf> {
    let key = digest(common_dir_identity.as_bytes());
    Ok(hook_state_dir(data_root)?.join(format!("pass-{key}.json")))
}

/// 在文件锁保护下原子读取、修改并落盘会话 Hook 状态。
pub fn with_session_state<R>(
    data_root: &Path,
    session_id: &str,
    common_dir_identity: &str,
    f: impl FnOnce(&mut SessionHookState) -> R,
) -> std::io::Result<R> {
    let key = session_state_key(session_id, common_dir_identity);
    let _lock = NamedFileLock::lock_with_timeout(
        data_root,
        &format!("hook-state-{key}"),
        HOOK_STATE_LOCK_TIMEOUT,
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    let path = session_state_path(data_root, &key)?;
    let mut state = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<SessionHookState>(&s).ok())
        .unwrap_or_else(|| SessionHookState {
            session_id: session_id.to_string(),
            common_dir_identity: common_dir_identity.to_string(),
            ..SessionHookState::default()
        });
    let res = f(&mut state);
    state.updated_at = chrono::Utc::now().to_rfc3339();
    atomic_write_json(&path, &state)?;
    Ok(res)
}

pub fn load_session_state(
    data_root: &Path,
    session_id: &str,
    common_dir_identity: &str,
) -> SessionHookState {
    let key = session_state_key(session_id, common_dir_identity);
    let Ok(path) = session_state_path(data_root, &key) else {
        return SessionHookState {
            session_id: session_id.to_string(),
            common_dir_identity: common_dir_identity.to_string(),
            ..SessionHookState::default()
        };
    };
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<SessionHookState>(&s).ok())
        .unwrap_or_else(|| SessionHookState {
            session_id: session_id.to_string(),
            common_dir_identity: common_dir_identity.to_string(),
            ..SessionHookState::default()
        })
}

pub fn save_session_state(
    data_root: &Path,
    session_id: &str,
    common_dir_identity: &str,
    state: &mut SessionHookState,
) -> std::io::Result<()> {
    let key = session_state_key(session_id, common_dir_identity);
    let _lock = NamedFileLock::lock_with_timeout(
        data_root,
        &format!("hook-state-{key}"),
        HOOK_STATE_LOCK_TIMEOUT,
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    let path = session_state_path(data_root, &key)?;
    state.updated_at = chrono::Utc::now().to_rfc3339();
    atomic_write_json(&path, state)
}

/// 写入跨通道共享 PASS 缓存（`collate review` / MCP `review_changes` 通过后复用给 Stop Hook）。
pub fn record_shared_pass(
    data_root: &Path,
    common_dir_identity: &str,
    entry: SharedPassEntry,
) -> std::io::Result<()> {
    let key = digest(common_dir_identity.as_bytes());
    let _lock = NamedFileLock::lock_with_timeout(
        data_root,
        &format!("hook-pass-{key}"),
        HOOK_STATE_LOCK_TIMEOUT,
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    let path = shared_pass_path(data_root, common_dir_identity)?;
    let mut cache = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<SharedPassCache>(&s).ok())
        .unwrap_or_default();
    cache.entries.retain(|e| {
        !(e.head_oid == entry.head_oid
            && e.content_hash == entry.content_hash
            && e.paths_subset_hash == entry.paths_subset_hash
            && e.profile == entry.profile
            && e.model == entry.model
            && e.skill == entry.skill
            && e.exclusions_hash == entry.exclusions_hash
            && e.review_rule_version_id == entry.review_rule_version_id)
    });
    cache.entries.push(entry);
    if cache.entries.len() > MAX_SHARED_PASS_ENTRIES {
        let excess = cache.entries.len() - MAX_SHARED_PASS_ENTRIES;
        cache.entries.drain(0..excess);
    }
    atomic_write_json(&path, &cache)
}

/// 为指定路径集合构建逐文件内容签名映射（供 `SharedPassEntry` 写入与覆盖校验）。
pub fn build_file_hash_map(
    paths: &[String],
    baseline: &BTreeMap<String, FileBaseline>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for p in paths {
        let sig = match baseline.get(p) {
            Some(b) => format!("{}:{}", b.content_hash, if b.deleted { "D" } else { "F" }),
            None => "CLEAN".to_string(),
        };
        out.insert(p.clone(), sig);
    }
    out
}

/// 仅保留本次审查实际覆盖（`coverage.provided`）的文件路径签名，避免把排除/省略文件计入 PASS 缓存。
pub fn filter_file_hashes_by_provided(
    file_hashes: &BTreeMap<String, String>,
    provided_paths: &[String],
) -> BTreeMap<String, String> {
    let provided: HashSet<&str> = provided_paths.iter().map(String::as_str).collect();
    file_hashes
        .iter()
        .filter(|(p, _)| provided.contains(p.as_str()))
        .map(|(p, sig)| (p.clone(), sig.clone()))
        .collect()
}

/// 由已冻结的逐文件签名映射计算与 `compute_content_hash` 同构的内容摘要。
pub fn compute_content_hash_from_file_hashes(
    head_oid: &str,
    file_hashes: &BTreeMap<String, String>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(head_oid.as_bytes());
    hasher.update(b"\0");
    for (p, sig) in file_hashes {
        hasher.update(p.as_bytes());
        hasher.update(b"=");
        hasher.update(sig.as_bytes());
        hasher.update(b"\n");
    }
    hex_lower(&hasher.finalize())
}

/// 计算生效排除规则集合的规范化摘要（排序去重，不受声明顺序影响）。
pub fn compute_exclusions_hash(exclusions: &[String]) -> String {
    let mut norm: Vec<String> = exclusions
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    norm.sort();
    norm.dedup();
    digest(norm.join("\n").as_bytes())
}

/// 检查是否存在严格不弱于当前 Hook 策略的共享 PASS 缓存（满足 `depth`、`fail_on`、`min_confidence`、
/// 排除规则摘要、审查规则版本与逐文件内容签名一致）。
#[allow(clippy::too_many_arguments)]
pub fn has_covering_shared_pass(
    data_root: &Path,
    common_dir_identity: &str,
    head_oid: Option<&str>,
    target_file_hashes: &BTreeMap<String, String>,
    content_hash: &str,
    paths_subset_hash: &str,
    required_depth: ReviewDepth,
    required_fail_on: FailOnThreshold,
    required_min_confidence: u8,
    profile: &str,
    model: &str,
    skill: &str,
    exclusions_hash: &str,
    review_rule_version_id: &str,
) -> bool {
    if target_file_hashes.is_empty() {
        return false;
    }
    let Ok(path) = shared_pass_path(data_root, common_dir_identity) else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let Ok(cache) = serde_json::from_str::<SharedPassCache>(&raw) else {
        return false;
    };
    let head_key = head_oid.unwrap_or("UNBORN");
    cache.entries.iter().any(|e| {
        let policy_ok = e.depth.covers(required_depth)
            && e.fail_on.strictness() >= required_fail_on.strictness()
            && e.min_confidence <= required_min_confidence
            && (profile.is_empty() || e.profile == profile)
            && (model.is_empty() || e.model == model)
            && e.skill == skill
            && e.exclusions_hash == exclusions_hash
            && e.review_rule_version_id == review_rule_version_id;
        if !policy_ok {
            return false;
        }
        if !e.file_hashes.is_empty() {
            e.head_oid == head_key
                && target_file_hashes
                    .iter()
                    .all(|(p, sig)| e.file_hashes.get(p) == Some(sig))
        } else {
            // 兼容旧版缓存条目（无 file_hashes 时回退精确 content_hash 匹配）。
            e.content_hash == content_hash
                && (e.paths_subset_hash == paths_subset_hash || e.paths_subset_hash == "*")
        }
    })
}

/// 扫描当前工作区相对 HEAD 的脏文件基线（只读、零修改 `.git/index`）。
/// 在大工作区或短超时钩子（PostToolUse/PreToolUse）场景请使用 `scan_worktree_baseline_fast`。
pub fn scan_worktree_baseline(
    repo_root: &Path,
    git: &Git,
    include_untracked: bool,
) -> std::io::Result<BTreeMap<String, FileBaseline>> {
    scan_worktree_baseline_inner(repo_root, git, include_untracked, false)
}

/// 面向 5s 短超时钩子的有预算基线扫描：小工作区精确哈希，超过字节/文件数/耗时预算后自动降级为 `mtime+len` 元数据。
pub fn scan_worktree_baseline_fast(
    repo_root: &Path,
    git: &Git,
    include_untracked: bool,
) -> std::io::Result<BTreeMap<String, FileBaseline>> {
    scan_worktree_baseline_inner(repo_root, git, include_untracked, true)
}

/// 对指定的待审路径确保 `content_hash` 为真实内容 SHA-256（若先前由 fast 模式降级为 `meta:` 则补算哈希）。
pub fn ensure_hashed_for_paths(
    repo_root: &Path,
    paths: &[String],
    baseline: &mut BTreeMap<String, FileBaseline>,
) {
    for rel in paths {
        let Some(entry) = baseline.get_mut(rel) else {
            continue;
        };
        if entry.deleted || !entry.content_hash.starts_with("meta:") {
            continue;
        }
        let full = repo_root.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&full)
            && meta.is_file()
            && meta.len() <= MAX_BASELINE_HASH_BYTES
            && let Ok(bytes) = fs::read(&full)
        {
            entry.content_hash = digest(&bytes);
        }
    }
}

fn scan_worktree_baseline_inner(
    repo_root: &Path,
    git: &Git,
    include_untracked: bool,
    fast_budget: bool,
) -> std::io::Result<BTreeMap<String, FileBaseline>> {
    let started = std::time::Instant::now();
    let (_head, _branch, entries) = git
        .working_status_v2(repo_root, include_untracked)
        .map_err(|e| std::io::Error::other(e.message))?;
    let mut map = BTreeMap::new();
    let mut hashed_bytes: u64 = 0;
    let mut hashed_files: usize = 0;
    for e in entries {
        if e.conflict {
            continue;
        }
        let rel = normalize_repo_rel_path(&String::from_utf8_lossy(&e.path));
        if rel.is_empty() || safe_relative(&e.path).is_err() {
            continue;
        }
        let full = repo_root.join(os(&e.path));
        match fs::symlink_metadata(&full) {
            Ok(meta) => {
                let mtime_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos());
                let len = meta.len();
                let within_fast_budget = !fast_budget
                    || (hashed_files < MAX_FAST_BASELINE_HASHED_FILES
                        && hashed_bytes.saturating_add(len) <= MAX_FAST_BASELINE_TOTAL_BYTES
                        && started.elapsed() < MAX_FAST_BASELINE_ELAPSED);
                let content_hash = if meta.file_type().is_symlink() {
                    let target = fs::read_link(&full)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    digest(format!("symlink:{target}").as_bytes())
                } else if meta.is_file() && len <= MAX_BASELINE_HASH_BYTES && within_fast_budget {
                    hashed_files += 1;
                    hashed_bytes = hashed_bytes.saturating_add(len);
                    fs::read(&full)
                        .map(|b| digest(&b))
                        .unwrap_or_else(|_| format!("unreadable:{len}"))
                } else {
                    format!("meta:{len}:{mtime_nanos:?}")
                };
                map.insert(
                    rel,
                    FileBaseline {
                        mtime_nanos,
                        len,
                        content_hash,
                        deleted: false,
                    },
                );
            }
            Err(_) => {
                map.insert(
                    rel,
                    FileBaseline {
                        mtime_nanos: None,
                        len: 0,
                        content_hash: "DELETED".to_string(),
                        deleted: true,
                    },
                );
            }
        }
    }
    Ok(map)
}

/// 对比当前基线与上回合基线，找出本回合新增、修改或删除的文件路径（兜住 Bash 与子代理编辑）。
pub fn diff_baselines(
    prev: &BTreeMap<String, FileBaseline>,
    curr: &BTreeMap<String, FileBaseline>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (path, cur_val) in curr {
        match prev.get(path) {
            Some(prev_val) if file_baseline_unchanged(prev_val, cur_val) => {}
            _ => changed.push(path.clone()),
        }
    }
    for path in prev.keys() {
        if !curr.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed
}

fn file_baseline_unchanged(prev: &FileBaseline, curr: &FileBaseline) -> bool {
    if prev.deleted != curr.deleted {
        return false;
    }
    // 若任一侧处于 fast 预算降级的元数据模式（`meta:`），按 `(len, mtime_nanos)` 对比，避免同一未改文件被误判为变化。
    if prev.content_hash.starts_with("meta:") || curr.content_hash.starts_with("meta:") {
        prev.len == curr.len && prev.mtime_nanos == curr.mtime_nanos
    } else {
        prev.content_hash == curr.content_hash
    }
}

/// 计算所审 `touched` 文件内容的全量 SHA-256 摘要（与策略解耦，用于跨通道缓存复用）。
pub fn compute_content_hash(
    head_oid: Option<&str>,
    touched_paths: &[String],
    baseline: &BTreeMap<String, FileBaseline>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(head_oid.unwrap_or("UNBORN").as_bytes());
    hasher.update(b"\0");
    let mut sorted = touched_paths.to_vec();
    sorted.sort();
    sorted.dedup();
    for p in &sorted {
        hasher.update(p.as_bytes());
        hasher.update(b"=");
        if let Some(b) = baseline.get(p) {
            hasher.update(b.content_hash.as_bytes());
            hasher.update(if b.deleted { b":D" } else { b":F" });
        } else {
            hasher.update(b"CLEAN");
        }
        hasher.update(b"\n");
    }
    hex_lower(&hasher.finalize())
}

pub fn compute_paths_hash(touched_paths: &[String]) -> String {
    let mut sorted = touched_paths.to_vec();
    sorted.sort();
    sorted.dedup();
    digest(sorted.join("\0").as_bytes())
}

#[allow(clippy::too_many_arguments)]
pub fn compute_review_fingerprint(
    common_dir_identity: &str,
    content_hash: &str,
    profile: &str,
    model: &str,
    skill: &str,
    fail_on: FailOnThreshold,
    min_confidence: u8,
    depth: ReviewDepth,
    exclusions_hash: &str,
    review_rule_version_id: &str,
) -> String {
    let raw = format!(
        "{common_dir_identity}|{content_hash}|{profile}|{model}|{skill}|{}|{min_confidence}|{}|{exclusions_hash}|{review_rule_version_id}",
        fail_on.as_str(),
        depth.as_str()
    );
    digest(raw.as_bytes())
}

/// 将绝对或相对文件路径规范化为仓库内相对 POSIX 路径；若不在仓库根内返回 `None`。
pub fn to_repo_relative_path(repo_root: &Path, raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        let canon_root = repo_root
            .canonicalize()
            .unwrap_or_else(|_| repo_root.to_path_buf());
        let candidate = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let rel = candidate.strip_prefix(&canon_root).ok()?;
        let norm = normalize_repo_rel_path(&rel.to_string_lossy());
        if norm.is_empty() { None } else { Some(norm) }
    } else {
        let norm = normalize_repo_rel_path(trimmed);
        if norm.is_empty() || norm.starts_with("..") {
            None
        } else {
            Some(norm)
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn atomic_write_json<T: Serialize>(path: &Path, val: &T) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory")
    })?;
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(val)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = parent.join(format!(".tmp-{}.json", uuid::Uuid::new_v4()));
    fs::write(&tmp, &bytes)?;
    restrict_file_mode(&tmp);
    fs::rename(&tmp, path)?;
    restrict_file_mode(path);
    Ok(())
}

fn restrict_dir_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn restrict_file_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pass_cache_enforces_strength_hierarchy_and_subset_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let mut full_hashes = BTreeMap::new();
        full_hashes.insert("old_dirty.rs".into(), "h_old:F".into());
        full_hashes.insert("edited.rs".into(), "h_edit:F".into());
        let excl_hash = compute_exclusions_hash(&["*.env".into()]);
        let rule_ver = "rule-v1";
        let entry = SharedPassEntry {
            content_hash: "full_hash".into(),
            head_oid: "head123".into(),
            file_hashes: full_hashes,
            depth: ReviewDepth::Deep,
            fail_on: FailOnThreshold::Medium,
            min_confidence: 70,
            profile: "p1".into(),
            model: "m1".into(),
            skill: String::new(),
            exclusions_hash: excl_hash.clone(),
            review_rule_version_id: rule_ver.into(),
            paths_subset_hash: "*".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        record_shared_pass(dir.path(), "repo-id", entry).unwrap();

        let mut touched_only = BTreeMap::new();
        touched_only.insert("edited.rs".into(), "h_edit:F".into());

        // Deep + Medium + conf 70 covers Fast + High + conf 80 even when Stop Hook only checks touched subset!
        assert!(has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &touched_only,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::High,
            80,
            "p1",
            "m1",
            "",
            &excl_hash,
            rule_ver,
        ));
        // Mutated file content -> MUST NOT hit!
        let mut mutated = BTreeMap::new();
        mutated.insert("edited.rs".into(), "h_edit_v2:F".into());
        assert!(!has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &mutated,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::High,
            80,
            "p1",
            "m1",
            "",
            &excl_hash,
            rule_ver,
        ));
        // Unreviewed extra touched path -> MUST NOT hit!
        let mut extra = touched_only.clone();
        extra.insert("brand_new.rs".into(), "h_new:F".into());
        assert!(!has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &extra,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::High,
            80,
            "p1",
            "m1",
            "",
            &excl_hash,
            rule_ver,
        ));
        // Does NOT cover stricter Low fail_on!
        assert!(!has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &touched_only,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::Low,
            80,
            "p1",
            "m1",
            "",
            &excl_hash,
            rule_ver,
        ));
        // Does NOT cover lower min_confidence (50 < 70)!
        assert!(!has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &touched_only,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::High,
            50,
            "p1",
            "m1",
            "",
            &excl_hash,
            rule_ver,
        ));
        // Changed exclusions or rule version -> MUST NOT hit!
        assert!(!has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &touched_only,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::High,
            80,
            "p1",
            "m1",
            "",
            &compute_exclusions_hash(&[]),
            rule_ver,
        ));
        assert!(!has_covering_shared_pass(
            dir.path(),
            "repo-id",
            Some("head123"),
            &touched_only,
            "different_subset_hash",
            "subset1",
            ReviewDepth::Fast,
            FailOnThreshold::High,
            80,
            "p1",
            "m1",
            "",
            &excl_hash,
            "rule-v2",
        ));
    }

    #[test]
    fn baseline_diff_detects_added_modified_and_removed_files() {
        let mut prev = BTreeMap::new();
        prev.insert(
            "dirty_old.rs".into(),
            FileBaseline {
                mtime_nanos: Some(1),
                len: 10,
                content_hash: "h1".into(),
                deleted: false,
            },
        );
        let mut curr = prev.clone();
        // Historical dirty file unchanged -> not in diff!
        curr.insert(
            "bash_edited.rs".into(),
            FileBaseline {
                mtime_nanos: Some(2),
                len: 20,
                content_hash: "h2".into(),
                deleted: false,
            },
        );
        let diff = diff_baselines(&prev, &curr);
        assert_eq!(diff, vec!["bash_edited.rs".to_string()]);
    }
}
