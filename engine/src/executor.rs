use crate::{
    config::ReviewDepth,
    core_bridge::CoreHandle,
    credentials::{ProfileCredentialService, ResolveKeyOverride, normalize_api_key},
    dependency_audit::{
        BUILTIN_DEPENDENCY_SECURITY_SKILL_ID, CollectedLockfile, DependencyAuditResult,
        RepoLockfileBundle, SkippedLockfile, dependency_security_skill_name,
        dependency_security_skill_prompt, dependency_security_skill_prompt_for_depth,
        is_dependency_security_skill_id, render_dependency_vulnerability_table,
        render_zero_vuln_report, run_dependency_audit,
    },
    findings::{
        FailOnThreshold, StructuredReview, build_submit_review_result_tool,
        extract_trailing_findings_comment, filter_blocking_findings, normalize_repo_rel_path,
        parse_structured_review_json, render_structured_markdown,
    },
    i18n::{
        Locale, ai_t, collate_error, current_ai_locale, current_locale, desktop_t, desktop_t_params,
    },
    orchestrator::{
        OrchestrationCheckpoint, PendingSubagentBatch, ReviewOrchestrationState,
        SubagentCoordinator, SubagentCoordinatorOptions, ToolExecutionOutcome,
        blocked_tool_notice_key, now_ms, tool_calls_blocked,
    },
    prompts::{
        ReviewMode, RuleInferSample, build_context_tools, build_git_history_tools,
        build_readonly_tools, build_skill_file_tools, build_subagent_tool, commit_message_messages,
        diagram_repair_messages, forbidden_tool_hint, review_system_prompt_with_options,
        review_user_task_label, rule_infer_messages, tool_arg_error_hint,
    },
    provider::{
        ChatMessage, CompleteOptions, ConcurrencyPool, ProfileConfig, RemoteModelInfo,
        RequestPriority, RetryNoticeCallback, ToolCall, ToolDefinition, ToolDefinitionFunction,
        WaitNotice, WaitNoticeCallback, complete, compute_effective_tool_budget,
        contains_leaked_tool_markup, context_soft_limit_bytes, context_soft_limit_tokens,
        estimate_request_bytes, extract_prompt_tokens, fetch_models, is_excluded,
    },
    rules::{
        clean_code_fence, clean_streaming_code_fence, default_review_template,
        extract_message_rule_prompt, is_builtin_default_review_template,
    },
    skills::{SkillFileEntry, SkillStore},
};
use collate_core::{
    error::AppError,
    model::{Content, Snapshot},
    util::DEFAULT_EXCLUSIONS,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use similar::TextDiff;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Notify, OnceCell, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_CONSECUTIVE_INVALID_TOOL_ROUNDS: usize = 3;
pub const MAX_LEAD_SOFT_ROUNDS: usize = 200;
pub const MAX_FAST_LEAD_SOFT_ROUNDS: usize = 12;
const FAST_WRAP_UP_ROUND: usize = 10;
pub const FAST_INLINE_DIFF_MAX_BYTES: usize = 24 * 1024;
pub const FAST_INLINE_DIFF_MAX_FILES: usize = 8;
pub const MAX_TOOL_DIFF_PATCH_BYTES: usize = 256 * 1024;
const FAST_RATE_LIMIT_MAX_RETRIES: u32 = 1;
const FAST_RATE_LIMIT_MAX_WAIT_MS: u64 = 10_000;
const MESSAGE_STREAM_THROTTLE_MS: u64 = 40;
const MAX_RESUMABLE_CHECKPOINTS: usize = 24;
const MAX_RESUMABLE_CHECKPOINT_BYTES: usize = 64 * 1024 * 1024;

/// 仅对确定性边界/权限错误缓存失败结果（防并发重试风暴）；
/// 瞬态或基础设施错误（如锁超时、存储/I/O 抖动、取消）不得固化进 OnceCell，确保同批次兄弟模型与断点续跑可重试。
fn is_cacheable_tool_error(code: &str) -> bool {
    matches!(
        code,
        "FORBIDDEN_PATH"
            | "EXCLUDED_CONTENT"
            | "CONTENT_LIMIT"
            | "UNSUPPORTED_CAPABILITY"
            | "INVALID_ARGUMENT"
            | "NOT_FOUND"
            | "EMPTY_REPOSITORY"
    )
}

fn push_unique_limitation(limitations: &Mutex<Vec<String>>, msg: String) {
    let mut guard = limitations.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.iter().any(|existing| existing == &msg) {
        guard.push(msg);
    }
}

fn estimate_json_bytes(val: &Value) -> usize {
    match val {
        Value::Null | Value::Bool(_) | Value::Number(_) => 16,
        Value::String(s) => s.len() + 24,
        Value::Array(arr) => 24 + arr.iter().map(estimate_json_bytes).sum::<usize>(),
        Value::Object(map) => {
            24 + map
                .iter()
                .map(|(k, v)| k.len() + 24 + estimate_json_bytes(v))
                .sum::<usize>()
        }
    }
}

fn estimate_cached_result_bytes(res: &CachedToolResult) -> usize {
    res.status.len()
        + res.file_path.as_ref().map_or(0, String::len)
        + res.error_code.as_ref().map_or(0, String::len)
        + estimate_json_bytes(&res.content)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let bytes = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn add_usage(total: &Map<String, Value>, next: &Map<String, Value>) -> Map<String, Value> {
    let mut result = total.clone();
    for (key, value) in next {
        if let Some(n) = value.as_f64()
            && n.is_finite()
        {
            let prev = result.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let sum = prev + n;
            if sum.fract() == 0.0 && sum >= 0.0 && sum <= u64::MAX as f64 {
                result.insert(key.clone(), json!(sum as u64));
            } else {
                result.insert(key.clone(), json!(sum));
            }
        } else if let Some(obj) = value.as_object() {
            let prev_obj = result
                .get(key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            result.insert(key.clone(), Value::Object(add_usage(&prev_obj, obj)));
        }
    }
    result
}

fn truncate_patch_utf8(patch: String, max_bytes: usize) -> (String, bool) {
    if patch.len() <= max_bytes {
        return (patch, false);
    }
    let mut cut = max_bytes;
    while cut > 0 && !patch.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = patch[..cut].rfind('\n')
        && nl > 0
    {
        cut = nl + 1;
    }
    (patch[..cut].to_string(), true)
}

pub fn unified_patch(
    path: &str,
    old_path: Option<&str>,
    change: &str,
    before: &Content,
    after: &Content,
) -> String {
    let effective_old = old_path.unwrap_or(path);
    let old_name = if before.kind == "absent" {
        "/dev/null".to_string()
    } else {
        format!("a/{effective_old}")
    };
    let new_name = if after.kind == "absent" {
        "/dev/null".to_string()
    } else {
        format!("b/{path}")
    };
    let mut lines = vec![format!("diff --git a/{effective_old} b/{path}")];
    if let Some(op) = old_path
        && op != path
    {
        let verb = if change == "copied" { "copy" } else { "rename" };
        lines.push(format!("{verb} from {op}"));
        lines.push(format!("{verb} to {path}"));
    }
    if before.kind == "absent" {
        lines.push(format!("new file mode {}", after.mode));
    } else if after.kind == "absent" {
        lines.push(format!("deleted file mode {}", before.mode));
    } else if before.mode != after.mode {
        lines.push(format!("old mode {}", before.mode));
        lines.push(format!("new mode {}", after.mode));
    }

    let before_text = before.text.as_deref().unwrap_or("");
    let after_text = after.text.as_deref().unwrap_or("");
    let diff = TextDiff::from_lines(before_text, after_text);
    let mut udiff = diff.unified_diff();
    udiff.context_radius(3).header(&old_name, &new_name);
    let rendered = udiff.to_string();
    if !rendered.is_empty() {
        let mut out = lines.join("\n");
        out.push('\n');
        out.push_str(&rendered);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    pub task_id: String,
    pub workspace_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_report_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AppError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<ReviewOrchestrationState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageStreamEvent {
    pub request_id: String,
    pub repo_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub phase: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileRecord {
    id: String,
    name: String,
    config: ProfileConfig,
    version: u32,
    #[serde(default)]
    has_key: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodebaseManifestRepo {
    repo_id: String,
    name: String,
    #[serde(default)]
    target_kind: Option<String>,
    source: String,
    head_oid: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    total_files: usize,
    excluded_count: usize,
    #[serde(default)]
    truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CoverageItem {
    snapshot_id: String,
    path_key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OmittedItem {
    snapshot_id: String,
    path_key: String,
    reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Coverage {
    complete: bool,
    provided: Vec<CoverageItem>,
    omitted: Vec<OmittedItem>,
    limitations: Vec<String>,
}

#[derive(Debug, Clone)]
struct ReadFileRecord {
    repo_id: String,
    repo_name: String,
    path: String,
}

#[derive(Debug, Clone)]
struct CachedToolResult {
    status: String,
    content: Value,
    file_path: Option<String>,
    error_code: Option<String>,
}

type SharedDiffCache = Arc<Mutex<HashMap<String, Arc<OnceCell<CachedToolResult>>>>>;

/// 无头审查报告归档策略：
/// - `Always`：始终调用 `reviews.finish` 归档（桌面端 / 手动 CLI / MCP / `hook.archive = all`）；
/// - `Never`：仅返回内存结果，不写入 `reports`（`--no-save`）；
/// - `FailOnly`：仅当存在命中门禁条件的缺陷时归档（Hook 默认，避免 PASS 刷屏）。
#[derive(Debug, Clone)]
pub enum ReportSavePolicy {
    Always,
    Never,
    FailOnly {
        fail_on: FailOnThreshold,
        min_confidence: u8,
        touched_paths: Option<HashSet<String>>,
    },
}

/// 无头审查实时进度回调（供 MCP `notifications/progress` 等长任务保活与进度上报使用）。
#[derive(Clone)]
pub struct HeadlessProgressCallback(pub Arc<dyn Fn(f64, String) + Send + Sync>);

impl std::fmt::Debug for HeadlessProgressCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeadlessProgressCallback(..)")
    }
}

/// 无头同步审查请求（供 `collate review`、`collate hook` 与 `collate mcp` 复用）。
#[derive(Debug, Clone)]
pub struct HeadlessReviewRequest {
    pub workspace_id: String,
    pub repositories: Vec<Value>,
    pub intent: String,
    pub profile_selector: Option<String>,
    pub model_override: Option<String>,
    pub skill_id: Option<String>,
    pub depth: ReviewDepth,
    pub trigger: String,
    pub save_policy: ReportSavePolicy,
    pub extra_exclusions: Vec<String>,
    pub timeout: Option<Duration>,
    pub persist_progress: bool,
    pub existing_review_id: Option<String>,
    pub cancel: Option<CancellationToken>,
    /// 多仓批量审查时自动跳过没有变更的干净仓库（仅当全部仓库都干净时才返回 EMPTY_* 错误）。
    pub skip_empty_repos: bool,
    /// 可选的上下文仓库白名单；传入时仅允许列表内仓库进入 `context.repositories` 与只读工具访问范围。
    pub context_repo_ids: Option<Vec<String>>,
    /// 可选实时进度回调（0.0..=1.0）。
    pub on_progress: Option<HeadlessProgressCallback>,
}

/// 无头审查最终结构化输出。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadlessReviewOutcome {
    pub review_id: String,
    pub report_id: Option<String>,
    pub markdown: String,
    pub structured: StructuredReview,
    pub profile_id: String,
    pub model: String,
    pub depth: ReviewDepth,
    pub usage: Map<String, Value>,
    pub tool_calls: usize,
    pub duration_ms: u64,
    /// 本次审查实际提供给模型（未命中排除/二进制/子模块省略）的归一化相对路径集合。
    #[serde(default)]
    pub provided_paths: Vec<String>,
    /// 本次审查实际生效的完整排除规则集合（Profile 排除规则 + extra_exclusions）。
    #[serde(default)]
    pub effective_exclusions: Vec<String>,
    /// 本次审查实际使用的审查规则版本 ID。
    #[serde(default)]
    pub review_rule_version_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ReviewLoopFlags {
    rounds: usize,
    lead_calls: usize,
    consecutive_invalid_rounds: usize,
    consecutive_duplicate_rounds: usize,
    budget_notice_rounds: usize,
    wrap_up_prompted: bool,
    leaked_markup_retried: bool,
    findings_repair_retried: bool,
    loop_guard_triggered: bool,
    soft_round_limit_reached: bool,
    context_soft_limit_reached: bool,
    last_prompt_tokens: Option<u64>,
}

/// 主代理单轮工具执行中途因 429 熔断或手动停止保存的子代理批次断点：
/// 恢复时跳过主代理与已完成子代理，仅原地续跑未完成子代理并补齐该轮工具结果。
struct PendingTurnBatch {
    tool_calls: Vec<ToolCall>,
    round_outcomes: Vec<String>,
    spawn_indices: Vec<usize>,
    round_valid_calls: usize,
    round_invalid_calls: usize,
    round_duplicate_calls: usize,
    round_budget_blocked_calls: usize,
    round_tool_bytes: usize,
    last_protocol_error: Option<AppError>,
    subagent_batch: PendingSubagentBatch,
}

#[derive(Debug, Clone)]
struct ActiveSkillResources {
    dir: PathBuf,
    extra_files: Vec<SkillFileEntry>,
    extra_files_truncated: bool,
}

impl ActiveSkillResources {
    fn first_turn_payload(&self) -> Value {
        const PREVIEW_LIMIT: usize = 80;
        let preview: Vec<&str> = self
            .extra_files
            .iter()
            .take(PREVIEW_LIMIT)
            .map(|f| f.path.as_str())
            .collect();
        json!({
            "files": preview,
            "totalFiles": self.extra_files.len(),
            "truncated": self.extra_files_truncated || self.extra_files.len() > PREVIEW_LIMIT,
        })
    }
}

/// 内存级审查断点：仅在当前应用进程内保留，失败或手动停止后可从上一个干净轮次或批次断点继续。
struct ReviewCheckpoint {
    saved_at: Instant,
    task_id: String,
    workspace_id: String,
    batch_id: Option<String>,
    profile_id: String,
    model: String,
    repositories: Vec<Value>,
    snapshots: Vec<Snapshot>,
    review_mode: ReviewMode,
    ai_locale: Locale,
    custom_skill: Option<(String, String, String)>,
    skill_resources: Option<ActiveSkillResources>,
    requirement: String,
    first_turn_json: String,
    coverage: Coverage,
    review_target: Value,
    repo_names: HashMap<String, String>,
    repo_sources: HashMap<String, String>,
    total_scope_files: usize,
    total_excluded_files: usize,
    active_tools: Vec<ToolDefinition>,
    effective_max_tool_calls: Option<usize>,
    tools_enabled: bool,
    diff_cache: SharedDiffCache,
    context_cache: HashMap<String, Arc<OnceCell<CachedToolResult>>>,
    messages: Vec<ChatMessage>,
    seen_tool_calls: HashSet<String>,
    fetched_diffs: HashSet<String>,
    read_files: HashMap<String, ReadFileRecord>,
    limitations: Vec<String>,
    usage_total: Map<String, Value>,
    total_calls: usize,
    elapsed_ms: u64,
    orchestration: Option<OrchestrationCheckpoint>,
    orchestration_state: Option<ReviewOrchestrationState>,
    pending_batch: Option<PendingTurnBatch>,
    flags: ReviewLoopFlags,
    dependency_audit_meta: Option<Value>,
    dependency_vuln_table: Option<String>,
}

impl ReviewCheckpoint {
    fn estimated_bytes(&self) -> usize {
        let mut total = self.first_turn_json.len()
            + self.requirement.len()
            + self.dependency_vuln_table.as_ref().map_or(0, String::len);
        for msg in &self.messages {
            total += msg.content.as_ref().map_or(0, String::len);
            total += msg.reasoning_content.as_ref().map_or(0, String::len);
            if let Some(calls) = &msg.tool_calls {
                for tc in calls {
                    total += tc.id.len() + tc.function.name.len() + tc.function.arguments.len();
                }
            }
            if let Some(extra) = &msg.extra_content {
                total += estimate_json_bytes(extra);
            }
        }
        for snap in &self.snapshots {
            total += 256 + snap.files.len() * 256;
            for f in &snap.files {
                total += f.before.text.as_ref().map_or(0, String::len);
                total += f.after.text.as_ref().map_or(0, String::len);
            }
        }
        if let Ok(guard) = self.diff_cache.lock() {
            for cell in guard.values() {
                if let Some(res) = cell.get() {
                    total += estimate_cached_result_bytes(res);
                }
            }
        }
        for cell in self.context_cache.values() {
            if let Some(res) = cell.get() {
                total += estimate_cached_result_bytes(res);
            }
        }
        total
    }
}

struct ReviewLoopInput {
    task_id: String,
    workspace_id: String,
    batch_id: Option<String>,
    repositories: Vec<Value>,
    snapshots: Vec<Snapshot>,
    profile: ProfileRecord,
    key: String,
    created_review_id: String,
    expected_version: u64,
    run_id: String,
    review_mode: ReviewMode,
    ai_locale: Locale,
    custom_skill: Option<(String, String, String)>,
    skill_resources: Option<ActiveSkillResources>,
    requirement: String,
    first_turn_json: String,
    coverage: Coverage,
    review_target: Value,
    repo_names: HashMap<String, String>,
    repo_sources: HashMap<String, String>,
    total_scope_files: usize,
    total_excluded_files: usize,
    active_tools: Vec<ToolDefinition>,
    lead_tools: Vec<ToolDefinition>,
    effective_max_tool_calls: Option<usize>,
    tools_enabled: bool,
    diff_cache: SharedDiffCache,
    context_cache: HashMap<String, Arc<OnceCell<CachedToolResult>>>,
    messages: Vec<ChatMessage>,
    seen_tool_calls: HashSet<String>,
    fetched_diffs: HashSet<String>,
    read_files: HashMap<String, ReadFileRecord>,
    limitations: Vec<String>,
    usage_total: Map<String, Value>,
    total_calls: usize,
    prior_elapsed_ms: u64,
    segment_started_at: Instant,
    orchestration: Option<OrchestrationCheckpoint>,
    pending_batch: Option<PendingTurnBatch>,
    flags: ReviewLoopFlags,
    depth: ReviewDepth,
    trigger: String,
    save_policy: ReportSavePolicy,
    deadline: Option<Instant>,
    persist_progress: bool,
    headless_progress: Option<HeadlessProgressCallback>,
    headless_out: Option<Arc<Mutex<Option<HeadlessReviewOutcome>>>>,
    dependency_audit_meta: Option<Value>,
    dependency_vuln_table: Option<String>,
}

const ZERO_VULN_UNCLAIMED: u8 = 0;
const ZERO_VULN_ARCHIVING: u8 = 1;
const ZERO_VULN_ARCHIVED: u8 = 2;

enum ZeroVulnArchiveDecision {
    Claimed(ZeroVulnArchiveClaim),
    AlreadyArchived(Option<String>),
}

struct ZeroVulnArchiveClaim {
    group: Arc<SharedBatchDependencyAuditGroup>,
    committed: bool,
}

impl ZeroVulnArchiveClaim {
    fn mark_archived(mut self, report_id: Option<String>) {
        self.committed = true;
        *self
            .group
            .zero_vuln_report_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = report_id;
        self.group
            .zero_vuln_archive_state
            .store(ZERO_VULN_ARCHIVED, Ordering::Release);
        self.group.zero_vuln_notify.notify_waiters();
    }
}

impl Drop for ZeroVulnArchiveClaim {
    fn drop(&mut self) {
        if !self.committed {
            self.group
                .zero_vuln_archive_state
                .store(ZERO_VULN_UNCLAIMED, Ordering::Release);
            self.group.zero_vuln_notify.notify_waiters();
        }
    }
}

struct SharedBatchDependencyAuditGroup {
    audit: OnceCell<Result<DependencyAuditResult, AppError>>,
    zero_vuln_archive_state: AtomicU8,
    zero_vuln_report_id: Mutex<Option<String>>,
    zero_vuln_notify: Notify,
}

impl SharedBatchDependencyAuditGroup {
    fn new() -> Self {
        Self {
            audit: OnceCell::new(),
            zero_vuln_archive_state: AtomicU8::new(ZERO_VULN_UNCLAIMED),
            zero_vuln_report_id: Mutex::new(None),
            zero_vuln_notify: Notify::new(),
        }
    }

    fn archived_report_id(&self) -> Option<String> {
        self.zero_vuln_report_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn try_claim_zero_vuln_archive(
        self: &Arc<Self>,
        cancel: &CancellationToken,
    ) -> Result<ZeroVulnArchiveDecision, AppError> {
        loop {
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let notified = self.zero_vuln_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            match self.zero_vuln_archive_state.compare_exchange(
                ZERO_VULN_UNCLAIMED,
                ZERO_VULN_ARCHIVING,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(ZeroVulnArchiveDecision::Claimed(ZeroVulnArchiveClaim {
                        group: Arc::clone(self),
                        committed: false,
                    }));
                }
                Err(ZERO_VULN_ARCHIVED) => {
                    return Ok(ZeroVulnArchiveDecision::AlreadyArchived(
                        self.archived_report_id(),
                    ));
                }
                Err(_) => {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                        }
                        _ = notified.as_mut() => {}
                    }
                }
            }
        }
    }
}

struct SharedBatchDependencyAudit {
    groups: Mutex<HashMap<Vec<String>, Arc<SharedBatchDependencyAuditGroup>>>,
}

impl SharedBatchDependencyAudit {
    fn new() -> Self {
        Self {
            groups: Mutex::new(HashMap::new()),
        }
    }

    fn group_for_exclusions(&self, exclusions: &[String]) -> Arc<SharedBatchDependencyAuditGroup> {
        let mut key: Vec<String> = exclusions.to_vec();
        key.sort();
        key.dedup();
        let mut map = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(SharedBatchDependencyAuditGroup::new())),
        )
    }
}

fn attach_dependency_summary_table(rendered: String, table: Option<&str>) -> String {
    let Some(tbl) = table.filter(|t| !t.trim().is_empty()) else {
        return rendered;
    };
    if rendered.contains("依赖漏洞汇总表") || rendered.contains("Dependency Vulnerability Summary")
    {
        return rendered;
    }
    for marker in ["\n## 发现明细\n", "\n## Findings\n"] {
        if let Some(pos) = rendered.find(marker) {
            let head = rendered[..pos].trim_end();
            let tail = &rendered[pos + 1..];
            return format!("{head}\n\n{}\n\n{tail}", tbl.trim_end());
        }
    }
    format!("{}\n\n{}\n", rendered.trim_end(), tbl.trim_end())
}

struct ZeroVulnFinishInput {
    task_id: String,
    batch_id: Option<String>,
    repositories: Vec<Value>,
    snapshots: Vec<Snapshot>,
    profile: ProfileRecord,
    created_review_id: String,
    expected_version: u64,
    review_mode: ReviewMode,
    ai_locale: Locale,
    custom_skill: Option<(String, String, String)>,
    coverage: Coverage,
    review_target: Value,
    dep_audit: DependencyAuditResult,
    started_at: Instant,
    depth: ReviewDepth,
    trigger: String,
    save_policy: ReportSavePolicy,
    batch_audit_group: Option<Arc<SharedBatchDependencyAuditGroup>>,
    headless_out: Option<Arc<Mutex<Option<HeadlessReviewOutcome>>>>,
}

enum PreparedSnapshots {
    CaptureFresh,
    SharedWatch(watch::Receiver<Option<Result<Vec<Snapshot>, AppError>>>),
    ExistingIds(Vec<String>),
}

const MAX_BATCH_REVIEW_MODELS: usize = 12;

fn is_valid_uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok()
}

fn normalize_optional_string(val: Option<&Value>) -> Result<Option<String>, String> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err("must be a string".to_string()),
    }
}

fn normalize_optional_source(val: Option<&Value>) -> Result<Option<String>, String> {
    let opt = normalize_optional_string(val)?;
    match opt {
        None => Ok(None),
        Some(s) => {
            let lower = s.to_ascii_lowercase();
            if matches!(lower.as_str(), "index" | "working" | "head") {
                Ok(Some(lower))
            } else {
                Err("source must be \"index\", \"working\", or \"head\"".to_string())
            }
        }
    }
}

fn normalize_optional_prefix(val: Option<&Value>) -> Result<Option<String>, String> {
    let opt = normalize_optional_string(val)?;
    let Some(s) = opt else {
        return Ok(None);
    };
    let replaced = s.replace('\\', "/");
    let stripped = replaced.trim_start_matches("./").trim_matches('/');
    if stripped.is_empty() || stripped == "." {
        return Ok(None);
    }
    if stripped.chars().count() > 500 {
        return Err("prefix exceeds 500 chars".to_string());
    }
    Ok(Some(stripped.to_string()))
}

fn normalize_optional_int(
    val: Option<&Value>,
    field: &str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, String> {
    let num = match val {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .ok_or_else(|| format!("{field} must be a non-negative integer"))?,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if !trimmed.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("{field} must be an integer"));
            }
            trimmed
                .parse::<u64>()
                .map_err(|_| format!("{field} integer overflow"))?
        }
        Some(_) => return Err(format!("{field} must be an integer")),
    };
    if num < min || num > max {
        return Err(format!("{field} must be between {min} and {max}"));
    }
    Ok(Some(num))
}

fn parse_tool_args_object(raw: &str) -> Result<Map<String, Value>, String> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|_| "arguments must be valid JSON".to_string())?;
    parsed
        .as_object()
        .cloned()
        .ok_or_else(|| "arguments must be a JSON object".to_string())
}

fn parse_diff_tool_args(raw: &str) -> Result<(String, String), String> {
    let obj = parse_tool_args_object(raw)?;
    let snapshot_id = normalize_optional_string(obj.get("snapshotId"))?
        .filter(|s| is_valid_uuid(s))
        .ok_or_else(|| "snapshotId: must be a valid UUID".to_string())?;
    let path_key = normalize_optional_string(obj.get("pathKey"))?
        .filter(|s| is_valid_uuid(s))
        .ok_or_else(|| "pathKey: must be a valid UUID".to_string())?;
    Ok((snapshot_id, path_key))
}

enum ParsedContextTool {
    ListFiles {
        repo_id: String,
        source: Option<String>,
        offset: Option<u64>,
        prefix: Option<String>,
    },
    ReadFile {
        repo_id: String,
        source: Option<String>,
        path_key: String,
        start_line: Option<u64>,
        end_line: Option<u64>,
    },
    SearchCode {
        repo_id: String,
        source: Option<String>,
        query: String,
        prefix: Option<String>,
    },
    GitLog {
        repo_id: String,
        path_key: Option<String>,
        prefix: Option<String>,
        limit: Option<u64>,
        grep: Option<String>,
    },
    GitBlame {
        repo_id: String,
        path_key: String,
        start_line: Option<u64>,
        end_line: Option<u64>,
    },
    GitShow {
        repo_id: String,
        commit_oid: String,
        path_key: Option<String>,
        path: Option<String>,
    },
}

impl ParsedContextTool {
    fn tool_name(&self) -> &'static str {
        match self {
            Self::ListFiles { .. } => "list_files",
            Self::ReadFile { .. } => "read_file",
            Self::SearchCode { .. } => "search_code",
            Self::GitLog { .. } => "git_log",
            Self::GitBlame { .. } => "git_blame",
            Self::GitShow { .. } => "git_show",
        }
    }

    fn core_method(&self) -> &'static str {
        match self {
            Self::ListFiles { .. } => "context.list",
            Self::ReadFile { .. } => "context.read",
            Self::SearchCode { .. } => "context.search",
            Self::GitLog { .. } => "context.gitLog",
            Self::GitBlame { .. } => "context.gitBlame",
            Self::GitShow { .. } => "context.gitShow",
        }
    }

    fn is_git_history(&self) -> bool {
        matches!(
            self,
            Self::GitLog { .. } | Self::GitBlame { .. } | Self::GitShow { .. }
        )
    }

    fn repo_id(&self) -> &str {
        match self {
            Self::ListFiles { repo_id, .. }
            | Self::ReadFile { repo_id, .. }
            | Self::SearchCode { repo_id, .. }
            | Self::GitLog { repo_id, .. }
            | Self::GitBlame { repo_id, .. }
            | Self::GitShow { repo_id, .. } => repo_id,
        }
    }

    fn requested_source(&self) -> Option<&str> {
        match self {
            Self::ListFiles { source, .. }
            | Self::ReadFile { source, .. }
            | Self::SearchCode { source, .. } => source.as_deref(),
            Self::GitLog { .. } | Self::GitBlame { .. } | Self::GitShow { .. } => None,
        }
    }
}

fn parse_skill_file_tool_args(raw: &str) -> Result<(String, Option<u32>, Option<u32>), String> {
    let obj = parse_tool_args_object(raw)?;
    let path = normalize_optional_string(obj.get("path"))?
        .filter(|s| s.chars().count() <= 500)
        .ok_or_else(|| "path: must be a non-empty relative path (<= 500 chars)".to_string())?;
    let start_line =
        normalize_optional_int(obj.get("startLine"), "startLine", 1, 10_000_000)?.map(|n| n as u32);
    let end_line =
        normalize_optional_int(obj.get("endLine"), "endLine", 1, 10_000_000)?.map(|n| n as u32);
    if let (Some(s), Some(e)) = (start_line, end_line)
        && e < s
    {
        return Err("endLine must be >= startLine".to_string());
    }
    Ok((path, start_line, end_line))
}

fn parse_context_tool_args(
    tool: &str,
    raw: &str,
    mode: ReviewMode,
) -> Result<ParsedContextTool, String> {
    let obj = parse_tool_args_object(raw)?;
    let repo_id = normalize_optional_string(obj.get("repoId"))?
        .filter(|s| is_valid_uuid(s))
        .ok_or_else(|| "repoId: must be a valid UUID".to_string())?;
    if matches!(tool, "git_log" | "git_blame" | "git_show") {
        return match tool {
            "git_log" => {
                let path_key = match normalize_optional_string(obj.get("pathKey"))? {
                    Some(s) if is_valid_uuid(&s) => Some(s),
                    Some(_) => return Err("pathKey: must be a valid UUID".to_string()),
                    None => None,
                };
                let prefix = normalize_optional_prefix(obj.get("prefix"))?;
                if path_key.is_some() && prefix.is_some() {
                    return Err("pathKey and prefix are mutually exclusive".to_string());
                }
                let limit = normalize_optional_int(obj.get("limit"), "limit", 1, 50)?;
                let grep = match normalize_optional_string(obj.get("grep"))? {
                    Some(s) => {
                        let len = s.chars().count();
                        if !(2..=120).contains(&len) || s.chars().any(char::is_control) {
                            return Err("grep: must be 2-120 printable chars".to_string());
                        }
                        Some(s)
                    }
                    None => None,
                };
                Ok(ParsedContextTool::GitLog {
                    repo_id,
                    path_key,
                    prefix,
                    limit,
                    grep,
                })
            }
            "git_blame" => {
                let path_key = normalize_optional_string(obj.get("pathKey"))?
                    .filter(|s| is_valid_uuid(s))
                    .ok_or_else(|| "pathKey: must be a valid UUID".to_string())?;
                let start_line =
                    normalize_optional_int(obj.get("startLine"), "startLine", 1, 10_000_000)?;
                let end_line =
                    normalize_optional_int(obj.get("endLine"), "endLine", 1, 10_000_000)?;
                if let (Some(s), Some(e)) = (start_line, end_line)
                    && e < s
                {
                    return Err("endLine must be >= startLine".to_string());
                }
                Ok(ParsedContextTool::GitBlame {
                    repo_id,
                    path_key,
                    start_line,
                    end_line,
                })
            }
            _ => {
                let commit_oid = normalize_optional_string(obj.get("commitOid"))?
                    .filter(|s| {
                        (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    .ok_or_else(|| "commitOid: must be 7-64 hex chars".to_string())?;
                let path_key = match normalize_optional_string(obj.get("pathKey"))? {
                    Some(s) if is_valid_uuid(&s) => Some(s),
                    Some(_) => return Err("pathKey: must be a valid UUID".to_string()),
                    None => None,
                };
                let path = normalize_optional_prefix(obj.get("path"))?;
                if path_key.is_some() && path.is_some() {
                    return Err("pathKey and path are mutually exclusive".to_string());
                }
                Ok(ParsedContextTool::GitShow {
                    repo_id,
                    commit_oid,
                    path_key,
                    path,
                })
            }
        };
    }
    let source = normalize_optional_source(obj.get("source"))?;
    if mode == ReviewMode::Staged && source.as_deref() == Some("head") {
        return Err("source must be \"index\" or \"working\" in staged review".to_string());
    }
    match tool {
        "list_files" => {
            let offset = normalize_optional_int(obj.get("offset"), "offset", 0, 1_000_000)?;
            let prefix = normalize_optional_prefix(obj.get("prefix"))?;
            Ok(ParsedContextTool::ListFiles {
                repo_id,
                source,
                offset,
                prefix,
            })
        }
        "read_file" => {
            let path_key = normalize_optional_string(obj.get("pathKey"))?
                .filter(|s| is_valid_uuid(s))
                .ok_or_else(|| "pathKey: must be a valid UUID".to_string())?;
            let start_line =
                normalize_optional_int(obj.get("startLine"), "startLine", 1, 10_000_000)?;
            let end_line = normalize_optional_int(obj.get("endLine"), "endLine", 1, 10_000_000)?;
            if let (Some(s), Some(e)) = (start_line, end_line)
                && e < s
            {
                return Err("endLine must be >= startLine".to_string());
            }
            Ok(ParsedContextTool::ReadFile {
                repo_id,
                source,
                path_key,
                start_line,
                end_line,
            })
        }
        _ => {
            let query = obj
                .get("query")
                .and_then(Value::as_str)
                .filter(|s| {
                    let len = s.chars().count();
                    (2..=200).contains(&len)
                })
                .ok_or_else(|| "query: must be a string between 2 and 200 chars".to_string())?
                .to_string();
            let prefix = normalize_optional_prefix(obj.get("prefix"))?;
            Ok(ParsedContextTool::SearchCode {
                repo_id,
                source,
                query,
                prefix,
            })
        }
    }
}

fn resolve_context_source(
    mode: ReviewMode,
    repo_id: &str,
    requested: Option<&str>,
    repo_sources: &HashMap<String, String>,
) -> String {
    match mode {
        ReviewMode::Codebase => requested
            .map(String::from)
            .or_else(|| repo_sources.get(repo_id).cloned())
            .unwrap_or_else(|| "working".to_string()),
        ReviewMode::Commit => match requested {
            Some("head") | None => "index".to_string(),
            Some(other) => other.to_string(),
        },
        ReviewMode::Staged => requested.unwrap_or("index").to_string(),
        ReviewMode::WorkingTree => requested.unwrap_or("working").to_string(),
        ReviewMode::Range => requested
            .map(String::from)
            .or_else(|| repo_sources.get(repo_id).cloned())
            .unwrap_or_else(|| "index".to_string()),
    }
}

fn mark_read_diff_seen(
    seen: &Arc<Mutex<HashSet<String>>>,
    snapshot_id: &str,
    path_key: &str,
) -> bool {
    let sig = format!("read_diff:{snapshot_id}:{path_key}");
    let mut guard = seen.lock().unwrap_or_else(|e| e.into_inner());
    !guard.insert(sig)
}

struct RunningReview {
    task: Arc<Mutex<TaskSnapshot>>,
    cancel: CancellationToken,
    done_flag: Arc<AtomicBool>,
    done_notify: Arc<Notify>,
    review_id: Arc<Mutex<Option<String>>>,
}

impl RunningReview {
    async fn wait_done(&self) {
        while !self.done_flag.load(Ordering::SeqCst) {
            let notified = self.done_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.done_flag.load(Ordering::SeqCst) {
                break;
            }
            notified.await;
        }
    }
}

struct ReviewRuntime {
    core: CoreHandle,
    snapshots: Vec<Snapshot>,
    profile: ProfileRecord,
    review_id: String,
    review_mode: ReviewMode,
    ai_locale: Locale,
    allow_git_history: bool,
    skill_resources: Option<ActiveSkillResources>,
    repo_names: HashMap<String, String>,
    repo_sources: HashMap<String, String>,
    calls: Arc<AtomicUsize>,
    fetched_diffs: Mutex<HashSet<String>>,
    read_files: Mutex<HashMap<String, ReadFileRecord>>,
    limitations: Mutex<Vec<String>>,
    diff_cache: SharedDiffCache,
    context_cache: Mutex<HashMap<String, Arc<OnceCell<CachedToolResult>>>>,
}

impl ReviewRuntime {
    async fn execute_readonly_tool_call(
        &self,
        tool_call: ToolCall,
        agent_seen_calls: Arc<Mutex<HashSet<String>>>,
        on_progress_detail: Arc<dyn Fn(String) + Send + Sync>,
        allow_subagent: bool,
    ) -> ToolExecutionOutcome {
        let tool_name = tool_call.function.name.as_str();
        let is_codebase = self.review_mode == ReviewMode::Codebase;
        let is_commit = self.review_mode == ReviewMode::Commit;

        if tool_name == "read_diff" {
            if is_codebase {
                return ToolExecutionOutcome {
                    valid: false,
                    duplicate: false,
                    protocol_error: Some(collate_error(
                        "FORBIDDEN_TOOL",
                        "executor.codebaseNoDiffTool",
                        &[],
                    )),
                    content: json!({
                        "error": {
                            "code": "FORBIDDEN_TOOL",
                            "message": ai_t("errors", "executor.codebaseNoDiffTool", &[], self.ai_locale),
                        }
                    })
                    .to_string(),
                    kind: Some("read".to_string()),
                    title: Some("read_diff".to_string()),
                    file_path: None,
                    status: Some("failed".to_string()),
                };
            }
            let (snapshot_id, path_key) = match parse_diff_tool_args(&tool_call.function.arguments)
            {
                Ok(pair) => pair,
                Err(detail) => {
                    return ToolExecutionOutcome {
                        valid: false,
                        duplicate: false,
                        protocol_error: Some(collate_error(
                            "PROVIDER_PROTOCOL_ERROR",
                            "executor.invalidReadDiffArgs",
                            &[],
                        )),
                        content: json!({
                            "error": {
                                "code": "INVALID_ARGUMENT",
                                "message": tool_arg_error_hint("read_diff", self.review_mode, &detail, self.ai_locale),
                            }
                        })
                        .to_string(),
                        kind: Some("read".to_string()),
                        title: Some("read_diff".to_string()),
                        file_path: None,
                        status: Some("failed".to_string()),
                    };
                }
            };
            let snap = self.snapshots.iter().find(|s| s.id == snapshot_id);
            let file = snap.and_then(|s| s.files.iter().find(|f| f.path_key == path_key));
            let (Some(snap), Some(file)) = (snap, file) else {
                return ToolExecutionOutcome {
                    valid: true,
                    duplicate: false,
                    protocol_error: None,
                    content: json!({
                        "error": {
                            "code": "FORBIDDEN_PATH",
                            "message": ai_t("errors", "executor.fileNotInReviewSnapshot", &[], self.ai_locale),
                        }
                    })
                    .to_string(),
                    kind: Some("read".to_string()),
                    title: Some("read_diff".to_string()),
                    file_path: None,
                    status: Some("failed".to_string()),
                };
            };
            if is_excluded(&file.display_path, &self.profile.config.exclusions)
                || file
                    .old_display_path
                    .as_deref()
                    .is_some_and(|op| is_excluded(op, &self.profile.config.exclusions))
            {
                return ToolExecutionOutcome {
                    valid: true,
                    duplicate: false,
                    protocol_error: None,
                    content: json!({
                        "error": {
                            "code": "EXCLUDED_CONTENT",
                            "message": ai_t("errors", "executor.fileExcluded", &[], self.ai_locale),
                        }
                    })
                    .to_string(),
                    kind: Some("read".to_string()),
                    title: Some(format!("read_diff {}", file.display_path)),
                    file_path: None,
                    status: Some("failed".to_string()),
                };
            }
            if file.before.binary
                || file.after.binary
                || file.before.kind == "gitlink"
                || file.after.kind == "gitlink"
            {
                return ToolExecutionOutcome {
                    valid: true,
                    duplicate: false,
                    protocol_error: None,
                    content: json!({
                        "error": {
                            "code": "UNSUPPORTED_CAPABILITY",
                            "message": ai_t("errors", "executor.nonTextNoDiff", &[], self.ai_locale),
                        }
                    })
                    .to_string(),
                    kind: Some("read".to_string()),
                    title: Some(format!("read_diff {}", file.display_path)),
                    file_path: None,
                    status: Some("failed".to_string()),
                };
            }
            let diff_key = format!("{}:{}", snap.id, file.path_key);
            if mark_read_diff_seen(&agent_seen_calls, &snap.id, &file.path_key) {
                return ToolExecutionOutcome {
                    valid: true,
                    duplicate: true,
                    protocol_error: None,
                    content: json!({
                        "notice": ai_t("desktop", "reportAudit.duplicateToolCallNotice", &[], self.ai_locale),
                    })
                    .to_string(),
                    kind: Some("read".to_string()),
                    title: Some(format!("read_diff {}", file.display_path)),
                    file_path: None,
                    status: Some("completed".to_string()),
                };
            }
            let count_s = self.calls.load(Ordering::SeqCst).to_string();
            (on_progress_detail)(desktop_t_params(
                "executor.readingDiff",
                &[("path", &file.display_path), ("count", &count_s)],
            ));

            let cell = {
                let mut guard = self.diff_cache.lock().unwrap_or_else(|e| e.into_inner());
                Arc::clone(
                    guard
                        .entry(diff_key.clone())
                        .or_insert_with(|| Arc::new(OnceCell::new())),
                )
            };
            let resolved = match cell
                .get_or_try_init(|| async {
                    match self
                        .core
                        .call(
                            "snapshot.diff",
                            json!({ "snapshotId": snap.id, "pathKey": file.path_key }),
                        )
                        .await
                    {
                        Ok(val) => {
                            let before: Content = val
                                .get("before")
                                .cloned()
                                .and_then(|v| serde_json::from_value(v).ok())
                                .unwrap_or_else(Content::absent);
                            let after: Content = val
                                .get("after")
                                .cloned()
                                .and_then(|v| serde_json::from_value(v).ok())
                                .unwrap_or_else(Content::absent);
                            if (before.truncated && before.text.is_none())
                                || (after.truncated && after.text.is_none())
                            {
                                return Ok(CachedToolResult {
                                    status: "failed".to_string(),
                                    file_path: None,
                                    error_code: Some("CONTENT_LIMIT".to_string()),
                                    content: json!({
                                        "error": {
                                            "code": "CONTENT_LIMIT",
                                            "message": format!(
                                                "File diff exceeds size limit: {}",
                                                file.display_path
                                            )
                                        }
                                    }),
                                });
                            }
                            let (patch, patch_truncated) = truncate_patch_utf8(
                                unified_patch(
                                    &file.display_path,
                                    file.old_display_path.as_deref(),
                                    &file.change,
                                    &before,
                                    &after,
                                ),
                                MAX_TOOL_DIFF_PATCH_BYTES,
                            );
                            Ok(CachedToolResult {
                                status: "completed".to_string(),
                                file_path: Some(file.display_path.clone()),
                                error_code: None,
                                content: json!({
                                    "snapshotId": snap.id,
                                    "repoId": snap.repo_id,
                                    "path": file.display_path,
                                    "oldPath": file.old_display_path,
                                    "change": file.change,
                                    "truncated": before.truncated || after.truncated || patch_truncated,
                                    "patch": patch,
                                }),
                            })
                        }
                        Err(e) => {
                            let failed = CachedToolResult {
                                status: "failed".to_string(),
                                file_path: None,
                                error_code: Some(e.code.clone()),
                                content: json!({ "error": { "code": e.code, "message": e.message } }),
                            };
                            if is_cacheable_tool_error(&e.code) {
                                Ok(failed)
                            } else {
                                Err(failed)
                            }
                        }
                    }
                })
                .await
            {
                Ok(v) => v.clone(),
                Err(v) => v,
            };

            // 同批次多模型共享只读 diff_cache，但每个模型独立记录自己的已读 diff 与去重后的失败限制。
            if resolved.status == "completed" {
                self.fetched_diffs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(diff_key.clone());
            } else if let Some(ref code) = resolved.error_code {
                push_unique_limitation(
                    &self.limitations,
                    ai_t(
                        "desktop",
                        "reportAudit.limitationDiffReadFailed",
                        &[("path", &file.display_path), ("code", code)],
                        self.ai_locale,
                    ),
                );
            }

            return ToolExecutionOutcome {
                valid: true,
                duplicate: false,
                protocol_error: None,
                content: resolved.content.to_string(),
                kind: Some("read".to_string()),
                title: Some(format!("read_diff {}", file.display_path)),
                file_path: resolved.file_path.clone(),
                status: Some(resolved.status.clone()),
            };
        }

        if tool_name == "list_skill_files"
            && let Some(ref sr) = self.skill_resources
        {
            if let Err(detail) = parse_tool_args_object(&tool_call.function.arguments) {
                return ToolExecutionOutcome {
                    valid: false,
                    duplicate: false,
                    protocol_error: Some(collate_error(
                        "PROVIDER_PROTOCOL_ERROR",
                        "executor.invalidContextToolArgs",
                        &[],
                    )),
                    content: json!({
                        "error": {
                            "code": "INVALID_ARGUMENT",
                            "message": tool_arg_error_hint("list_skill_files", self.review_mode, &detail, self.ai_locale),
                        }
                    })
                    .to_string(),
                    kind: Some("search".to_string()),
                    title: Some("list_skill_files".to_string()),
                    file_path: None,
                    status: Some("failed".to_string()),
                };
            }
            {
                let mut guard = agent_seen_calls.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.insert("list_skill_files:{}".to_string()) {
                    return ToolExecutionOutcome {
                        valid: true,
                        duplicate: true,
                        protocol_error: None,
                        content: json!({
                            "notice": ai_t("desktop", "reportAudit.duplicateToolCallNotice", &[], self.ai_locale),
                        })
                        .to_string(),
                        kind: Some("search".to_string()),
                        title: Some("list_skill_files".to_string()),
                        file_path: None,
                        status: Some("completed".to_string()),
                    };
                }
            }
            let count_s = self.calls.load(Ordering::SeqCst).to_string();
            (on_progress_detail)(desktop_t_params(
                "executor.readingContextStep",
                &[("count", &count_s)],
            ));
            return ToolExecutionOutcome {
                valid: true,
                duplicate: false,
                protocol_error: None,
                content: json!({
                    "source": "skill-directory",
                    "result": {
                        "files": sr.extra_files,
                        "totalFiles": sr.extra_files.len(),
                        "truncated": sr.extra_files_truncated,
                    }
                })
                .to_string(),
                kind: Some("search".to_string()),
                title: Some("list_skill_files".to_string()),
                file_path: None,
                status: Some("completed".to_string()),
            };
        }

        if tool_name == "read_skill_file"
            && let Some(ref sr) = self.skill_resources
        {
            let (rel_path, start_line, end_line) = match parse_skill_file_tool_args(
                &tool_call.function.arguments,
            ) {
                Ok(v) => v,
                Err(detail) => {
                    return ToolExecutionOutcome {
                            valid: false,
                            duplicate: false,
                            protocol_error: Some(collate_error(
                                "PROVIDER_PROTOCOL_ERROR",
                                "executor.invalidContextToolArgs",
                                &[],
                            )),
                            content: json!({
                                "error": {
                                    "code": "INVALID_ARGUMENT",
                                    "message": tool_arg_error_hint("read_skill_file", self.review_mode, &detail, self.ai_locale),
                                }
                            })
                            .to_string(),
                            kind: Some("read".to_string()),
                            title: Some("read_skill_file".to_string()),
                            file_path: None,
                            status: Some("failed".to_string()),
                        };
                }
            };
            let key_payload = json!({
                "path": rel_path,
                "startLine": start_line,
                "endLine": end_line,
            })
            .to_string();
            let call_sig = format!("read_skill_file:{key_payload}");
            {
                let mut guard = agent_seen_calls.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.insert(call_sig) {
                    return ToolExecutionOutcome {
                        valid: true,
                        duplicate: true,
                        protocol_error: None,
                        content: json!({
                            "notice": ai_t("desktop", "reportAudit.duplicateToolCallNotice", &[], self.ai_locale),
                        })
                        .to_string(),
                        kind: Some("read".to_string()),
                        title: Some(format!("read_skill_file {rel_path}")),
                        file_path: None,
                        status: Some("completed".to_string()),
                    };
                }
            }
            let count_s = self.calls.load(Ordering::SeqCst).to_string();
            (on_progress_detail)(desktop_t_params(
                "executor.readingContextStep",
                &[("count", &count_s)],
            ));
            let cache_key = format!("skill.read:{key_payload}");
            let cell = {
                let mut guard = self.context_cache.lock().unwrap_or_else(|e| e.into_inner());
                Arc::clone(
                    guard
                        .entry(cache_key)
                        .or_insert_with(|| Arc::new(OnceCell::new())),
                )
            };
            let dir = sr.dir.clone();
            let rel_for_task = rel_path.clone();
            let resolved = match cell
                .get_or_try_init(|| async move {
                    let res = tokio::task::spawn_blocking(move || {
                        SkillStore::read_skill_file_in_dir(
                            &dir,
                            &rel_for_task,
                            start_line,
                            end_line,
                        )
                    })
                    .await
                    .map_err(|_| CachedToolResult {
                        status: "failed".to_string(),
                        content: json!({
                            "error": {
                                "code": "INTERNAL_ERROR",
                                "message": "failed to read skill file",
                            }
                        }),
                        file_path: None,
                        error_code: Some("INTERNAL_ERROR".to_string()),
                    })?;
                    match res {
                        Ok(result) => Ok(CachedToolResult {
                            status: "completed".to_string(),
                            content: result,
                            file_path: None,
                            error_code: None,
                        }),
                        Err(e) => {
                            let cacheable = is_cacheable_tool_error(&e.code);
                            let failed = CachedToolResult {
                                status: "failed".to_string(),
                                content: json!({
                                    "error": {
                                        "code": e.code,
                                        "message": e.message,
                                    }
                                }),
                                file_path: None,
                                error_code: Some(e.code),
                            };
                            if cacheable { Ok(failed) } else { Err(failed) }
                        }
                    }
                })
                .await
            {
                Ok(v) => v.clone(),
                Err(v) => v,
            };
            return ToolExecutionOutcome {
                valid: true,
                duplicate: false,
                protocol_error: None,
                content: json!({ "source": "skill-directory", "result": resolved.content })
                    .to_string(),
                kind: Some("read".to_string()),
                title: Some(format!("read_skill_file {rel_path}")),
                file_path: None,
                status: Some(resolved.status),
            };
        }

        let is_allowed_context_tool =
            matches!(tool_name, "list_files" | "read_file" | "search_code")
                || (self.allow_git_history
                    && matches!(tool_name, "git_log" | "git_blame" | "git_show"));
        if !is_allowed_context_tool {
            return ToolExecutionOutcome {
                valid: false,
                duplicate: false,
                protocol_error: Some(collate_error(
                    "FORBIDDEN_TOOL",
                    "executor.forbiddenTool",
                    &[],
                )),
                content: json!({
                    "error": {
                        "code": "FORBIDDEN_TOOL",
                        "message": forbidden_tool_hint(
                            tool_name,
                            self.review_mode,
                            self.ai_locale,
                            allow_subagent,
                            self.allow_git_history,
                            self.skill_resources.is_some(),
                        ),
                    }
                })
                .to_string(),
                kind: Some("search".to_string()),
                title: Some(tool_name.to_string()),
                file_path: None,
                status: Some("failed".to_string()),
            };
        }

        let ctx_call = match parse_context_tool_args(
            tool_name,
            &tool_call.function.arguments,
            self.review_mode,
        ) {
            Ok(v) => v,
            Err(detail) => {
                return ToolExecutionOutcome {
                    valid: false,
                    duplicate: false,
                    protocol_error: Some(collate_error(
                        "PROVIDER_PROTOCOL_ERROR",
                        "executor.invalidContextToolArgs",
                        &[],
                    )),
                    content: json!({
                        "error": {
                            "code": "INVALID_ARGUMENT",
                            "message": tool_arg_error_hint(tool_name, self.review_mode, &detail, self.ai_locale),
                        }
                    })
                    .to_string(),
                    kind: Some(if tool_name == "read_file" {
                        "read".to_string()
                    } else {
                        "search".to_string()
                    }),
                    title: Some(tool_name.to_string()),
                    file_path: None,
                    status: Some("failed".to_string()),
                };
            }
        };

        let resolved_source = resolve_context_source(
            self.review_mode,
            ctx_call.repo_id(),
            ctx_call.requested_source(),
            &self.repo_sources,
        );

        let core_payload = match &ctx_call {
            ParsedContextTool::ListFiles {
                repo_id,
                offset,
                prefix,
                ..
            } => {
                let mut m = Map::new();
                m.insert("repoId".to_string(), json!(repo_id));
                m.insert("source".to_string(), json!(resolved_source));
                if let Some(o) = offset {
                    m.insert("offset".to_string(), json!(o));
                }
                if let Some(p) = prefix {
                    m.insert("prefix".to_string(), json!(p));
                }
                Value::Object(m)
            }
            ParsedContextTool::ReadFile {
                repo_id,
                path_key,
                start_line,
                end_line,
                ..
            } => {
                let mut m = Map::new();
                m.insert("repoId".to_string(), json!(repo_id));
                m.insert("source".to_string(), json!(resolved_source));
                m.insert("pathKey".to_string(), json!(path_key));
                if let Some(s) = start_line {
                    m.insert("startLine".to_string(), json!(s));
                }
                if let Some(e) = end_line {
                    m.insert("endLine".to_string(), json!(e));
                }
                Value::Object(m)
            }
            ParsedContextTool::SearchCode {
                repo_id,
                query,
                prefix,
                ..
            } => {
                let mut m = Map::new();
                m.insert("repoId".to_string(), json!(repo_id));
                m.insert("source".to_string(), json!(resolved_source));
                m.insert("query".to_string(), json!(query));
                if let Some(p) = prefix {
                    m.insert("prefix".to_string(), json!(p));
                }
                Value::Object(m)
            }
            ParsedContextTool::GitLog {
                repo_id,
                path_key,
                prefix,
                limit,
                grep,
            } => {
                let mut m = Map::new();
                m.insert("repoId".to_string(), json!(repo_id));
                if let Some(k) = path_key {
                    m.insert("pathKey".to_string(), json!(k));
                }
                if let Some(p) = prefix {
                    m.insert("prefix".to_string(), json!(p));
                }
                if let Some(l) = limit {
                    m.insert("limit".to_string(), json!(l));
                }
                if let Some(g) = grep {
                    m.insert("grep".to_string(), json!(g));
                }
                Value::Object(m)
            }
            ParsedContextTool::GitBlame {
                repo_id,
                path_key,
                start_line,
                end_line,
            } => {
                let mut m = Map::new();
                m.insert("repoId".to_string(), json!(repo_id));
                m.insert("pathKey".to_string(), json!(path_key));
                if let Some(s) = start_line {
                    m.insert("startLine".to_string(), json!(s));
                }
                if let Some(e) = end_line {
                    m.insert("endLine".to_string(), json!(e));
                }
                Value::Object(m)
            }
            ParsedContextTool::GitShow {
                repo_id,
                commit_oid,
                path_key,
                path,
            } => {
                let mut m = Map::new();
                m.insert("repoId".to_string(), json!(repo_id));
                m.insert("commitOid".to_string(), json!(commit_oid));
                if let Some(k) = path_key {
                    m.insert("pathKey".to_string(), json!(k));
                }
                if let Some(p) = path {
                    m.insert("path".to_string(), json!(p));
                }
                Value::Object(m)
            }
        };

        let payload_str = core_payload.to_string();
        let call_sig = format!("{}:{payload_str}", ctx_call.tool_name());
        {
            let mut guard = agent_seen_calls.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.insert(call_sig) {
                return ToolExecutionOutcome {
                    valid: true,
                    duplicate: true,
                    protocol_error: None,
                    content: json!({
                        "notice": ai_t("desktop", "reportAudit.duplicateToolCallNotice", &[], self.ai_locale),
                    })
                    .to_string(),
                    kind: Some(if ctx_call.tool_name() == "read_file" {
                        "read".to_string()
                    } else {
                        "search".to_string()
                    }),
                    title: Some(ctx_call.tool_name().to_string()),
                    file_path: None,
                    status: Some("completed".to_string()),
                };
            }
        }

        let count_s = self.calls.load(Ordering::SeqCst).to_string();
        (on_progress_detail)(desktop_t_params(
            if is_codebase {
                "executor.exploringStep"
            } else {
                "executor.readingContextStep"
            },
            &[("count", &count_s)],
        ));

        let cache_key = format!("{}:{payload_str}", ctx_call.core_method());
        let cell = {
            let mut guard = self.context_cache.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(
                guard
                    .entry(cache_key)
                    .or_insert_with(|| Arc::new(OnceCell::new())),
            )
        };
        let core_method = ctx_call.core_method();
        let repo_id_owned = ctx_call.repo_id().to_string();
        let resolved = match cell
            .get_or_try_init(|| async {
                let mut req = core_payload.clone();
                if let Some(obj) = req.as_object_mut() {
                    obj.insert("reviewId".to_string(), json!(self.review_id));
                }
                match self.core.call(core_method, req).await {
                    Ok(result) => {
                        let file_path = if core_method == "context.read"
                            && result.get("kind").and_then(Value::as_str) != Some("absent")
                        {
                            result.get("path").and_then(Value::as_str).map(String::from)
                        } else {
                            None
                        };
                        Ok(CachedToolResult {
                            status: "completed".to_string(),
                            content: result,
                            file_path,
                            error_code: None,
                        })
                    }
                    Err(e) => {
                        let msg = if e.code == "FORBIDDEN_PATH" {
                            ai_t("errors", "executor.pathOutOfTaskScope", &[], self.ai_locale)
                        } else {
                            e.message.clone()
                        };
                        let cacheable = is_cacheable_tool_error(&e.code);
                        let failed = CachedToolResult {
                            status: "failed".to_string(),
                            content: json!({ "error": { "code": e.code, "message": msg } }),
                            file_path: None,
                            error_code: Some(e.code),
                        };
                        if cacheable { Ok(failed) } else { Err(failed) }
                    }
                }
            })
            .await
        {
            Ok(v) => v.clone(),
            Err(v) => v,
        };

        // 统一在 OnceCell 外部记录已读文件与去重限制，确保缓存命中与断点续跑行为完全一致。
        if resolved.status == "completed"
            && core_method == "context.read"
            && let Some(ref fp) = resolved.file_path
        {
            let repo_name = self
                .repo_names
                .get(&repo_id_owned)
                .cloned()
                .unwrap_or_default();
            self.read_files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    format!("{repo_id_owned}:{fp}"),
                    ReadFileRecord {
                        repo_id: repo_id_owned.clone(),
                        repo_name,
                        path: fp.clone(),
                    },
                );
        } else if let Some(ref code) = resolved.error_code {
            push_unique_limitation(
                &self.limitations,
                ai_t(
                    "desktop",
                    "reportAudit.limitationContextReadFailed",
                    &[("code", code)],
                    self.ai_locale,
                ),
            );
        }

        let source_tag = if ctx_call.is_git_history() {
            "git-history"
        } else if is_codebase {
            if resolved_source == "working" {
                "codebase-working-tree"
            } else {
                "codebase-head-tree"
            }
        } else if self.review_mode == ReviewMode::WorkingTree {
            if resolved_source == "working" {
                "frozen-working-tree"
            } else {
                "fixed-head-tree"
            }
        } else if self.review_mode == ReviewMode::Range {
            if resolved_source == "working" {
                "range-working-tree"
            } else {
                "range-head-tree"
            }
        } else if resolved_source == "working" {
            "frozen-working; not part of staged changes"
        } else if is_commit {
            "fixed-commit-tree"
        } else {
            "fixed-index-context"
        };

        let title = match &ctx_call {
            ParsedContextTool::SearchCode { query, .. } => {
                let short: String = query.chars().take(32).collect();
                format!("search_code \"{short}\"")
            }
            ParsedContextTool::ListFiles { prefix, .. } => match prefix {
                Some(p) => format!("list_files {p}"),
                None => "list_files".to_string(),
            },
            ParsedContextTool::ReadFile { .. } => match &resolved.file_path {
                Some(fp) => format!("read_file {fp}"),
                None => "read_file".to_string(),
            },
            ParsedContextTool::GitLog { prefix, grep, .. } => match (prefix, grep) {
                (Some(p), _) => format!("git_log {p}"),
                (None, Some(g)) => {
                    let short: String = g.chars().take(24).collect();
                    format!("git_log \"{short}\"")
                }
                (None, None) => "git_log".to_string(),
            },
            ParsedContextTool::GitBlame { .. } => {
                match resolved.content.get("path").and_then(Value::as_str) {
                    Some(fp) => format!("git_blame {fp}"),
                    None => "git_blame".to_string(),
                }
            }
            ParsedContextTool::GitShow { commit_oid, .. } => {
                let short: String = commit_oid.chars().take(7).collect();
                format!("git_show {short}")
            }
        };

        ToolExecutionOutcome {
            valid: true,
            duplicate: false,
            protocol_error: None,
            content: json!({ "source": source_tag, "result": resolved.content }).to_string(),
            kind: Some(
                if matches!(ctx_call.tool_name(), "read_file" | "git_blame" | "git_show") {
                    "read".to_string()
                } else {
                    "search".to_string()
                },
            ),
            title: Some(title),
            file_path: resolved.file_path.clone(),
            status: Some(resolved.status.clone()),
        }
    }
}

pub type ReviewEmitFn = Arc<dyn Fn(Value) + Send + Sync>;
pub type MessageStreamEmitFn = Arc<dyn Fn(MessageStreamEvent) + Send + Sync>;

struct AuxiliaryTask {
    workspace_id: Option<String>,
    cancel: CancellationToken,
    done_flag: Arc<AtomicBool>,
    done_notify: Arc<Notify>,
}

impl AuxiliaryTask {
    async fn wait_done(&self) {
        while !self.done_flag.load(Ordering::SeqCst) {
            let notified = self.done_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.done_flag.load(Ordering::SeqCst) {
                break;
            }
            notified.await;
        }
    }
}

/// 审查任务生命周期观察者（用于解耦桌面端音效提示等宿主行为，保持 `collate-engine` 零桌面依赖）。
pub trait ReviewLifecycleObserver: Send + Sync {
    fn register_batch(&self, batch_id: &str, task_ids: &[String]);
    fn register_task(&self, task_id: &str, batch_id: Option<&str>);
    fn on_task_finished(&self, task_id: &str, batch_id: Option<&str>, state: &str, suppress: bool);
}

/// 原生 Rust LLM 流式执行器：管理审查任务、提交消息流式生成、规则归纳、图表修复与连通性测试。
pub struct Executor {
    core: CoreHandle,
    credentials: Arc<ProfileCredentialService>,
    skills: Arc<SkillStore>,
    emit_review: ReviewEmitFn,
    emit_message_stream: MessageStreamEmitFn,
    running: Arc<Mutex<HashMap<String, Arc<RunningReview>>>>,
    checkpoints: Arc<Mutex<HashMap<String, ReviewCheckpoint>>>,
    concurrency_pool: Arc<ConcurrencyPool>,
    auxiliary: Arc<Mutex<HashMap<String, Arc<AuxiliaryTask>>>>,
    message_tasks: Arc<Mutex<HashMap<String, CancellationToken>>>,
    early_cancelled_messages: Arc<Mutex<HashMap<String, Instant>>>,
    cancelling_all: Arc<AtomicBool>,
    lifecycle_observer: Option<Arc<dyn ReviewLifecycleObserver>>,
    #[cfg(test)]
    osv_base_url_override: Option<String>,
}

impl Executor {
    pub fn new(
        core: CoreHandle,
        credentials: Arc<ProfileCredentialService>,
        skills: Arc<SkillStore>,
        emit_review: ReviewEmitFn,
        emit_message_stream: MessageStreamEmitFn,
    ) -> Self {
        Self {
            core,
            credentials,
            skills,
            emit_review,
            emit_message_stream,
            running: Arc::new(Mutex::new(HashMap::new())),
            checkpoints: Arc::new(Mutex::new(HashMap::new())),
            concurrency_pool: Arc::new(ConcurrencyPool::default()),
            auxiliary: Arc::new(Mutex::new(HashMap::new())),
            message_tasks: Arc::new(Mutex::new(HashMap::new())),
            early_cancelled_messages: Arc::new(Mutex::new(HashMap::new())),
            cancelling_all: Arc::new(AtomicBool::new(false)),
            lifecycle_observer: None,
            #[cfg(test)]
            osv_base_url_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_osv_base_url(mut self, base_url: String) -> Self {
        self.osv_base_url_override = Some(base_url);
        self
    }

    pub fn with_lifecycle_observer<T: ReviewLifecycleObserver + 'static>(
        mut self,
        observer: Arc<T>,
    ) -> Self {
        self.lifecycle_observer = Some(observer);
        self
    }

    fn notify_review_finished(&self, running_bg: &RunningReview, outcome_ok: bool) {
        let Some(observer) = self.lifecycle_observer.as_ref() else {
            return;
        };
        let (task_id, batch_id, raw_state) = {
            let t = running_bg.task.lock().unwrap_or_else(|e| e.into_inner());
            (t.task_id.clone(), t.batch_id.clone(), t.state.clone())
        };
        let final_state = match raw_state.as_str() {
            "completed" | "failed" | "cancelled" => raw_state.as_str(),
            _ if outcome_ok => "completed",
            _ if running_bg.cancel.is_cancelled() => "cancelled",
            _ => "failed",
        };
        let suppress = self.cancelling_all.load(Ordering::SeqCst);
        observer.on_task_finished(&task_id, batch_id.as_deref(), final_state, suppress);
    }

    fn save_checkpoint(&self, mut cp: ReviewCheckpoint) {
        let keep_id = cp.task_id.clone();
        cp.saved_at = Instant::now();
        let mut guard = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(keep_id.clone(), cp);
        loop {
            let total_bytes: usize = guard.values().map(ReviewCheckpoint::estimated_bytes).sum();
            let over_count = guard.len() > MAX_RESUMABLE_CHECKPOINTS;
            let over_bytes = total_bytes > MAX_RESUMABLE_CHECKPOINT_BYTES && guard.len() > 1;
            if !over_count && !over_bytes {
                break;
            }
            let oldest = guard
                .iter()
                .filter(|(k, _)| k.as_str() != keep_id.as_str())
                .min_by_key(|(_, v)| v.saved_at)
                .map(|(k, _)| k.clone());
            let Some(evict_id) = oldest else {
                break;
            };
            guard.remove(&evict_id);
        }
    }

    fn remove_checkpoint(&self, task_id: &str) -> Option<ReviewCheckpoint> {
        self.checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id)
    }

    pub fn has_active_tasks(&self) -> bool {
        let has_running = !self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        let has_aux = !self
            .auxiliary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        has_running || has_aux
    }

    pub fn has_active_tasks_for_workspace(&self, workspace_id: &str) -> bool {
        let has_running = {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard.values().any(|r| {
                r.task
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .workspace_id
                    == workspace_id
            })
        };
        if has_running {
            return true;
        }
        let guard = self.auxiliary.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .any(|aux| aux.workspace_id.as_deref() == Some(workspace_id))
    }

    async fn resolve_exclusions(&self, profile: &ProfileRecord) -> Vec<String> {
        if let Ok(saved) = self
            .core
            .call("settings.get", json!({ "key": "exclusions" }))
            .await
            && let Some(arr) = saved.as_array()
            && arr.iter().all(Value::is_string)
        {
            return arr
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
        }
        if !profile.config.exclusions.is_empty() {
            return profile.config.exclusions.clone();
        }
        DEFAULT_EXCLUSIONS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    async fn load_profile(
        &self,
        id: &str,
        model_override: Option<&str>,
    ) -> Result<ProfileRecord, AppError> {
        let profiles_val = self.core.call("profiles.list", json!({})).await?;
        let profiles: Vec<ProfileRecord> = serde_json::from_value(profiles_val).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        let mut profile = profiles.into_iter().find(|p| p.id == id).ok_or_else(|| {
            collate_error("EXECUTOR_NOT_CONFIGURED", "profiles.notConfigured", &[])
        })?;
        if profile.config.max_input_bytes == 0 {
            return Err(collate_error(
                "POLICY_REQUIRED",
                "profiles.policyRequired",
                &[],
            ));
        }
        profile.config.exclusions = self.resolve_exclusions(&profile).await;
        profile.config.apply_model_settings(model_override);
        Ok(profile)
    }

    fn new_auxiliary_token(
        &self,
        workspace_id: Option<String>,
    ) -> Result<(String, CancellationToken), AppError> {
        if self.cancelling_all.load(Ordering::SeqCst) {
            return Err(collate_error("CANCELLED", "executor.closingCancelled", &[]));
        }
        let id = Uuid::new_v4().to_string();
        let token = CancellationToken::new();
        let aux = Arc::new(AuxiliaryTask {
            workspace_id: workspace_id.filter(|s| !s.is_empty()),
            cancel: token.clone(),
            done_flag: Arc::new(AtomicBool::new(false)),
            done_notify: Arc::new(Notify::new()),
        });
        self.auxiliary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), aux);
        Ok((id, token))
    }

    fn remove_auxiliary_token(&self, id: &str) {
        let removed = self
            .auxiliary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        if let Some(aux) = removed {
            aux.done_flag.store(true, Ordering::SeqCst);
            aux.done_notify.notify_waiters();
        }
    }

    pub fn cancel_message(&self, request_id: &str) -> bool {
        let token = self
            .message_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(request_id)
            .cloned();
        if let Some(t) = token {
            t.cancel();
            return true;
        }
        let now = Instant::now();
        {
            let mut guard = self
                .early_cancelled_messages
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|_, ts| now.duration_since(*ts) < Duration::from_secs(5));
            guard.insert(request_id.to_string(), now);
        }
        false
    }

    pub async fn cancel(&self, id: &str) {
        let target = {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(id).cloned().or_else(|| {
                guard
                    .values()
                    .find(|r| {
                        r.review_id
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_deref()
                            == Some(id)
                    })
                    .cloned()
            })
        };
        let Some(running) = target else {
            return;
        };
        let snap = {
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.state = "cancel_requested".to_string();
            serde_json::to_value(&*t).unwrap_or(Value::Null)
        };
        (self.emit_review)(snap);
        running.cancel.cancel();
        running.wait_done().await;
    }

    pub async fn cancel_workspace(&self, workspace_id: &str) {
        let aux_list: Vec<Arc<AuxiliaryTask>> = self
            .auxiliary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|aux| aux.workspace_id.as_deref() == Some(workspace_id))
            .cloned()
            .collect();
        for aux in &aux_list {
            aux.cancel.cancel();
        }
        let running_list: Vec<Arc<RunningReview>> = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|r| {
                r.task
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .workspace_id
                    == workspace_id
            })
            .cloned()
            .collect();
        for running in &running_list {
            let snap = {
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.state = "cancel_requested".to_string();
                serde_json::to_value(&*t).unwrap_or(Value::Null)
            };
            (self.emit_review)(snap);
            running.cancel.cancel();
        }
        for running in &running_list {
            running.wait_done().await;
        }
        for aux in &aux_list {
            aux.wait_done().await;
        }
    }

    pub async fn cancel_all(&self) {
        self.cancelling_all.store(true, Ordering::SeqCst);
        let aux_list: Vec<Arc<AuxiliaryTask>> = self
            .auxiliary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for aux in &aux_list {
            aux.cancel.cancel();
        }
        let running_list: Vec<Arc<RunningReview>> = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for running in &running_list {
            let snap = {
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.state = "cancel_requested".to_string();
                serde_json::to_value(&*t).unwrap_or(Value::Null)
            };
            (self.emit_review)(snap);
            running.cancel.cancel();
        }
        for running in &running_list {
            running.wait_done().await;
        }
        for aux in &aux_list {
            aux.wait_done().await;
        }
    }

    pub fn resume_accepting(&self) {
        self.cancelling_all.store(false, Ordering::SeqCst);
    }

    pub async fn tasks(&self, workspace_id: &str) -> Result<Value, AppError> {
        let saved = self
            .core
            .call("reviews.listTasks", json!({ "workspaceId": workspace_id }))
            .await?;
        let live_entries: Vec<(String, Option<String>, Value)> = {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .values()
                .filter_map(|r| {
                    let t = r.task.lock().unwrap_or_else(|e| e.into_inner());
                    if t.workspace_id != workspace_id {
                        return None;
                    }
                    let rev_id = r
                        .review_id
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    Some((t.task_id.clone(), rev_id, serde_json::to_value(&*t).ok()?))
                })
                .collect()
        };
        let mut out: Vec<Value> = live_entries.iter().map(|(_, _, v)| v.clone()).collect();
        let mut live_ids: HashSet<&str> = HashSet::new();
        for (tid, rid, _) in &live_entries {
            live_ids.insert(tid.as_str());
            if let Some(rev) = rid.as_deref() {
                live_ids.insert(rev);
            }
        }
        if let Some(arr) = saved.as_array() {
            let cp_meta: HashMap<String, Value> = {
                let guard = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .values()
                    .filter(|cp| cp.workspace_id == workspace_id)
                    .map(|cp| {
                        let mut m = Map::new();
                        m.insert("resumable".to_string(), json!(true));
                        if let Some(ref bid) = cp.batch_id {
                            m.insert("batchId".to_string(), json!(bid));
                        }
                        m.insert("profileId".to_string(), json!(cp.profile_id));
                        m.insert("model".to_string(), json!(cp.model));
                        if !cp.usage_total.is_empty() {
                            m.insert("usage".to_string(), Value::Object(cp.usage_total.clone()));
                        }
                        if cp.total_calls > 0 {
                            m.insert("toolCalls".to_string(), json!(cp.total_calls));
                        }
                        m.insert("elapsedMs".to_string(), json!(cp.elapsed_ms));
                        if let Some(ref orch) = cp.orchestration_state {
                            m.insert(
                                "orchestration".to_string(),
                                serde_json::to_value(orch).unwrap_or(Value::Null),
                            );
                        }
                        (cp.task_id.clone(), Value::Object(m))
                    })
                    .collect()
            };
            let current_session = self.core.session();
            for item in arr {
                let tid = item.get("taskId").and_then(Value::as_str).unwrap_or("");
                if !live_ids.contains(tid) {
                    let mut entry = item.clone();
                    if let Some(obj) = entry.as_object_mut() {
                        let state = obj.get("state").and_then(Value::as_str).unwrap_or("");
                        let active = matches!(
                            state,
                            "queued" | "preparing" | "running" | "finalizing" | "cancel_requested"
                        );
                        let owner = obj.get("ownerSession").and_then(Value::as_str);
                        if active && owner.is_some_and(|s| s != current_session) {
                            obj.insert("external".to_string(), json!(true));
                        }
                        if let Some(extra) = cp_meta.get(tid).and_then(Value::as_object) {
                            for (k, v) in extra {
                                obj.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                        }
                    }
                    out.push(entry);
                }
            }
        }
        Ok(Value::Array(out))
    }

    async fn finalize_failed_review(&self, running_bg: &Arc<RunningReview>, err: AppError) {
        let cancelled = running_bg.cancel.is_cancelled();
        let next_state = if cancelled { "cancelled" } else { "failed" };
        {
            let mut t = running_bg.task.lock().unwrap_or_else(|e| e.into_inner());
            t.state = next_state.to_string();
            t.error = Some(err.clone());
        }
        let maybe_rev_id = running_bg
            .review_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(rev_id) = maybe_rev_id {
            let method = if cancelled {
                "reviews.cancel"
            } else {
                "reviews.fail"
            };
            match self
                .core
                .call(method, json!({ "reviewId": rev_id, "error": err }))
                .await
            {
                Ok(auth) => {
                    let mut completed = false;
                    {
                        let mut t = running_bg.task.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = auth.get("state").and_then(Value::as_str) {
                            t.state = s.to_string();
                            completed = s == "completed";
                        }
                        if let Some(rid) = auth.get("reportId").and_then(Value::as_str) {
                            t.report_id = Some(rid.to_string());
                        }
                        if completed {
                            t.resumable = None;
                        }
                    }
                    if completed {
                        self.remove_checkpoint(&rev_id);
                    }
                }
                Err(_) => {
                    let mut t = running_bg.task.lock().unwrap_or_else(|e| e.into_inner());
                    t.error = Some(collate_error(
                        "STORAGE_ERROR",
                        "storage.saveFailedAfterFinish",
                        &[],
                    ));
                }
            }
        }
        let snap = {
            let t = running_bg.task.lock().unwrap_or_else(|e| e.into_inner());
            serde_json::to_value(&*t).unwrap_or(Value::Null)
        };
        (self.emit_review)(snap);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_review_task(
        self: &Arc<Self>,
        task_id: String,
        workspace_id: String,
        repositories: Vec<Value>,
        intent: String,
        profile_id: String,
        model: Option<String>,
        skill_id: Option<String>,
        batch_id: Option<String>,
        prepared_snapshots: PreparedSnapshots,
        shared_diff_cache: SharedDiffCache,
        batch_dep_audit: Option<Arc<SharedBatchDependencyAudit>>,
        review_mode: ReviewMode,
    ) -> Value {
        let initial_progress = match review_mode {
            ReviewMode::Commit => desktop_t("executor.capturingCommit"),
            ReviewMode::Codebase => desktop_t("executor.scanningRepo"),
            ReviewMode::Staged | ReviewMode::WorkingTree | ReviewMode::Range => {
                desktop_t("executor.capturingStaged")
            }
        };

        let initial_task = TaskSnapshot {
            task_id: task_id.clone(),
            workspace_id: workspace_id.clone(),
            state: "capturing".to_string(),
            batch_id: batch_id.clone(),
            profile_id: Some(profile_id.clone()),
            model: model.clone(),
            snapshot_ids: None,
            report_id: None,
            shared_report_id: None,
            review_id: None,
            preview: Some(String::new()),
            progress: Some(initial_progress),
            error: None,
            usage: None,
            tool_calls: None,
            elapsed_ms: None,
            resumable: None,
            orchestration: None,
        };
        let initial_json = serde_json::to_value(&initial_task).unwrap_or(Value::Null);

        let running_entry = Arc::new(RunningReview {
            task: Arc::new(Mutex::new(initial_task)),
            cancel: CancellationToken::new(),
            done_flag: Arc::new(AtomicBool::new(false)),
            done_notify: Arc::new(Notify::new()),
            review_id: Arc::new(Mutex::new(None)),
        });

        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id.clone(), Arc::clone(&running_entry));
        (self.emit_review)(initial_json.clone());

        let exec = Arc::clone(self);
        let running_bg = Arc::clone(&running_entry);
        let task_id_bg = task_id.clone();
        tokio::spawn(async move {
            let outcome = exec
                .run_review(
                    workspace_id,
                    repositories,
                    intent,
                    profile_id,
                    model,
                    skill_id,
                    batch_id,
                    prepared_snapshots,
                    shared_diff_cache,
                    batch_dep_audit,
                    Arc::clone(&running_bg),
                )
                .await;
            let outcome_ok = match outcome {
                Ok(()) => true,
                Err(err) => {
                    exec.finalize_failed_review(&running_bg, err).await;
                    false
                }
            };
            exec.notify_review_finished(&running_bg, outcome_ok);
            exec.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&task_id_bg);
            running_bg.done_flag.store(true, Ordering::SeqCst);
            running_bg.done_notify.notify_waiters();
        });

        initial_json
    }

    /// 从进程内断点继续执行失败或已停止的审查任务：原样衔接未完成轮次，不丢弃先前上下文与工具结果。
    pub async fn resume(self: &Arc<Self>, params: Value) -> Result<Value, AppError> {
        if self.cancelling_all.load(Ordering::SeqCst) {
            return Err(collate_error("CANCELLED", "executor.closingCancelled", &[]));
        }
        let task_id = params
            .get("taskId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();

        let already_running = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&task_id);
        if already_running {
            return Err(collate_error("STATE_CHANGED", "reviews.stateChanged", &[]));
        }

        let cp = self
            .remove_checkpoint(&task_id)
            .ok_or_else(|| collate_error("STATE_CHANGED", "reviews.resumeUnavailable", &[]))?;

        let resumed_val = match self
            .core
            .call("reviews.resume", json!({ "reviewId": cp.task_id }))
            .await
        {
            Ok(val) => val,
            Err(err) => {
                // 非状态冲突类错误（如临时 IPC 错误）放回断点，避免误丢上下文。
                if err.code != "STATE_CHANGED" && err.code != "NOT_FOUND" {
                    self.save_checkpoint(cp);
                }
                return Err(err);
            }
        };
        let resumed_version = resumed_val
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(1);

        let snapshot_ids = if cp.snapshots.is_empty() {
            None
        } else {
            Some(cp.snapshots.iter().map(|s| s.id.clone()).collect())
        };
        let initial_task = TaskSnapshot {
            task_id: cp.task_id.clone(),
            workspace_id: cp.workspace_id.clone(),
            state: "running".to_string(),
            batch_id: cp.batch_id.clone(),
            profile_id: Some(cp.profile_id.clone()),
            model: Some(cp.model.clone()),
            snapshot_ids,
            report_id: None,
            shared_report_id: None,
            review_id: Some(cp.task_id.clone()),
            preview: Some(String::new()),
            progress: Some(desktop_t("executor.resumingReview")),
            error: None,
            usage: if cp.usage_total.is_empty() {
                None
            } else {
                Some(cp.usage_total.clone())
            },
            tool_calls: if cp.total_calls > 0 {
                Some(cp.total_calls)
            } else {
                None
            },
            elapsed_ms: Some(cp.elapsed_ms),
            resumable: None,
            orchestration: cp.orchestration_state.clone(),
        };
        let initial_json = serde_json::to_value(&initial_task).unwrap_or(Value::Null);

        let running_entry = Arc::new(RunningReview {
            task: Arc::new(Mutex::new(initial_task)),
            cancel: CancellationToken::new(),
            done_flag: Arc::new(AtomicBool::new(false)),
            done_notify: Arc::new(Notify::new()),
            review_id: Arc::new(Mutex::new(Some(cp.task_id.clone()))),
        });

        if let Some(observer) = self.lifecycle_observer.as_ref() {
            observer.register_task(&cp.task_id, cp.batch_id.as_deref());
        }
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(cp.task_id.clone(), Arc::clone(&running_entry));
        (self.emit_review)(initial_json.clone());

        let exec = Arc::clone(self);
        let running_bg = Arc::clone(&running_entry);
        let task_id_bg = cp.task_id.clone();
        tokio::spawn(async move {
            let outcome = exec
                .run_resumed_review(cp, resumed_version, Arc::clone(&running_bg))
                .await;
            let outcome_ok = match outcome {
                Ok(()) => true,
                Err(err) => {
                    exec.finalize_failed_review(&running_bg, err).await;
                    false
                }
            };
            exec.notify_review_finished(&running_bg, outcome_ok);
            exec.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&task_id_bg);
            running_bg.done_flag.store(true, Ordering::SeqCst);
            running_bg.done_notify.notify_waiters();
        });

        Ok(initial_json)
    }

    pub fn start(self: &Arc<Self>, params: Value) -> Result<Value, AppError> {
        if self.cancelling_all.load(Ordering::SeqCst) {
            return Err(collate_error("CANCELLED", "executor.closingCancelled", &[]));
        }
        let workspace_id = params
            .get("workspaceId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let repositories = params
            .get("repositories")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty() && a.len() <= 100)
            .cloned()
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        if repositories
            .iter()
            .any(|r| r.get("indexFile").is_some_and(|v| !v.is_null()))
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "generic.invalidArgument",
                &[],
            ));
        }
        let intent = params
            .get("intent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let profile_id = params
            .get("profileId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let model = params
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let skill_id = params
            .get("skillId")
            .and_then(Value::as_str)
            .map(String::from);
        let batch_id = match params.get("batchId").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => {
                if !is_valid_uuid(raw.trim()) {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "generic.invalidArgument",
                        &[],
                    ));
                }
                Some(raw.trim().to_string())
            }
            _ => None,
        };
        let existing_snapshot_ids = match params.get("snapshotIds") {
            Some(Value::Array(arr)) if !arr.is_empty() && arr.len() <= 100 => {
                let mut ids = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[])
                        })?;
                    ids.push(s.to_string());
                }
                Some(ids)
            }
            Some(Value::Null) | None => None,
            Some(_) => {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "generic.invalidArgument",
                    &[],
                ));
            }
        };

        let review_mode = classify_review_targets(&repositories)?;
        let prepared = match existing_snapshot_ids {
            Some(ids) if review_mode != ReviewMode::Codebase => PreparedSnapshots::ExistingIds(ids),
            _ => PreparedSnapshots::CaptureFresh,
        };
        let diff_cache: SharedDiffCache = Arc::new(Mutex::new(HashMap::new()));
        let task_id = Uuid::new_v4().to_string();
        if let Some(observer) = self.lifecycle_observer.as_ref() {
            observer.register_task(&task_id, batch_id.as_deref());
        }
        let initial_json = self.spawn_review_task(
            task_id,
            workspace_id,
            repositories,
            intent,
            profile_id,
            model,
            skill_id,
            batch_id,
            prepared,
            diff_cache,
            None,
            review_mode,
        );
        Ok(initial_json)
    }

    /// 多选模型独立审查入口：先单次冻结同一份不可变快照，再为每个模型派发完全独立的审查会话与报告。
    pub fn start_batch(self: &Arc<Self>, params: Value) -> Result<Value, AppError> {
        if self.cancelling_all.load(Ordering::SeqCst) {
            return Err(collate_error("CANCELLED", "executor.closingCancelled", &[]));
        }
        let workspace_id = params
            .get("workspaceId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let repositories = params
            .get("repositories")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty() && a.len() <= 100)
            .cloned()
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        if repositories
            .iter()
            .any(|r| r.get("indexFile").is_some_and(|v| !v.is_null()))
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "generic.invalidArgument",
                &[],
            ));
        }
        let intent = params
            .get("intent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let skill_id = params
            .get("skillId")
            .and_then(Value::as_str)
            .map(String::from);
        let raw_targets = params
            .get("targets")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty() && a.len() <= MAX_BATCH_REVIEW_MODELS)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;

        let mut targets: Vec<(String, Option<String>)> = Vec::with_capacity(raw_targets.len());
        let mut seen_keys: HashSet<(String, Option<String>)> = HashSet::new();
        for item in raw_targets {
            let pid = item
                .get("profileId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
                .to_string();
            let model = item
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if seen_keys.insert((pid.clone(), model.clone())) {
                targets.push((pid, model));
            }
        }
        if targets.is_empty() {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "generic.invalidArgument",
                &[],
            ));
        }

        let review_mode = classify_review_targets(&repositories)?;
        let batch_id = if targets.len() > 1 {
            Some(Uuid::new_v4().to_string())
        } else {
            None
        };
        let shared_diff_cache: SharedDiffCache = Arc::new(Mutex::new(HashMap::new()));
        let shared_batch_dep_audit = if targets.len() > 1
            && skill_id
                .as_deref()
                .is_some_and(is_dependency_security_skill_id)
        {
            Some(Arc::new(SharedBatchDependencyAudit::new()))
        } else {
            None
        };

        let shared_rx = if review_mode != ReviewMode::Codebase && targets.len() > 1 {
            let (tx, rx) = watch::channel::<Option<Result<Vec<Snapshot>, AppError>>>(None);
            let core_cap = self.core.clone();
            let ws_cap = workspace_id.clone();
            let repos_cap = repositories.clone();
            let target_pids: Vec<String> = targets.iter().map(|(pid, _)| pid.clone()).collect();
            tokio::spawn(async move {
                let batch_exclusions =
                    resolve_shared_batch_exclusions(&core_cap, &target_pids).await;
                let capture_repos = attach_exclusions_to_repo_specs(&repos_cap, &batch_exclusions);
                let res = match core_cap
                    .call(
                        "snapshot.captureBatch",
                        json!({
                            "workspaceId": ws_cap,
                            "repositories": capture_repos,
                        }),
                    )
                    .await
                {
                    Ok(snaps_val) => {
                        serde_json::from_value::<Vec<Snapshot>>(snaps_val).map_err(|e| {
                            AppError::i18n(
                                "STORAGE_ERROR",
                                "generic.operationFailed",
                                e.to_string(),
                            )
                        })
                    }
                    Err(e) => Err(e),
                };
                let _ = tx.send(Some(res));
            });
            Some(rx)
        } else {
            None
        };

        let task_ids: Vec<String> = (0..targets.len())
            .map(|_| Uuid::new_v4().to_string())
            .collect();
        if let (Some(observer), Some(bid)) = (self.lifecycle_observer.as_ref(), batch_id.as_deref())
        {
            observer.register_batch(bid, &task_ids);
        }

        let mut created = Vec::with_capacity(targets.len());
        for ((pid, model), task_id) in targets.into_iter().zip(task_ids) {
            let prepared = match &shared_rx {
                Some(rx) => PreparedSnapshots::SharedWatch(rx.clone()),
                None => PreparedSnapshots::CaptureFresh,
            };
            let task_json = self.spawn_review_task(
                task_id,
                workspace_id.clone(),
                repositories.clone(),
                intent.clone(),
                pid,
                model,
                skill_id.clone(),
                batch_id.clone(),
                prepared,
                Arc::clone(&shared_diff_cache),
                shared_batch_dep_audit.as_ref().map(Arc::clone),
                review_mode,
            );
            created.push(task_json);
        }

        Ok(Value::Array(created))
    }

    fn emit_task_snapshot(&self, running: &RunningReview) {
        let snap = {
            let t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            serde_json::to_value(&*t).unwrap_or(Value::Null)
        };
        (self.emit_review)(snap);
    }

    fn build_manifest(
        snapshots: &[Snapshot],
        profile: &ProfileRecord,
        locale: Locale,
    ) -> Result<(Vec<Value>, Coverage), AppError> {
        let mut coverage = Coverage {
            complete: true,
            provided: Vec::new(),
            omitted: Vec::new(),
            limitations: vec![ai_t(
                "desktop",
                "reportAudit.limitationNotTested",
                &[],
                locale,
            )],
        };
        let mut payload = Vec::with_capacity(snapshots.len());
        for snapshot in snapshots {
            let mut files = Vec::with_capacity(snapshot.files.len());
            for file in &snapshot.files {
                let reason = if is_excluded(&file.display_path, &profile.config.exclusions)
                    || file
                        .old_display_path
                        .as_deref()
                        .is_some_and(|op| is_excluded(op, &profile.config.exclusions))
                    || file.before.kind == "omitted"
                    || file.after.kind == "omitted"
                {
                    ai_t("desktop", "reportAudit.omittedExcluded", &[], locale)
                } else if file.before.binary || file.after.binary {
                    ai_t("desktop", "reportAudit.omittedBinary", &[], locale)
                } else if file.before.kind == "gitlink" || file.after.kind == "gitlink" {
                    ai_t("desktop", "reportAudit.omittedGitlink", &[], locale)
                } else {
                    String::new()
                };
                if !reason.is_empty() {
                    coverage.complete = false;
                    coverage.omitted.push(OmittedItem {
                        snapshot_id: snapshot.id.clone(),
                        path_key: file.path_key.clone(),
                        reason: reason.clone(),
                    });
                    files.push(json!({
                        "pathKey": file.path_key,
                        "path": file.display_path,
                        "oldPath": file.old_display_path,
                        "change": file.change,
                        "omitted": reason,
                    }));
                } else {
                    coverage.provided.push(CoverageItem {
                        snapshot_id: snapshot.id.clone(),
                        path_key: file.path_key.clone(),
                    });
                    files.push(json!({
                        "pathKey": file.path_key,
                        "path": file.display_path,
                        "oldPath": file.old_display_path,
                        "change": file.change,
                        "beforeBytes": file.before.byte_length,
                        "afterBytes": file.after.byte_length,
                    }));
                }
            }
            payload.push(json!({
                "repoId": snapshot.repo_id,
                "name": snapshot.repository_display_name,
                "snapshotId": snapshot.id,
                "targetKind": snapshot.target_kind.as_deref().unwrap_or("staged"),
                "commitOid": snapshot.commit_oid,
                "commitSubject": snapshot.commit_subject,
                "headOid": snapshot.head_oid,
                "indexTreeOid": snapshot.index_tree_oid,
                "files": files,
            }));
        }
        if coverage.provided.is_empty() {
            let sep = if locale == Locale::En { "; " } else { "；" };
            let mut uniq = Vec::new();
            for o in &coverage.omitted {
                if !uniq.contains(&o.reason) {
                    uniq.push(o.reason.clone());
                }
            }
            let reasons = uniq.join(sep);
            return Err(collate_error(
                "CONTENT_LIMIT",
                "executor.noReadableFiles",
                &[("reasons", &reasons)],
            ));
        }
        Ok((payload, coverage))
    }

    async fn collect_and_run_dependency_audit(
        &self,
        review_id: &str,
        repo_targets: &[(String, String, Option<String>)],
        cancel: &CancellationToken,
        deadline: Option<Instant>,
        running: &Arc<RunningReview>,
    ) -> Result<DependencyAuditResult, AppError> {
        {
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.progress = Some(desktop_t("executor.scanningDependencies"));
        }
        self.emit_task_snapshot(running);

        let audit_cancel = cancel.child_token();
        let deadline_fired = Arc::new(AtomicBool::new(false));
        struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                if let Some(h) = self.0.take() {
                    h.abort();
                }
            }
        }
        let _deadline_guard = AbortOnDrop(deadline.map(|dl| {
            let tok = audit_cancel.clone();
            let fired = Arc::clone(&deadline_fired);
            tokio::spawn(async move {
                tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await;
                fired.store(true, Ordering::SeqCst);
                tok.cancel();
            })
        }));

        let mut bundles = Vec::with_capacity(repo_targets.len());
        for (repo_id, repo_name, source_opt) in repo_targets {
            if audit_cancel.is_cancelled() {
                return Err(if deadline_fired.load(Ordering::SeqCst) {
                    collate_error("TIMEOUT", "core.timeout", &[])
                } else {
                    collate_error("CANCELLED", "core.cancelled", &[])
                });
            }
            let mut req = json!({
                "reviewId": review_id,
                "repoId": repo_id,
            });
            if let Some(src) = source_opt
                && let Some(obj) = req.as_object_mut()
            {
                obj.insert("source".to_string(), json!(src));
            }
            let val = self.core.call("context.collectLockfiles", req).await?;
            let lockfiles: Vec<CollectedLockfile> = val
                .get("lockfiles")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let skipped: Vec<SkippedLockfile> = val
                .get("skipped")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let paths_truncated = val
                .get("pathsTruncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let lockfile_cap_truncated = val
                .get("lockfileCapTruncated")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    !paths_truncated
                        && val
                            .get("truncated")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                });
            bundles.push(RepoLockfileBundle {
                repo_id: repo_id.clone(),
                repo_name: repo_name.clone(),
                lockfiles,
                skipped,
                paths_truncated,
                lockfile_cap_truncated,
            });
        }

        #[cfg(test)]
        let res = if let Some(ref base_url) = self.osv_base_url_override {
            crate::dependency_audit::run_dependency_audit_with_base(
                bundles,
                env!("CARGO_PKG_VERSION"),
                base_url,
                &audit_cancel,
            )
            .await
        } else {
            run_dependency_audit(bundles, env!("CARGO_PKG_VERSION"), &audit_cancel).await
        };
        #[cfg(not(test))]
        let res = run_dependency_audit(bundles, env!("CARGO_PKG_VERSION"), &audit_cancel).await;
        match res {
            Ok(audit) => Ok(audit),
            Err(err) if err.code == "CANCELLED" && deadline_fired.load(Ordering::SeqCst) => {
                Err(collate_error("TIMEOUT", "core.timeout", &[]))
            }
            Err(err) => Err(err),
        }
    }

    async fn finish_zero_vuln_dependency_review(
        &self,
        input: ZeroVulnFinishInput,
        running: Arc<RunningReview>,
    ) -> Result<(), AppError> {
        let ZeroVulnFinishInput {
            task_id,
            batch_id,
            repositories,
            snapshots,
            profile,
            created_review_id,
            expected_version,
            review_mode,
            ai_locale,
            custom_skill,
            coverage,
            review_target,
            dep_audit,
            started_at,
            depth,
            trigger,
            save_policy,
            batch_audit_group,
            headless_out,
        } = input;

        if running.cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }

        let is_codebase = review_mode == ReviewMode::Codebase;
        let (clean_markdown, structured) = render_zero_vuln_report(&dep_audit, ai_locale);

        let mut final_limitations = coverage.limitations.clone();
        if final_limitations.is_empty() {
            final_limitations.push(ai_t(
                "desktop",
                "reportAudit.limitationNotTested",
                &[],
                ai_locale,
            ));
        }
        let audit_heading = ai_t("desktop", "reportAudit.heading", &[], ai_locale);
        let bullets = final_limitations
            .iter()
            .map(|s| format!("- {s}"))
            .collect::<Vec<_>>()
            .join("\n");
        let final_markdown =
            format!("{clean_markdown}\n\n---\n\n## {audit_heading}\n\n{bullets}\n");

        let run_val = self
            .core
            .call(
                "runs.create",
                json!({
                    "kind": "review",
                    "ownerId": created_review_id,
                    "profileId": profile.id,
                    "profileSnapshot": profile,
                    "inputHash": sha256_hex(&final_markdown),
                }),
            )
            .await?;
        let run_id = run_val
            .get("runId")
            .and_then(Value::as_str)
            .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
            .to_string();

        let input_versions = if is_codebase {
            json!({ "targets": repositories })
        } else {
            json!({ "snapshotIds": snapshots.iter().map(|s| &s.id).collect::<Vec<_>>() })
        };

        if running.cancel.is_cancelled() {
            let err = collate_error("CANCELLED", "core.cancelled", &[]);
            let _ = self
                .core
                .call(
                    "runs.finish",
                    json!({
                        "runId": run_id,
                        "state": "cancelled",
                        "error": err,
                        "usage": Map::<String, Value>::new(),
                        "inputVersions": input_versions,
                    }),
                )
                .await;
            return Err(err);
        }

        let duration_ms = (started_at.elapsed().as_millis() as u64).max(1);
        let mut metadata = Map::new();
        metadata.insert("profileId".to_string(), json!(profile.id));
        metadata.insert("profileVersion".to_string(), json!(profile.version));
        metadata.insert("model".to_string(), json!(profile.config.model));
        metadata.insert("reviewDepth".to_string(), json!(depth.as_str()));
        metadata.insert("trigger".to_string(), json!(trigger));
        if let Some(ref bid) = batch_id {
            metadata.insert("batchId".to_string(), json!(bid));
        }
        if let Some((ref sid, ref skill_name, _)) = custom_skill {
            metadata.insert("skillId".to_string(), json!(sid));
            metadata.insert("skillName".to_string(), json!(skill_name));
        }
        metadata.insert(
            "dependencyAudit".to_string(),
            dep_audit.metadata_summary(true),
        );
        metadata.insert("usage".to_string(), Value::Object(Map::new()));
        metadata.insert("toolCalls".to_string(), json!(0));
        metadata.insert("durationMs".to_string(), json!(duration_ms));
        metadata.insert("fetchedDiffCount".to_string(), json!(0));
        metadata.insert("reviewTarget".to_string(), review_target);
        metadata.insert("promptVersion".to_string(), json!("review-v4"));
        metadata.insert(
            "severityCounts".to_string(),
            serde_json::to_value(&structured.severity_counts).unwrap_or(Value::Null),
        );
        metadata.insert(
            "findings".to_string(),
            serde_json::to_value(&structured.findings).unwrap_or(Value::Null),
        );
        if !structured.summary.is_empty() {
            metadata.insert("summary".to_string(), json!(structured.summary));
        }

        let base_should_archive = match &save_policy {
            ReportSavePolicy::Always => true,
            ReportSavePolicy::Never => false,
            ReportSavePolicy::FailOnly { .. } => false,
        };
        let (should_archive, archive_claim, shared_report_id) = if base_should_archive {
            if let Some(ref group) = batch_audit_group {
                match group.try_claim_zero_vuln_archive(&running.cancel).await {
                    Ok(ZeroVulnArchiveDecision::Claimed(claim)) => (true, Some(claim), None),
                    Ok(ZeroVulnArchiveDecision::AlreadyArchived(rid)) => (false, None, rid),
                    Err(err) => {
                        let _ = self
                            .core
                            .call(
                                "runs.finish",
                                json!({
                                    "runId": run_id,
                                    "state": "cancelled",
                                    "error": err,
                                    "usage": Map::<String, Value>::new(),
                                    "inputVersions": input_versions,
                                }),
                            )
                            .await;
                        return Err(err);
                    }
                }
            } else {
                (true, None, None)
            }
        } else {
            (false, None, None)
        };

        if running.cancel.is_cancelled() {
            drop(archive_claim);
            let err = collate_error("CANCELLED", "core.cancelled", &[]);
            let _ = self
                .core
                .call(
                    "runs.finish",
                    json!({
                        "runId": run_id,
                        "state": "cancelled",
                        "error": err,
                        "usage": Map::<String, Value>::new(),
                        "inputVersions": input_versions,
                    }),
                )
                .await;
            return Err(err);
        }

        let final_cov = Coverage {
            complete: coverage.complete,
            provided: coverage.provided,
            omitted: coverage.omitted,
            limitations: final_limitations,
        };
        let saved_report_id = if should_archive {
            let finished = match self
                .core
                .call(
                    "reviews.finish",
                    json!({
                        "reviewId": created_review_id,
                        "expectedVersion": expected_version,
                        "rawMarkdown": final_markdown,
                        "coverage": final_cov,
                        "metadata": Value::Object(metadata),
                        "trigger": trigger,
                    }),
                )
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    drop(archive_claim);
                    let _ = self
                        .core
                        .call(
                            "runs.finish",
                            json!({
                                "runId": run_id,
                                "state": if running.cancel.is_cancelled() {
                                    "cancelled"
                                } else {
                                    "failed"
                                },
                                "error": err,
                                "usage": Map::<String, Value>::new(),
                                "inputVersions": input_versions,
                            }),
                        )
                        .await;
                    return Err(err);
                }
            };
            let rid = finished
                .get("reportId")
                .and_then(Value::as_str)
                .map(String::from);
            if let Some(claim) = archive_claim {
                claim.mark_archived(rid.clone());
            }
            {
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(s) = finished.get("state").and_then(Value::as_str) {
                    t.state = s.to_string();
                }
                t.report_id = rid.clone();
                t.elapsed_ms = Some(duration_ms);
                t.tool_calls = Some(0);
                t.resumable = None;
                t.progress = Some(desktop_t("executor.archived"));
            }
            rid
        } else {
            let finished = match self
                .core
                .call(
                    "reviews.completeWithoutReport",
                    json!({
                        "reviewId": created_review_id,
                        "expectedVersion": expected_version,
                        "coverage": final_cov,
                    }),
                )
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    let _ = self
                        .core
                        .call(
                            "runs.finish",
                            json!({
                                "runId": run_id,
                                "state": if running.cancel.is_cancelled() {
                                    "cancelled"
                                } else {
                                    "failed"
                                },
                                "error": err,
                                "usage": Map::<String, Value>::new(),
                                "inputVersions": input_versions,
                            }),
                        )
                        .await;
                    return Err(err);
                }
            };
            {
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.state = finished
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("completed")
                    .to_string();
                t.elapsed_ms = Some(duration_ms);
                t.tool_calls = Some(0);
                t.resumable = None;
                if base_should_archive && batch_audit_group.is_some() {
                    t.shared_report_id = shared_report_id;
                    t.progress = Some(desktop_t("executor.zeroVulnSharedReport"));
                }
            }
            None
        };

        self.remove_checkpoint(&task_id);
        let _ = self
            .core
            .call(
                "runs.finish",
                json!({
                    "runId": run_id,
                    "state": "completed",
                    "usage": Map::<String, Value>::new(),
                    "inputVersions": input_versions,
                    "output": final_markdown,
                }),
            )
            .await;

        if let Some(slot) = headless_out.as_ref() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(HeadlessReviewOutcome {
                review_id: created_review_id,
                report_id: saved_report_id,
                markdown: final_markdown,
                structured,
                profile_id: profile.id,
                model: profile.config.model,
                depth,
                usage: Map::new(),
                tool_calls: 0,
                duration_ms,
                provided_paths: Vec::new(),
                effective_exclusions: Vec::new(),
                review_rule_version_id: None,
            });
        }
        self.emit_task_snapshot(&running);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_review(
        &self,
        workspace_id: String,
        repositories: Vec<Value>,
        intent: String,
        profile_id: String,
        model: Option<String>,
        skill_id: Option<String>,
        batch_id: Option<String>,
        prepared_snapshots: PreparedSnapshots,
        shared_diff_cache: SharedDiffCache,
        batch_dep_audit: Option<Arc<SharedBatchDependencyAudit>>,
        running: Arc<RunningReview>,
    ) -> Result<(), AppError> {
        let review_started_at = Instant::now();
        let cancel = running.cancel.clone();
        let ai_locale = current_ai_locale();

        let review_mode = classify_review_targets(&repositories)?;
        let is_commit = review_mode == ReviewMode::Commit;
        let is_codebase = review_mode == ReviewMode::Codebase;

        let profile = self.load_profile(&profile_id, model.as_deref()).await?;
        {
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.profile_id = Some(profile.id.clone());
            t.model = Some(profile.config.model.clone());
        }
        let key = self.credentials.resolve_key(&profile.id, None).await?;
        let custom_skill_id = skill_id
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "builtin:multi-agent");
        let (custom_skill, skill_resources) = match custom_skill_id {
            Some(sid) if is_dependency_security_skill_id(sid) => (
                Some((
                    BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string(),
                    dependency_security_skill_name(current_locale()).to_string(),
                    dependency_security_skill_prompt(ai_locale).to_string(),
                )),
                None,
            ),
            Some(sid) => {
                let resolved = self
                    .skills
                    .resolve_native_skill_async(sid)
                    .await?
                    .ok_or_else(|| {
                        collate_error("INVALID_ARGUMENT", "executor.nativeSkillUnavailable", &[])
                    })?;
                let resources = resolved
                    .dir
                    .filter(|_| !resolved.extra_files.is_empty())
                    .map(|dir| ActiveSkillResources {
                        dir,
                        extra_files: resolved.extra_files,
                        extra_files_truncated: resolved.extra_files_truncated,
                    });
                (
                    Some((resolved.id, resolved.name, resolved.prompt)),
                    resources,
                )
            }
            None => (None, None),
        };
        if cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }

        let task_id = running
            .task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .task_id
            .clone();
        let mut snapshots: Vec<Snapshot> = Vec::new();
        let created_val: Value;
        let source_payload: Value;
        let coverage: Coverage;
        let codebase_manifest: Vec<CodebaseManifestRepo>;

        if is_codebase {
            let include_untracked = !repositories
                .iter()
                .any(|r| r.get("includeUntracked").and_then(Value::as_bool) == Some(false));
            created_val = self
                .core
                .call(
                    "reviews.create",
                    json!({
                        "reviewId": task_id,
                        "workspaceId": workspace_id,
                        "mode": "codebase",
                        "targets": repositories,
                        "intent": intent,
                        "profileId": profile.id,
                        "policy": {
                            "exclusions": profile.config.exclusions,
                            "includeUntracked": include_untracked,
                        },
                    }),
                )
                .await?;
            let manifest_val = created_val.get("manifest").cloned().ok_or_else(|| {
                AppError::i18n(
                    "STORAGE_ERROR",
                    "generic.operationFailed",
                    "reviews.create response missing codebase manifest",
                )
            })?;
            codebase_manifest = serde_json::from_value(manifest_val.clone()).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            source_payload = manifest_val;
            let mut codebase_limitations = vec![ai_t(
                "desktop",
                "reportAudit.limitationNotTested",
                &[],
                ai_locale,
            )];
            if codebase_manifest.iter().any(|m| m.truncated) {
                codebase_limitations.push(ai_t(
                    "desktop",
                    "reportAudit.limitationScopeTruncated",
                    &[],
                    ai_locale,
                ));
            }
            coverage = Coverage {
                complete: false,
                provided: Vec::new(),
                omitted: Vec::new(),
                limitations: codebase_limitations,
            };
        } else {
            snapshots = match prepared_snapshots {
                PreparedSnapshots::CaptureFresh => {
                    let capture_repos =
                        attach_exclusions_to_repo_specs(&repositories, &profile.config.exclusions);
                    let snaps_val = self
                        .core
                        .call(
                            "snapshot.captureBatch",
                            json!({
                                "workspaceId": workspace_id,
                                "repositories": capture_repos,
                            }),
                        )
                        .await?;
                    if cancel.is_cancelled() {
                        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                    }
                    serde_json::from_value(snaps_val).map_err(|e| {
                        AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                    })?
                }
                PreparedSnapshots::SharedWatch(mut rx) => {
                    let resolved = loop {
                        if let Some(res) = rx.borrow().clone() {
                            break res;
                        }
                        tokio::select! {
                            _ = cancel.cancelled() => {
                                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                            }
                            changed = rx.changed() => {
                                if changed.is_err() {
                                    break Err(collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]));
                                }
                            }
                        }
                    }?;
                    if cancel.is_cancelled() {
                        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                    }
                    resolved
                }
                PreparedSnapshots::ExistingIds(ids) => {
                    let mut loaded = Vec::with_capacity(ids.len());
                    for sid in ids {
                        if cancel.is_cancelled() {
                            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                        }
                        let snap_val = self
                            .core
                            .call("snapshot.get", json!({ "snapshotId": sid }))
                            .await?;
                        let snap: Snapshot = serde_json::from_value(snap_val).map_err(|e| {
                            AppError::i18n(
                                "STORAGE_ERROR",
                                "generic.operationFailed",
                                e.to_string(),
                            )
                        })?;
                        loaded.push(snap);
                    }
                    loaded
                }
            };
            let (payload_vec, cov) = Self::build_manifest(&snapshots, &profile, ai_locale)?;
            coverage = cov;
            source_payload = Value::Array(payload_vec);
            let snap_ids: Vec<String> = snapshots.iter().map(|s| s.id.clone()).collect();
            {
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.snapshot_ids = Some(snap_ids.clone());
            }
            let include_untracked = !repositories
                .iter()
                .any(|r| r.get("includeUntracked").and_then(Value::as_bool) == Some(false));
            created_val = self
                .core
                .call(
                    "reviews.create",
                    json!({
                        "reviewId": task_id,
                        "workspaceId": workspace_id,
                        "snapshotIds": snap_ids,
                        "intent": intent,
                        "profileId": profile.id,
                        "policy": {
                            "exclusions": profile.config.exclusions,
                            "includeUntracked": include_untracked,
                        },
                    }),
                )
                .await?;
            codebase_manifest = Vec::new();
        }

        let created_review_id = created_val
            .get("reviewId")
            .and_then(Value::as_str)
            .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
            .to_string();
        let created_version = created_val
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(1);

        {
            *running.review_id.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(created_review_id.clone());
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.review_id = Some(created_review_id.clone());
        }
        if cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        {
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.state = "running".to_string();
            t.progress = Some(if is_commit {
                desktop_t("executor.analyzingCommit")
            } else if is_codebase {
                desktop_t("executor.exploringCodebase")
            } else {
                desktop_t("executor.analyzingSnapshot")
            });
        }
        self.emit_task_snapshot(&running);

        let requirement = if let Some((_, _, ref skill_prompt)) = custom_skill {
            skill_prompt.clone()
        } else {
            let rule_content = created_val
                .pointer("/rule/content")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = rule_content.as_object()
                && let Some(tmpl) = obj.get("template").and_then(Value::as_str)
                && is_builtin_default_review_template(tmpl)
            {
                let mut cloned = obj.clone();
                cloned.insert(
                    "template".to_string(),
                    json!(default_review_template(ai_locale)),
                );
                Value::Object(cloned).to_string()
            } else {
                rule_content.to_string()
            }
        };

        let mut repo_names = HashMap::new();
        let mut repo_sources = HashMap::new();
        if is_codebase {
            for m in &codebase_manifest {
                repo_names.insert(m.repo_id.clone(), m.name.clone());
                repo_sources.insert(m.repo_id.clone(), m.source.clone());
            }
        } else {
            for s in &snapshots {
                repo_names.insert(s.repo_id.clone(), s.repository_display_name.clone());
            }
        }
        let total_scope_files: usize = codebase_manifest.iter().map(|m| m.total_files).sum();
        let total_excluded_files: usize = codebase_manifest.iter().map(|m| m.excluded_count).sum();
        let effective_max_tool_calls = compute_effective_tool_budget(profile.config.max_tool_calls);
        let tools_enabled = effective_max_tool_calls != Some(0);
        let subagent_enabled = tools_enabled && profile.config.effective_max_concurrency() > 0;

        let mut coverage = coverage;
        let is_dep_security = custom_skill
            .as_ref()
            .is_some_and(|(id, _, _)| id == BUILTIN_DEPENDENCY_SECURITY_SKILL_ID);
        let mut dependency_audit_prompt: Option<Value> = None;
        let mut dependency_audit_meta: Option<Value> = None;
        let mut dependency_vuln_table: Option<String> = None;

        let review_target = if is_codebase {
            json!({
                "kind": "codebase",
                "items": codebase_manifest.iter().map(|m| json!({
                    "repoId": m.repo_id,
                    "repoName": m.name,
                    "targetKind": m.target_kind,
                    "commitOid": m.head_oid,
                    "commitSubject": null,
                    "fileCount": m.total_files,
                    "source": m.source,
                    "paths": m.paths,
                })).collect::<Vec<_>>(),
            })
        } else {
            json!({
                "kind": review_mode.as_str(),
                "items": snapshots.iter().map(|s| json!({
                    "repoId": s.repo_id,
                    "repoName": s.repository_display_name,
                    "commitOid": s.commit_oid,
                    "commitSubject": s.commit_subject,
                    "fileCount": s.files.len(),
                })).collect::<Vec<_>>(),
            })
        };

        if is_dep_security {
            let repo_targets: Vec<(String, String, Option<String>)> = if is_codebase {
                codebase_manifest
                    .iter()
                    .map(|m| (m.repo_id.clone(), m.name.clone(), Some(m.source.clone())))
                    .collect()
            } else {
                snapshots
                    .iter()
                    .map(|s| {
                        let src = repo_sources.get(&s.repo_id).cloned();
                        (s.repo_id.clone(), s.repository_display_name.clone(), src)
                    })
                    .collect()
            };
            let batch_audit_group = batch_dep_audit
                .as_ref()
                .map(|coord| coord.group_for_exclusions(&profile.config.exclusions));
            let dep_audit = if let Some(ref group) = batch_audit_group {
                {
                    let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                    t.progress = Some(desktop_t("executor.scanningDependencies"));
                }
                self.emit_task_snapshot(&running);
                let shared_res = tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                    }
                    r = group.audit.get_or_try_init(|| async {
                        match self
                            .collect_and_run_dependency_audit(
                                &created_review_id,
                                &repo_targets,
                                &cancel,
                                None,
                                &running,
                            )
                            .await
                        {
                            Ok(audit) => Ok(Ok(audit)),
                            Err(err) if err.code == "CANCELLED" => Err(err),
                            Err(err) => Ok(Err(err)),
                        }
                    }) => r.cloned(),
                }?;
                shared_res?
            } else {
                self.collect_and_run_dependency_audit(
                    &created_review_id,
                    &repo_targets,
                    &cancel,
                    None,
                    &running,
                )
                .await?
            };
            for lim in dep_audit.audit_limitations(ai_locale) {
                if !coverage.limitations.contains(&lim) {
                    coverage.limitations.push(lim);
                }
            }
            if dep_audit.vulnerabilities.is_empty() {
                self.finish_zero_vuln_dependency_review(
                    ZeroVulnFinishInput {
                        task_id,
                        batch_id,
                        repositories,
                        snapshots,
                        profile,
                        created_review_id,
                        expected_version: created_version,
                        review_mode,
                        ai_locale,
                        custom_skill,
                        coverage,
                        review_target,
                        dep_audit,
                        started_at: review_started_at,
                        depth: ReviewDepth::Deep,
                        trigger: "desktop".to_string(),
                        save_policy: ReportSavePolicy::Always,
                        batch_audit_group,
                        headless_out: None,
                    },
                    running,
                )
                .await?;
                return Ok(());
            }
            dependency_vuln_table =
                Some(render_dependency_vulnerability_table(&dep_audit, ai_locale));
            dependency_audit_prompt = Some(dep_audit.prompt_payload());
            dependency_audit_meta = Some(dep_audit.metadata_summary(false));
        }

        let mut first_turn_val = if is_codebase {
            json!({
                "task": review_user_task_label(ReviewMode::Codebase, ai_locale),
                "mode": "codebase",
                "intent": intent,
                "repositories": source_payload,
                "verifiedFacts": [],
            })
        } else {
            json!({
                "task": review_user_task_label(review_mode, ai_locale),
                "mode": review_mode.as_str(),
                "intent": intent,
                "snapshots": source_payload,
                "contextRepositories": created_val.get("context").cloned().unwrap_or(Value::Null),
                "verifiedFacts": [],
            })
        };
        if let Some(dep_payload) = dependency_audit_prompt
            && let Some(obj) = first_turn_val.as_object_mut()
        {
            obj.insert("dependencyAudit".to_string(), dep_payload);
        }
        if let Some(ref sr) = skill_resources
            && let Some(obj) = first_turn_val.as_object_mut()
        {
            obj.insert("skillFiles".to_string(), sr.first_turn_payload());
        }
        let first_turn_json = first_turn_val.to_string();

        let messages = vec![
            ChatMessage::system(review_system_prompt_with_options(
                review_mode,
                &requirement,
                ai_locale,
                subagent_enabled,
                ReviewDepth::Deep,
                true,
                skill_resources.is_some(),
            )),
            ChatMessage::user(first_turn_json.clone()),
        ];

        let run_val = self
            .core
            .call(
                "runs.create",
                json!({
                    "kind": "review",
                    "ownerId": created_review_id,
                    "profileId": profile.id,
                    "profileSnapshot": profile,
                    "inputHash": sha256_hex(&serde_json::to_string(&messages).unwrap_or_default()),
                }),
            )
            .await?;
        let run_id = run_val
            .get("runId")
            .and_then(Value::as_str)
            .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
            .to_string();

        let allow_git_history = !is_codebase
            || codebase_manifest
                .iter()
                .any(|m| m.target_kind.as_deref() != Some("workspace"));
        let mut active_tools = if is_codebase {
            build_context_tools(ReviewMode::Codebase, ai_locale)
        } else {
            build_readonly_tools(review_mode, ai_locale)
        };
        if allow_git_history {
            active_tools.extend(build_git_history_tools(ai_locale));
        }
        if skill_resources.is_some() {
            active_tools.extend(build_skill_file_tools(ai_locale));
        }
        let mut lead_tools = Vec::new();
        if tools_enabled {
            lead_tools.extend(active_tools.clone());
            if subagent_enabled {
                lead_tools.push(build_subagent_tool(ai_locale));
            }
        }

        let limitations = coverage.limitations.clone();
        self.run_review_loop(
            ReviewLoopInput {
                task_id,
                workspace_id,
                batch_id,
                repositories,
                snapshots,
                profile,
                key,
                created_review_id,
                expected_version: created_version,
                run_id,
                review_mode,
                ai_locale,
                custom_skill,
                skill_resources,
                requirement,
                first_turn_json,
                coverage,
                review_target,
                repo_names,
                repo_sources,
                total_scope_files,
                total_excluded_files,
                active_tools,
                lead_tools,
                effective_max_tool_calls,
                tools_enabled,
                diff_cache: shared_diff_cache,
                context_cache: HashMap::new(),
                messages,
                seen_tool_calls: HashSet::new(),
                fetched_diffs: HashSet::new(),
                read_files: HashMap::new(),
                limitations,
                usage_total: Map::new(),
                total_calls: 0,
                prior_elapsed_ms: 0,
                segment_started_at: review_started_at,
                orchestration: None,
                pending_batch: None,
                flags: ReviewLoopFlags::default(),
                depth: ReviewDepth::Deep,
                trigger: "desktop".to_string(),
                save_policy: ReportSavePolicy::Always,
                deadline: None,
                persist_progress: false,
                headless_progress: None,
                headless_out: None,
                dependency_audit_meta,
                dependency_vuln_table,
            },
            running,
        )
        .await
    }

    /// 5 级默认 Profile / Model 回退链（供 CLI / Hook / MCP 使用）：
    /// 1. 显式传入 selector（支持 Profile UUID 或不区分大小写的名称）+ model_override；
    /// 2. 桌面端 `workspaceUi`（对应工作空间最近选中的 reviewProfileId / reviewModel）；
    /// 3. 桌面端 `shell` 全局默认 profile；
    /// 4. 数据库中首个有效已启用 Profile。
    pub async fn resolve_profile_and_model(
        &self,
        workspace_id: Option<&str>,
        selector: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<(String, String), AppError> {
        let profiles_val = self.core.call("profiles.list", json!({})).await?;
        let profiles: Vec<ProfileRecord> = serde_json::from_value(profiles_val).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        if profiles.is_empty() {
            return Err(collate_error(
                "EXECUTOR_NOT_CONFIGURED",
                "profiles.notConfigured",
                &[],
            ));
        }
        let mut chosen: Option<&ProfileRecord> = None;
        if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = profiles
                .iter()
                .find(|p| p.id == sel || p.name.eq_ignore_ascii_case(sel));
            if chosen.is_none() {
                return Err(collate_error(
                    "EXECUTOR_NOT_CONFIGURED",
                    "profiles.notConfigured",
                    &[],
                ));
            }
        }
        let mut ws_default_model: Option<String> = None;
        if chosen.is_none()
            && let Some(ws_id) = workspace_id
            && let Ok(ws_ui) = self
                .core
                .call("settings.get", json!({ "key": "workspaceUi" }))
                .await
            && let Some(entry) = ws_ui.get(ws_id)
        {
            if let Some(pid) = entry
                .get("reviewProfileId")
                .or_else(|| entry.get("profileId"))
                .and_then(Value::as_str)
            {
                chosen = profiles.iter().find(|p| p.id == pid);
            }
            // 仅当工作区保存的 Profile 实际命中时才沿用其默认模型，避免回退到其他厂商 Profile 时混用不兼容模型名。
            if chosen.is_some() {
                ws_default_model = entry
                    .get("reviewModel")
                    .or_else(|| entry.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
            }
        }
        if chosen.is_none()
            && let Ok(shell) = self
                .core
                .call("settings.get", json!({ "key": "shell" }))
                .await
            && let Some(pid) = shell.get("defaultProfileId").and_then(Value::as_str)
        {
            chosen = profiles.iter().find(|p| p.id == pid);
        }
        let prof = chosen
            .or_else(|| {
                profiles
                    .iter()
                    .find(|p| p.has_key || p.config.auth_mode.as_deref() != Some("stored"))
            })
            .unwrap_or(&profiles[0]);
        let resolved_model = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or(ws_default_model)
            .unwrap_or_else(|| prof.config.model.clone());
        Ok((prof.id.clone(), resolved_model))
    }

    /// 解析无头审查实际生效的 `(profile_id, model, effective_exclusions, review_rule_version_id)`，
    /// 供 Hook 会话指纹与共享 PASS 缓存校验与执行期保持严格一致。
    pub async fn resolve_review_policy_inputs(
        &self,
        workspace_id: Option<&str>,
        profile_selector: Option<&str>,
        model_override: Option<&str>,
        extra_exclusions: &[String],
    ) -> Result<(String, String, Vec<String>, String), AppError> {
        let (profile_id, resolved_model) = self
            .resolve_profile_and_model(workspace_id, profile_selector, model_override)
            .await?;
        let profile = self
            .load_profile(&profile_id, Some(&resolved_model))
            .await?;
        let mut exclusions = profile.config.exclusions;
        for pat in extra_exclusions {
            if !exclusions.contains(pat) {
                exclusions.push(pat.clone());
            }
        }
        let rule_val = self
            .core
            .call(
                "rules.get",
                json!({ "repoId": Value::Null, "kind": "review" }),
            )
            .await?;
        let rule_version_id = rule_val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((profile_id, resolved_model, exclusions, rule_version_id))
    }

    /// 同步无头执行一次代码审查（供 `collate review`、`collate hook`、`collate mcp` 共用）。
    /// 保证在返回前完整收口（零悬空后台子代理任务），并严格遵守 `depth`、`timeout` 与 `save_policy`。
    pub async fn run_review_headless(
        &self,
        req: HeadlessReviewRequest,
    ) -> Result<HeadlessReviewOutcome, AppError> {
        let review_started_at = Instant::now();
        let deadline = req.timeout.map(|d| review_started_at + d);
        let cancel = req.cancel.unwrap_or_default();
        let ai_locale = current_ai_locale();

        let (profile_id, resolved_model) = self
            .resolve_profile_and_model(
                Some(&req.workspace_id),
                req.profile_selector.as_deref(),
                req.model_override.as_deref(),
            )
            .await?;
        let mut profile = self
            .load_profile(&profile_id, Some(&resolved_model))
            .await?;
        for pat in &req.extra_exclusions {
            if !profile.config.exclusions.contains(pat) {
                profile.config.exclusions.push(pat.clone());
            }
        }
        let key = self.credentials.resolve_key(&profile.id, None).await?;

        let custom_skill_id = req
            .skill_id
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "builtin:multi-agent");
        let (custom_skill, skill_resources) = match custom_skill_id {
            Some(sid) if is_dependency_security_skill_id(sid) => (
                Some((
                    BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string(),
                    dependency_security_skill_name(current_locale()).to_string(),
                    dependency_security_skill_prompt_for_depth(
                        ai_locale,
                        req.depth == ReviewDepth::Fast,
                    )
                    .to_string(),
                )),
                None,
            ),
            Some(sid) => {
                let resolved = self
                    .skills
                    .resolve_native_skill_async(sid)
                    .await?
                    .ok_or_else(|| {
                        collate_error("INVALID_ARGUMENT", "executor.nativeSkillUnavailable", &[])
                    })?;
                let resources = resolved
                    .dir
                    .filter(|_| !resolved.extra_files.is_empty())
                    .map(|dir| ActiveSkillResources {
                        dir,
                        extra_files: resolved.extra_files,
                        extra_files_truncated: resolved.extra_files_truncated,
                    });
                (
                    Some((resolved.id, resolved.name, resolved.prompt)),
                    resources,
                )
            }
            None => (None, None),
        };

        let task_id = req
            .existing_review_id
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let is_codebase = !req.repositories.is_empty()
            && req.repositories.iter().all(|r| {
                r.get("source").is_some_and(|v| !v.is_null())
                    && r.get("commitOid").is_none_or(Value::is_null)
                    && r.get("baseRef").is_none_or(Value::is_null)
            });

        let snapshots: Vec<Snapshot>;
        let codebase_manifest: Vec<CodebaseManifestRepo>;
        let source_payload: Value;
        let created_val: Value;
        let mut coverage: Coverage;
        let review_mode: ReviewMode;
        let snap_ids: Vec<String>;

        let include_untracked = !req
            .repositories
            .iter()
            .any(|r| r.get("includeUntracked").and_then(Value::as_bool) == Some(false));
        let review_policy = json!({
            "exclusions": profile.config.exclusions,
            "includeUntracked": include_untracked,
        });

        if is_codebase {
            review_mode = ReviewMode::Codebase;
            snapshots = Vec::new();
            snap_ids = Vec::new();
            let mut create_params = json!({
                "reviewId": task_id,
                "workspaceId": req.workspace_id,
                "mode": "codebase",
                "targets": req.repositories,
                "intent": req.intent,
                "profileId": profile.id,
                "policy": review_policy,
            });
            if let Some(ref allowed_repos) = req.context_repo_ids {
                create_params["contextRepoIds"] = json!(allowed_repos);
            }
            created_val = self.core.call("reviews.create", create_params).await?;
            let manifest_val = created_val.get("manifest").cloned().ok_or_else(|| {
                AppError::i18n(
                    "STORAGE_ERROR",
                    "generic.operationFailed",
                    "reviews.create response missing codebase manifest",
                )
            })?;
            codebase_manifest = serde_json::from_value(manifest_val.clone()).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            source_payload = manifest_val;
            let mut codebase_limitations = vec![ai_t(
                "desktop",
                "reportAudit.limitationNotTested",
                &[],
                ai_locale,
            )];
            if codebase_manifest.iter().any(|m| m.truncated) {
                codebase_limitations.push(ai_t(
                    "desktop",
                    "reportAudit.limitationScopeTruncated",
                    &[],
                    ai_locale,
                ));
            }
            coverage = Coverage {
                complete: false,
                provided: Vec::new(),
                omitted: Vec::new(),
                limitations: codebase_limitations,
            };
        } else {
            let capture_repos =
                attach_exclusions_to_repo_specs(&req.repositories, &profile.config.exclusions);
            let snaps_val = self
                .core
                .call(
                    "snapshot.captureBatch",
                    json!({
                        "workspaceId": req.workspace_id,
                        "repositories": capture_repos,
                        "skipEmpty": req.skip_empty_repos,
                    }),
                )
                .await?;
            snapshots = serde_json::from_value(snaps_val).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            review_mode = match snapshots.first().and_then(|s| s.target_kind.as_deref()) {
                Some("working-tree") => ReviewMode::WorkingTree,
                Some("range") => ReviewMode::Range,
                Some("commit") => ReviewMode::Commit,
                _ => ReviewMode::Staged,
            };
            let (payload_vec, cov) = Self::build_manifest(&snapshots, &profile, ai_locale)?;
            coverage = cov;
            source_payload = Value::Array(payload_vec);
            snap_ids = snapshots.iter().map(|s| s.id.clone()).collect();
            let mut create_params = json!({
                "reviewId": task_id,
                "workspaceId": req.workspace_id,
                "snapshotIds": snap_ids,
                "intent": req.intent,
                "profileId": profile.id,
                "policy": review_policy,
            });
            if let Some(ref allowed_repos) = req.context_repo_ids {
                create_params["contextRepoIds"] = json!(allowed_repos);
            }
            created_val = self.core.call("reviews.create", create_params).await?;
            codebase_manifest = Vec::new();
        }
        let review_rule_version_id = created_val
            .pointer("/rule/id")
            .and_then(Value::as_str)
            .map(String::from);
        let effective_exclusions = profile.config.exclusions.clone();
        let mut provided_paths: Vec<String> = coverage
            .provided
            .iter()
            .filter_map(|item| {
                let snap = snapshots.iter().find(|s| s.id == item.snapshot_id)?;
                let file = snap.files.iter().find(|f| f.path_key == item.path_key)?;
                let norm = normalize_repo_rel_path(&file.display_path);
                (!norm.is_empty()).then_some(norm)
            })
            .collect();
        provided_paths.sort();
        provided_paths.dedup();
        let created_review_id = created_val
            .get("reviewId")
            .and_then(Value::as_str)
            .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
            .to_string();
        let created_version = created_val
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(1);

        if let Some(ref cb) = req.on_progress {
            (cb.0)(
                0.15,
                format!("Review initialized ({})", review_mode.as_str()),
            );
        }

        // `reviews.create` 成功后立即构造 RunningReview，确保后续初始化（如 runs.create）
        // 任何提前失败都经由 finalize_failed_review 回写 `failed`，绝不遗留永久 `running` 僵尸会话。
        let running = Arc::new(RunningReview {
            task: Arc::new(Mutex::new(TaskSnapshot {
                task_id: task_id.clone(),
                workspace_id: req.workspace_id.clone(),
                state: "running".to_string(),
                batch_id: None,
                profile_id: Some(profile.id.clone()),
                model: Some(profile.config.model.clone()),
                snapshot_ids: if snap_ids.is_empty() {
                    None
                } else {
                    Some(snap_ids)
                },
                report_id: None,
                shared_report_id: None,
                review_id: Some(created_review_id.clone()),
                preview: Some(String::new()),
                progress: None,
                error: None,
                usage: None,
                tool_calls: None,
                elapsed_ms: None,
                resumable: None,
                orchestration: None,
            })),
            cancel,
            done_flag: Arc::new(AtomicBool::new(false)),
            done_notify: Arc::new(Notify::new()),
            review_id: Arc::new(Mutex::new(Some(created_review_id.clone()))),
        });

        if req.persist_progress {
            let _ = self
                .core
                .call(
                    "reviews.updateProgress",
                    json!({
                        "reviewId": created_review_id,
                        "progress": {
                            "phase": "running",
                            "mode": req.depth.as_str(),
                            "toolCalls": 0,
                        }
                    }),
                )
                .await;
        }

        let mut repo_names = HashMap::new();
        let mut repo_sources = HashMap::new();
        if is_codebase {
            for m in &codebase_manifest {
                repo_names.insert(m.repo_id.clone(), m.name.clone());
                repo_sources.insert(m.repo_id.clone(), m.source.clone());
            }
        } else {
            for s in &snapshots {
                repo_names.insert(s.repo_id.clone(), s.repository_display_name.clone());
                if s.target_kind.as_deref() == Some("working-tree") {
                    repo_sources.insert(s.repo_id.clone(), "working".to_string());
                } else if let Some(ctx_repos) = created_val
                    .pointer("/context/repositories")
                    .and_then(Value::as_array)
                    && let Some(entry) = ctx_repos
                        .iter()
                        .find(|r| r["repoId"].as_str() == Some(s.repo_id.as_str()))
                    && let Some(src) = entry.get("treeSource").and_then(Value::as_str)
                    && src == "working"
                {
                    repo_sources.insert(s.repo_id.clone(), "working".to_string());
                }
            }
        }
        let total_scope_files: usize = codebase_manifest.iter().map(|m| m.total_files).sum();
        let total_excluded_files: usize = codebase_manifest.iter().map(|m| m.excluded_count).sum();

        let review_target = if is_codebase {
            json!({
                "kind": "codebase",
                "items": codebase_manifest.iter().map(|m| json!({
                    "repoId": m.repo_id,
                    "repoName": m.name,
                    "targetKind": m.target_kind,
                    "commitOid": m.head_oid,
                    "commitSubject": null,
                    "fileCount": m.total_files,
                    "source": m.source,
                    "paths": m.paths,
                })).collect::<Vec<_>>(),
            })
        } else {
            json!({
                "kind": review_mode.as_str(),
                "items": snapshots.iter().map(|s| json!({
                    "repoId": s.repo_id,
                    "repoName": s.repository_display_name,
                    "commitOid": s.commit_oid,
                    "commitSubject": s.commit_subject,
                    "baseRef": s.base_ref,
                    "mergeBaseOid": s.merge_base_oid,
                    "fileCount": s.files.len(),
                })).collect::<Vec<_>>(),
            })
        };

        // 先执行依赖安全审计与 0 漏洞快速短路，避免在短路路径上白白构造 Fast 内联 Diff。
        let headless_out: Arc<Mutex<Option<HeadlessReviewOutcome>>> = Arc::new(Mutex::new(None));
        let is_dep_security = custom_skill
            .as_ref()
            .is_some_and(|(id, _, _)| id == BUILTIN_DEPENDENCY_SECURITY_SKILL_ID);
        let mut dependency_audit_prompt: Option<Value> = None;
        let mut dependency_audit_meta: Option<Value> = None;
        let mut dependency_vuln_table: Option<String> = None;
        if is_dep_security {
            let repo_targets: Vec<(String, String, Option<String>)> = if is_codebase {
                codebase_manifest
                    .iter()
                    .map(|m| (m.repo_id.clone(), m.name.clone(), Some(m.source.clone())))
                    .collect()
            } else {
                snapshots
                    .iter()
                    .map(|s| {
                        let src = repo_sources.get(&s.repo_id).cloned();
                        (s.repo_id.clone(), s.repository_display_name.clone(), src)
                    })
                    .collect()
            };
            let dep_audit = match self
                .collect_and_run_dependency_audit(
                    &created_review_id,
                    &repo_targets,
                    &running.cancel,
                    deadline,
                    &running,
                )
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.finalize_failed_review(&running, err.clone()).await;
                    return Err(err);
                }
            };
            for lim in dep_audit.audit_limitations(ai_locale) {
                if !coverage.limitations.contains(&lim) {
                    coverage.limitations.push(lim);
                }
            }
            if dep_audit.vulnerabilities.is_empty() {
                if dep_audit.is_unverified_due_to_lockfile_errors() {
                    let failed_s = dep_audit
                        .lockfiles
                        .iter()
                        .filter(|lf| lf.parse_error.is_some())
                        .count()
                        .to_string();
                    let skipped_s = dep_audit.skipped_lockfiles.len().to_string();
                    let err = collate_error(
                        "DEPENDENCY_AUDIT_INCOMPLETE",
                        "dependencyAudit.lockfilesUnverified",
                        &[
                            ("failed", failed_s.as_str()),
                            ("skipped", skipped_s.as_str()),
                        ],
                    );
                    self.finalize_failed_review(&running, err.clone()).await;
                    return Err(err);
                }
                let res = self
                    .finish_zero_vuln_dependency_review(
                        ZeroVulnFinishInput {
                            task_id,
                            batch_id: None,
                            repositories: req.repositories,
                            snapshots,
                            profile,
                            created_review_id,
                            expected_version: created_version,
                            review_mode,
                            ai_locale,
                            custom_skill,
                            coverage,
                            review_target,
                            dep_audit,
                            started_at: review_started_at,
                            depth: req.depth,
                            trigger: req.trigger,
                            save_policy: req.save_policy,
                            batch_audit_group: None,
                            headless_out: Some(Arc::clone(&headless_out)),
                        },
                        Arc::clone(&running),
                    )
                    .await;
                if let Err(err) = res {
                    self.finalize_failed_review(&running, err.clone()).await;
                    return Err(err);
                }
                let Some(mut outcome) = headless_out
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                else {
                    let err = collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]);
                    self.finalize_failed_review(&running, err.clone()).await;
                    return Err(err);
                };
                outcome.provided_paths = provided_paths;
                outcome.effective_exclusions = effective_exclusions;
                outcome.review_rule_version_id = review_rule_version_id;
                return Ok(outcome);
            }
            dependency_vuln_table =
                Some(render_dependency_vulnerability_table(&dep_audit, ai_locale));
            dependency_audit_prompt = Some(dep_audit.prompt_payload());
            dependency_audit_meta = Some(dep_audit.metadata_summary(false));
        }

        // `fast` 档位小 Diff 首轮直接内联（总文件 <= 8 且总补丁 <= 24 KiB），省去一轮 read_diff RTT。
        let mut initial_fetched_diffs = HashSet::new();
        let mut inline_diffs: Vec<Value> = Vec::new();
        if !is_codebase
            && req.depth == ReviewDepth::Fast
            && coverage.provided.len() <= FAST_INLINE_DIFF_MAX_FILES
        {
            let mut total_patch_bytes = 0usize;
            let mut fits = true;
            let mut candidate_keys = Vec::new();
            for item in &coverage.provided {
                let Some(snap) = snapshots.iter().find(|s| s.id == item.snapshot_id) else {
                    continue;
                };
                let Some(file) = snap.files.iter().find(|f| f.path_key == item.path_key) else {
                    continue;
                };
                if let Ok(diff_val) = self
                    .core
                    .call(
                        "snapshot.diff",
                        json!({ "snapshotId": snap.id, "pathKey": file.path_key }),
                    )
                    .await
                {
                    let before: Content = diff_val
                        .get("before")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_else(Content::absent);
                    let after: Content = diff_val
                        .get("after")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_else(Content::absent);
                    if before.truncated || after.truncated {
                        fits = false;
                        break;
                    }
                    let patch = unified_patch(
                        &file.display_path,
                        file.old_display_path.as_deref(),
                        &file.change,
                        &before,
                        &after,
                    );
                    total_patch_bytes = total_patch_bytes.saturating_add(patch.len());
                    if total_patch_bytes > FAST_INLINE_DIFF_MAX_BYTES {
                        fits = false;
                        break;
                    }
                    candidate_keys.push(format!("{}:{}", snap.id, file.path_key));
                    inline_diffs.push(json!({
                        "repo": snap.repository_display_name,
                        "repoId": snap.repo_id,
                        "snapshotId": snap.id,
                        "pathKey": file.path_key,
                        "path": file.display_path,
                        "oldPath": file.old_display_path,
                        "change": file.change,
                        "patch": patch,
                    }));
                }
            }
            if fits && !inline_diffs.is_empty() {
                for k in candidate_keys {
                    initial_fetched_diffs.insert(k);
                }
            } else {
                inline_diffs.clear();
            }
        }

        let requirement = if let Some((_, _, ref skill_prompt)) = custom_skill {
            skill_prompt.clone()
        } else if req.depth == ReviewDepth::Fast {
            String::new()
        } else {
            let rule_content = created_val
                .pointer("/rule/content")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = rule_content.as_object()
                && let Some(tmpl) = obj.get("template").and_then(Value::as_str)
                && is_builtin_default_review_template(tmpl)
            {
                let mut cloned = obj.clone();
                cloned.insert(
                    "template".to_string(),
                    json!(default_review_template(ai_locale)),
                );
                Value::Object(cloned).to_string()
            } else {
                rule_content.to_string()
            }
        };

        let effective_max_tool_calls = compute_effective_tool_budget(profile.config.max_tool_calls);
        let tools_enabled = effective_max_tool_calls != Some(0);
        let subagent_enabled = req.depth == ReviewDepth::Deep
            && tools_enabled
            && profile.config.effective_max_concurrency() > 0;

        let mut first_turn_obj = if is_codebase {
            json!({
                "task": review_user_task_label(ReviewMode::Codebase, ai_locale),
                "mode": "codebase",
                "depth": req.depth.as_str(),
                "intent": req.intent,
                "repositories": source_payload,
                "verifiedFacts": [],
            })
        } else {
            json!({
                "task": review_user_task_label(review_mode, ai_locale),
                "mode": review_mode.as_str(),
                "depth": req.depth.as_str(),
                "intent": req.intent,
                "snapshots": source_payload,
                "contextRepositories": created_val.get("context").cloned().unwrap_or(Value::Null),
                "verifiedFacts": [],
            })
        };
        if !inline_diffs.is_empty()
            && let Some(obj) = first_turn_obj.as_object_mut()
        {
            obj.insert("inlineDiffs".to_string(), Value::Array(inline_diffs));
        }
        if let Some(dep_payload) = dependency_audit_prompt
            && let Some(obj) = first_turn_obj.as_object_mut()
        {
            obj.insert("dependencyAudit".to_string(), dep_payload);
        }
        if let Some(ref sr) = skill_resources
            && let Some(obj) = first_turn_obj.as_object_mut()
        {
            obj.insert("skillFiles".to_string(), sr.first_turn_payload());
        }
        let first_turn_json = first_turn_obj.to_string();

        let messages = vec![
            ChatMessage::system(review_system_prompt_with_options(
                review_mode,
                &requirement,
                ai_locale,
                subagent_enabled,
                req.depth,
                req.depth == ReviewDepth::Deep,
                skill_resources.is_some(),
            )),
            ChatMessage::user(first_turn_json.clone()),
        ];

        let run_val = match self
            .core
            .call(
                "runs.create",
                json!({
                    "kind": "review",
                    "ownerId": created_review_id,
                    "profileId": profile.id,
                    "profileSnapshot": profile,
                    "inputHash": sha256_hex(&serde_json::to_string(&messages).unwrap_or_default()),
                }),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                self.finalize_failed_review(&running, err.clone()).await;
                return Err(err);
            }
        };
        let run_id = match run_val.get("runId").and_then(Value::as_str) {
            Some(id) => id.to_string(),
            None => {
                let err = collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]);
                self.finalize_failed_review(&running, err.clone()).await;
                return Err(err);
            }
        };

        let allow_git_history = !is_codebase
            || codebase_manifest
                .iter()
                .any(|m| m.target_kind.as_deref() != Some("workspace"));
        let mut active_tools = if is_codebase {
            build_context_tools(ReviewMode::Codebase, ai_locale)
        } else {
            build_readonly_tools(review_mode, ai_locale)
        };
        if allow_git_history {
            active_tools.extend(build_git_history_tools(ai_locale));
        }
        if skill_resources.is_some() {
            active_tools.extend(build_skill_file_tools(ai_locale));
        }
        let mut lead_tools = Vec::new();
        if tools_enabled {
            lead_tools.extend(active_tools.clone());
            if subagent_enabled {
                lead_tools.push(build_subagent_tool(ai_locale));
            }
            if req.depth == ReviewDepth::Fast {
                lead_tools.push(build_submit_review_result_tool(ai_locale));
            }
        }

        let limitations = coverage.limitations.clone();
        let res = self
            .run_review_loop(
                ReviewLoopInput {
                    task_id,
                    workspace_id: req.workspace_id,
                    batch_id: None,
                    repositories: req.repositories,
                    snapshots,
                    profile,
                    key,
                    created_review_id: created_review_id.clone(),
                    expected_version: created_version,
                    run_id,
                    review_mode,
                    ai_locale,
                    custom_skill,
                    skill_resources,
                    requirement,
                    first_turn_json,
                    coverage,
                    review_target,
                    repo_names,
                    repo_sources,
                    total_scope_files,
                    total_excluded_files,
                    active_tools,
                    lead_tools,
                    effective_max_tool_calls,
                    tools_enabled,
                    diff_cache: Arc::new(Mutex::new(HashMap::new())),
                    context_cache: HashMap::new(),
                    messages,
                    seen_tool_calls: HashSet::new(),
                    fetched_diffs: initial_fetched_diffs,
                    read_files: HashMap::new(),
                    limitations,
                    usage_total: Map::new(),
                    total_calls: 0,
                    prior_elapsed_ms: 0,
                    segment_started_at: review_started_at,
                    orchestration: None,
                    pending_batch: None,
                    flags: ReviewLoopFlags::default(),
                    depth: req.depth,
                    trigger: req.trigger,
                    save_policy: req.save_policy,
                    deadline,
                    persist_progress: req.persist_progress,
                    headless_progress: req.on_progress,
                    headless_out: Some(Arc::clone(&headless_out)),
                    dependency_audit_meta,
                    dependency_vuln_table,
                },
                Arc::clone(&running),
            )
            .await;

        if let Err(err) = res {
            self.finalize_failed_review(&running, err.clone()).await;
            return Err(err);
        }

        let Some(mut outcome) = headless_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            let err = collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]);
            self.finalize_failed_review(&running, err.clone()).await;
            return Err(err);
        };
        outcome.provided_paths = provided_paths;
        outcome.effective_exclusions = effective_exclusions;
        outcome.review_rule_version_id = review_rule_version_id;
        Ok(outcome)
    }

    async fn run_resumed_review(
        &self,
        cp: ReviewCheckpoint,
        resumed_version: u64,
        running: Arc<RunningReview>,
    ) -> Result<(), AppError> {
        let segment_started_at = Instant::now();
        let cancel = running.cancel.clone();

        let profile = match self.load_profile(&cp.profile_id, Some(&cp.model)).await {
            Ok(p) => p,
            Err(err) => {
                let elapsed_ms = cp.elapsed_ms;
                self.save_checkpoint(cp);
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.elapsed_ms = Some(elapsed_ms);
                t.resumable = Some(true);
                return Err(err);
            }
        };
        let key = match self.credentials.resolve_key(&profile.id, None).await {
            Ok(k) => k,
            Err(err) => {
                let elapsed_ms = cp.elapsed_ms;
                self.save_checkpoint(cp);
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.elapsed_ms = Some(elapsed_ms);
                t.resumable = Some(true);
                return Err(err);
            }
        };
        if cancel.is_cancelled() {
            let elapsed_ms = cp.elapsed_ms;
            self.save_checkpoint(cp);
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.elapsed_ms = Some(elapsed_ms);
            t.resumable = Some(true);
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        let run_val = match self
            .core
            .call(
                "runs.create",
                json!({
                    "kind": "review",
                    "ownerId": cp.task_id,
                    "profileId": profile.id,
                    "profileSnapshot": profile,
                    "inputHash": sha256_hex(&serde_json::to_string(&cp.messages).unwrap_or_default()),
                }),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                let elapsed_ms = cp.elapsed_ms;
                self.save_checkpoint(cp);
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.elapsed_ms = Some(elapsed_ms);
                t.resumable = Some(true);
                return Err(err);
            }
        };
        let Some(run_id) = run_val
            .get("runId")
            .and_then(Value::as_str)
            .map(String::from)
        else {
            let elapsed_ms = cp.elapsed_ms;
            self.save_checkpoint(cp);
            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
            t.elapsed_ms = Some(elapsed_ms);
            t.resumable = Some(true);
            return Err(collate_error(
                "INTERNAL_ERROR",
                "generic.operationFailed",
                &[],
            ));
        };

        let task_id = cp.task_id.clone();
        // 恢复时结合最新服务商/模型并发配置刷新工具集；若历史消息里已出现过 spawn_subagent，
        // 保留工具定义以兼容严格校验历史 tool_calls 的接口，并由协调器按当前并发=0 软拒派发。
        let mut lead_tools = Vec::new();
        if cp.tools_enabled {
            lead_tools.extend(cp.active_tools.clone());
            let had_prior_subagent_call = cp.messages.iter().any(|m| {
                m.tool_calls
                    .as_ref()
                    .is_some_and(|tcs| tcs.iter().any(|tc| tc.function.name == "spawn_subagent"))
            });
            if profile.config.effective_max_concurrency() > 0 || had_prior_subagent_call {
                lead_tools.push(build_subagent_tool(cp.ai_locale));
            }
        }
        self.run_review_loop(
            ReviewLoopInput {
                task_id: task_id.clone(),
                workspace_id: cp.workspace_id,
                batch_id: cp.batch_id,
                repositories: cp.repositories,
                snapshots: cp.snapshots,
                profile,
                key,
                created_review_id: task_id,
                expected_version: resumed_version,
                run_id,
                review_mode: cp.review_mode,
                ai_locale: cp.ai_locale,
                custom_skill: cp.custom_skill,
                skill_resources: cp.skill_resources,
                requirement: cp.requirement,
                first_turn_json: cp.first_turn_json,
                coverage: cp.coverage,
                review_target: cp.review_target,
                repo_names: cp.repo_names,
                repo_sources: cp.repo_sources,
                total_scope_files: cp.total_scope_files,
                total_excluded_files: cp.total_excluded_files,
                active_tools: cp.active_tools,
                lead_tools,
                effective_max_tool_calls: cp.effective_max_tool_calls,
                tools_enabled: cp.tools_enabled,
                diff_cache: cp.diff_cache,
                context_cache: cp.context_cache,
                messages: cp.messages,
                seen_tool_calls: cp.seen_tool_calls,
                fetched_diffs: cp.fetched_diffs,
                read_files: cp.read_files,
                limitations: cp.limitations,
                usage_total: cp.usage_total,
                total_calls: cp.total_calls,
                prior_elapsed_ms: cp.elapsed_ms,
                segment_started_at,
                orchestration: cp.orchestration,
                pending_batch: cp.pending_batch,
                flags: cp.flags,
                depth: ReviewDepth::Deep,
                trigger: "desktop".to_string(),
                save_policy: ReportSavePolicy::Always,
                deadline: None,
                persist_progress: false,
                headless_progress: None,
                headless_out: None,
                dependency_audit_meta: cp.dependency_audit_meta,
                dependency_vuln_table: cp.dependency_vuln_table,
            },
            running,
        )
        .await
    }

    async fn run_review_loop(
        &self,
        input: ReviewLoopInput,
        running: Arc<RunningReview>,
    ) -> Result<(), AppError> {
        let cancel = running.cancel.clone();
        let ReviewLoopInput {
            task_id,
            workspace_id,
            batch_id,
            repositories,
            snapshots,
            profile,
            key,
            created_review_id,
            expected_version,
            run_id,
            review_mode,
            ai_locale,
            custom_skill,
            skill_resources,
            requirement,
            first_turn_json,
            coverage,
            review_target,
            repo_names,
            repo_sources,
            total_scope_files,
            total_excluded_files,
            active_tools,
            lead_tools,
            effective_max_tool_calls,
            tools_enabled,
            diff_cache,
            context_cache,
            mut messages,
            seen_tool_calls: initial_seen_tool_calls,
            fetched_diffs: initial_fetched_diffs,
            read_files: initial_read_files,
            limitations: initial_limitations,
            usage_total: initial_usage_total,
            total_calls: initial_total_calls,
            prior_elapsed_ms,
            segment_started_at,
            orchestration: initial_orchestration,
            pending_batch: initial_pending_batch,
            mut flags,
            depth,
            trigger,
            save_policy,
            deadline,
            persist_progress,
            headless_progress,
            headless_out,
            dependency_audit_meta,
            dependency_vuln_table,
        } = input;

        let default_repo_name = snapshots
            .first()
            .map(|s| s.repository_display_name.clone())
            .or_else(|| {
                review_target
                    .pointer("/items/0/repoName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            })
            .or_else(|| repo_names.values().min().cloned())
            .unwrap_or_default();
        let soft_round_limit = if depth == ReviewDepth::Fast {
            MAX_FAST_LEAD_SOFT_ROUNDS
        } else {
            MAX_LEAD_SOFT_ROUNDS
        };
        let submit_only_tools: Vec<ToolDefinition> = if depth == ReviewDepth::Fast && tools_enabled
        {
            vec![build_submit_review_result_tool(ai_locale)]
        } else {
            Vec::new()
        };

        let is_codebase = review_mode == ReviewMode::Codebase;
        let calls = Arc::new(AtomicUsize::new(initial_total_calls));
        let usage_total = Arc::new(Mutex::new(initial_usage_total));
        let seen_tool_calls = Arc::new(Mutex::new(initial_seen_tool_calls));

        // 若设置了绝对截止时间（--timeout），用子取消令牌 + 看门狗定时器硬约束主代理与全部子代理批次，
        // 避免子代理执行阶段拖过 deadline；退出时自动 abort 定时器确保无后台任务泄漏。
        struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                if let Some(h) = self.0.take() {
                    h.abort();
                }
            }
        }
        let loop_cancel = cancel.child_token();
        let deadline_fired = Arc::new(AtomicBool::new(false));
        let _deadline_guard = AbortOnDrop(deadline.map(|dl| {
            let tok = loop_cancel.clone();
            let fired = Arc::clone(&deadline_fired);
            tokio::spawn(async move {
                tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await;
                fired.store(true, Ordering::SeqCst);
                tok.cancel();
            })
        }));

        let allow_git_history = active_tools.iter().any(|t| t.function.name == "git_log");
        let runtime = Arc::new(ReviewRuntime {
            core: self.core.clone(),
            snapshots: snapshots.clone(),
            profile: profile.clone(),
            review_id: created_review_id.clone(),
            review_mode,
            ai_locale,
            allow_git_history,
            skill_resources: skill_resources.clone(),
            repo_names: repo_names.clone(),
            repo_sources: repo_sources.clone(),
            calls: Arc::clone(&calls),
            fetched_diffs: Mutex::new(initial_fetched_diffs),
            read_files: Mutex::new(initial_read_files),
            limitations: Mutex::new(initial_limitations),
            diff_cache: Arc::clone(&diff_cache),
            context_cache: Mutex::new(context_cache),
        });

        let rt_for_coord = Arc::clone(&runtime);
        let exec_tool_fn: crate::orchestrator::ToolExecFn = Arc::new(move |tc, seen, on_detail| {
            let rt = Arc::clone(&rt_for_coord);
            Box::pin(async move {
                rt.execute_readonly_tool_call(tc, seen, on_detail, false)
                    .await
            })
        });

        let usage_for_coord = Arc::clone(&usage_total);
        let running_for_usage = Arc::clone(&running);
        let on_usage: crate::orchestrator::UsageCallback = Arc::new(move |delta| {
            let next_map = {
                let mut u = usage_for_coord.lock().unwrap_or_else(|e| e.into_inner());
                *u = add_usage(&u, &delta);
                u.clone()
            };
            if !next_map.is_empty() {
                let mut t = running_for_usage
                    .task
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                t.usage = Some(next_map);
            }
        });

        let calls_for_coord = Arc::clone(&calls);
        let running_for_calls = Arc::clone(&running);
        let on_tool_count: crate::orchestrator::ToolCountCallback = Arc::new(move |delta| {
            let next_total = calls_for_coord.fetch_add(delta, Ordering::SeqCst) + delta;
            let mut t = running_for_calls
                .task
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            t.tool_calls = Some(next_total);
        });

        let running_for_prog = Arc::clone(&running);
        let emit_for_prog = Arc::clone(&self.emit_review);
        let on_progress: crate::orchestrator::ProgressCallback = Arc::new(move |progress, orch| {
            let snap = {
                let mut t = running_for_prog
                    .task
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                t.progress = Some(progress);
                t.orchestration = Some(orch);
                serde_json::to_value(&*t).unwrap_or(Value::Null)
            };
            (emit_for_prog)(snap);
        });

        let effective_max_concurrency = profile.config.effective_max_concurrency() as usize;
        let request_gate = self.concurrency_pool.gate(
            &profile.id,
            &profile.config.model,
            profile.config.provider_max_concurrency() as usize,
            profile
                .config
                .model_max_concurrency_override()
                .map(|v| v as usize),
        );

        let coord_opts = SubagentCoordinatorOptions {
            mode: review_mode,
            profile_config: profile.config.clone(),
            api_key: key.clone(),
            ai_locale,
            requirement: requirement.clone(),
            first_turn_json: first_turn_json.clone(),
            readonly_tools: active_tools.clone(),
            effective_lead_budget: effective_max_tool_calls,
            cancel: loop_cancel.clone(),
            execute_tool_call: exec_tool_fn,
            on_usage,
            on_tool_call_count: on_tool_count,
            on_progress,
            max_soft_rounds: None,
            max_concurrent_subagents: effective_max_concurrency,
            request_gate: Some(request_gate.clone()),
        };
        let coordinator = Arc::new(match initial_orchestration {
            Some(cp) => SubagentCoordinator::from_checkpoint(coord_opts, cp, prior_elapsed_ms),
            None => SubagentCoordinator::new(coord_opts),
        });

        // 始终维护上一轮完整边界，确保失败或中途停止时断点里的 messages 与工具去重集严格一致。
        let mut boundary_messages_len = messages.len();
        let mut boundary_flags = flags.clone();
        let mut boundary_seen = seen_tool_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut boundary_fetched = runtime
            .fetched_diffs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut boundary_read = runtime
            .read_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut boundary_limitations = runtime
            .limitations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut boundary_orch = coordinator.export_checkpoint();
        let mut interrupted_pending_batch: Option<PendingTurnBatch> = None;
        let mut report_saved = false;

        let loop_result: Result<(), AppError> = async {
            let mut last_emit_ms: u64 = 0;

            // 若上次在子代理批次中途因 429 熔断或手动停止而中断，先原地续跑未完成子代理并补齐该轮工具结果，
            // 无需重复调用主代理或重跑已完成子代理。
            if let Some(mut pb) = initial_pending_batch {
                if loop_cancel.is_cancelled() {
                    interrupted_pending_batch = Some(pb);
                    return Err(if deadline_fired.load(Ordering::SeqCst) {
                        collate_error("TIMEOUT", "core.timeout", &[])
                    } else {
                        collate_error("CANCELLED", "core.cancelled", &[])
                    });
                }
                match coordinator.resume_batch(pb.subagent_batch).await {
                    Ok(sub_outcomes) => {
                        for (j, outcome) in sub_outcomes.into_iter().enumerate() {
                            pb.round_tool_bytes =
                                pb.round_tool_bytes.saturating_add(outcome.content.len());
                            pb.round_outcomes[pb.spawn_indices[j]] = outcome.content;
                            if outcome.valid {
                                pb.round_valid_calls += 1;
                            } else {
                                pb.round_invalid_calls += 1;
                                if let Some(err) = outcome.protocol_error {
                                    pb.last_protocol_error = Some(err);
                                }
                            }
                        }
                        for (i, tc) in pb.tool_calls.into_iter().enumerate() {
                            messages.push(ChatMessage::tool(
                                tc.id,
                                std::mem::take(&mut pb.round_outcomes[i]),
                            ));
                        }
                        boundary_messages_len = messages.len();
                        boundary_flags = flags.clone();
                        boundary_seen = seen_tool_calls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        boundary_fetched = runtime
                            .fetched_diffs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        boundary_read = runtime
                            .read_files
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        boundary_limitations = runtime
                            .limitations
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        boundary_orch = coordinator.export_checkpoint();
                        if pb.round_duplicate_calls > 0
                            && pb.round_duplicate_calls == pb.round_valid_calls
                            && pb.round_invalid_calls == 0
                        {
                            flags.consecutive_duplicate_rounds += 1;
                            if flags.consecutive_duplicate_rounds >= 3 {
                                flags.loop_guard_triggered = true;
                            }
                        } else {
                            flags.consecutive_duplicate_rounds = 0;
                        }
                        if pb.round_budget_blocked_calls > 0
                            && pb.round_valid_calls == 0
                            && pb.round_invalid_calls == 0
                        {
                            flags.budget_notice_rounds += 1;
                            if flags.budget_notice_rounds >= 2 {
                                return Err(collate_error(
                                    "CONTENT_LIMIT",
                                    "executor.toolBudgetReached",
                                    &[],
                                ));
                            }
                        } else {
                            flags.budget_notice_rounds = 0;
                        }
                        if pb.round_valid_calls > 0 {
                            flags.consecutive_invalid_rounds = 0;
                        } else if pb.round_invalid_calls > 0 {
                            flags.consecutive_invalid_rounds += 1;
                            if flags.consecutive_invalid_rounds >= MAX_CONSECUTIVE_INVALID_TOOL_ROUNDS
                                && let Some(err) = pb.last_protocol_error
                            {
                                return Err(err);
                            }
                        }
                    }
                    Err(abort) => {
                        pb.subagent_batch = abort.pending;
                        interrupted_pending_batch = Some(pb);
                        return Err(abort.error);
                    }
                }
            }

            loop {
                boundary_messages_len = messages.len();
                boundary_flags = flags.clone();
                boundary_seen = seen_tool_calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                boundary_fetched = runtime
                    .fetched_diffs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                boundary_read = runtime
                    .read_files
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                boundary_limitations = runtime
                    .limitations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                boundary_orch = coordinator.export_checkpoint();

                if loop_cancel.is_cancelled() {
                    return Err(if deadline_fired.load(Ordering::SeqCst) {
                        collate_error("TIMEOUT", "core.timeout", &[])
                    } else {
                        collate_error("CANCELLED", "core.cancelled", &[])
                    });
                }
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    return Err(collate_error("TIMEOUT", "core.timeout", &[]));
                }
                flags.rounds += 1;
                if tools_enabled && flags.rounds >= soft_round_limit {
                    flags.soft_round_limit_reached = true;
                }
                if depth == ReviewDepth::Fast
                    && tools_enabled
                    && flags.rounds == FAST_WRAP_UP_ROUND
                    && !flags.wrap_up_prompted
                {
                    flags.wrap_up_prompted = true;
                    let hint = if ai_locale == Locale::En {
                        "Approaching fast-mode round limit. Finish verification and call submit_review_result now."
                    } else {
                        "即将达到快速档轮次上限，请立即收口并调用 submit_review_result 提交结构化审查结果。"
                    };
                    messages.push(ChatMessage::user(hint));
                }
                if let Some(ref cb) = headless_progress {
                    let round_num = flags.rounds;
                    let tc = calls.load(Ordering::SeqCst);
                    let pct = (0.20 + 0.70 * (1.0 - 1.0 / (1.0 + round_num as f64 * 0.45)))
                        .clamp(0.20, 0.90);
                    (cb.0)(
                        pct,
                        format!("Reviewing ({}, round {}, {} tool calls)", depth.as_str(), round_num, tc),
                    );
                }
                if persist_progress {
                    let _ = self
                        .core
                        .call(
                            "reviews.updateProgress",
                            json!({
                                "reviewId": created_review_id,
                                "progress": {
                                    "phase": "running",
                                    "mode": depth.as_str(),
                                    "round": flags.rounds,
                                    "toolCalls": calls.load(Ordering::SeqCst),
                                }
                            }),
                        )
                        .await;
                }
                {
                    let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                    t.preview = Some(String::new());
                }
                let budget_allows = match effective_max_tool_calls {
                    Some(limit) => limit > 0 && flags.lead_calls < limit,
                    None => true,
                };
                // 上下文接近模型窗口或本地输入预算时提前收尾：结合首轮字节估算与上轮真实 prompt_tokens。
                let hit_byte_soft = estimate_request_bytes(&messages, &lead_tools, &profile.config)
                    >= context_soft_limit_bytes(&profile.config);
                let hit_token_soft = context_soft_limit_tokens(&profile.config)
                    .zip(flags.last_prompt_tokens)
                    .is_some_and(|(limit, actual)| actual >= limit);
                if tools_enabled
                    && !flags.context_soft_limit_reached
                    && (hit_byte_soft || hit_token_soft)
                {
                    flags.context_soft_limit_reached = true;
                }
                let allow_tools = tools_enabled
                    && budget_allows
                    && !flags.leaked_markup_retried
                    && !flags.loop_guard_triggered
                    && !flags.soft_round_limit_reached
                    && !flags.context_soft_limit_reached;

                if tools_enabled
                    && (flags.loop_guard_triggered
                        || flags.soft_round_limit_reached
                        || flags.context_soft_limit_reached)
                    && !flags.wrap_up_prompted
                {
                    flags.wrap_up_prompted = true;
                    let wrap_key = if flags.loop_guard_triggered {
                        "reportAudit.loopGuardWrapUpPrompt"
                    } else if flags.soft_round_limit_reached {
                        "reportAudit.roundLimitWrapUpPrompt"
                    } else {
                        "reportAudit.contextBudgetWrapUpPrompt"
                    };
                    messages.push(ChatMessage::user(ai_t(
                        "desktop", wrap_key, &[], ai_locale,
                    )));
                }

                let round_tools = if allow_tools {
                    lead_tools.as_slice()
                } else if depth == ReviewDepth::Fast
                    && tools_enabled
                    && !flags.leaked_markup_retried
                    && !flags.findings_repair_retried
                {
                    // 快速档收口时仍保留 submit_review_result，确保模型能用结构化工具直接结束。
                    submit_only_tools.as_slice()
                } else {
                    &[]
                };
                let pre_call_progress = {
                    let t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                    t.progress.clone()
                };
                let retried_429 = Arc::new(AtomicBool::new(false));
                let retried_429_cb = Arc::clone(&retried_429);
                let retry_task = Arc::clone(&running.task);
                let retry_emit = Arc::clone(&self.emit_review);
                let on_retry = RetryNoticeCallback::new(move |notice| {
                    if notice.status != 429 {
                        return;
                    }
                    retried_429_cb.store(true, Ordering::SeqCst);
                    let attempt_s = notice.attempt.to_string();
                    let max_s = notice.max_retries.to_string();
                    let msg = if notice.delay_ms >= 1000 {
                        let secs_s = notice.delay_ms.div_ceil(1000).to_string();
                        desktop_t_params(
                            "executor.rateLimitRetrying",
                            &[
                                ("seconds", &secs_s),
                                ("attempt", &attempt_s),
                                ("max", &max_s),
                            ],
                        )
                    } else {
                        desktop_t_params(
                            "executor.rateLimitRetryingSoon",
                            &[("attempt", &attempt_s), ("max", &max_s)],
                        )
                    };
                    let snap = {
                        let mut t = retry_task.lock().unwrap_or_else(|e| e.into_inner());
                        t.progress = Some(msg);
                        serde_json::to_value(&*t).unwrap_or(Value::Null)
                    };
                    (retry_emit)(snap);
                });
                let wait_task = Arc::clone(&running.task);
                let wait_emit = Arc::clone(&self.emit_review);
                let wait_pre_progress = pre_call_progress.clone();
                let on_wait = WaitNoticeCallback::new(move |notice| {
                    let next_progress = match notice {
                        WaitNotice::ConcurrencySlot => {
                            Some(desktop_t("executor.waitingConcurrencySlot"))
                        }
                        WaitNotice::RateLimitCooldown { remaining_ms } => {
                            if remaining_ms >= 1000 {
                                let secs_s = remaining_ms.div_ceil(1000).to_string();
                                Some(desktop_t_params(
                                    "executor.waitingRateLimitCooldown",
                                    &[("seconds", &secs_s)],
                                ))
                            } else {
                                Some(desktop_t("executor.waitingRateLimitCooldownSoon"))
                            }
                        }
                        WaitNotice::Resumed => wait_pre_progress.clone(),
                    };
                    let snap = {
                        let mut t = wait_task.lock().unwrap_or_else(|e| e.into_inner());
                        t.progress = next_progress;
                        serde_json::to_value(&*t).unwrap_or(Value::Null)
                    };
                    (wait_emit)(snap);
                });
                let remaining_timeout_ms = deadline.map(|dl| {
                    dl.saturating_duration_since(Instant::now())
                        .as_millis()
                        .max(1) as u64
                });
                let result = complete(
                    &profile.config,
                    &key,
                    &messages,
                    round_tools,
                    &loop_cancel,
                    |text| {
                        let restored = retried_429.swap(false, Ordering::SeqCst);
                        let now = now_ms();
                        let should_emit = restored || now.saturating_sub(last_emit_ms) > 80;
                        let snap = {
                            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                            if restored {
                                t.progress = pre_call_progress.clone();
                            }
                            t.preview.get_or_insert_with(String::new).push_str(text);
                            if should_emit {
                                Some(serde_json::to_value(&*t).unwrap_or(Value::Null))
                            } else {
                                None
                            }
                        };
                        if let Some(s) = snap {
                            last_emit_ms = now;
                            (self.emit_review)(s);
                        }
                    },
                    CompleteOptions {
                        total_timeout_ms: remaining_timeout_ms,
                        rate_limit_max_retries: (depth == ReviewDepth::Fast)
                            .then_some(FAST_RATE_LIMIT_MAX_RETRIES),
                        rate_limit_max_wait_ms: (depth == ReviewDepth::Fast)
                            .then_some(FAST_RATE_LIMIT_MAX_WAIT_MS),
                        on_retry: Some(on_retry),
                        request_gate: Some(request_gate.clone()),
                        request_priority: RequestPriority::Lead,
                        on_wait: Some(on_wait),
                        ..CompleteOptions::default()
                    },
                )
                .await?;
                if retried_429.swap(false, Ordering::SeqCst) {
                    let snap = {
                        let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                        t.progress = pre_call_progress;
                        serde_json::to_value(&*t).unwrap_or(Value::Null)
                    };
                    (self.emit_review)(snap);
                }

                if let Some(pt) = extract_prompt_tokens(&result.usage) {
                    flags.last_prompt_tokens = Some(pt);
                }
                let next_usage = {
                    let mut u = usage_total.lock().unwrap_or_else(|e| e.into_inner());
                    *u = add_usage(&u, &result.usage);
                    u.clone()
                };
                let cur_calls = calls.load(Ordering::SeqCst);
                let tool_calls = result.message.tool_calls.clone().unwrap_or_default();
                let content_text = result.message.content.clone().unwrap_or_default();
                {
                    let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                    if !next_usage.is_empty() {
                        t.usage = Some(next_usage.clone());
                    }
                    t.tool_calls = Some(cur_calls);
                }
                if !tool_calls.is_empty() {
                    self.emit_task_snapshot(&running);
                }
                messages.push(result.message);

                let mut submitted_structured: Option<StructuredReview> = None;
                let mut submit_parse_error: Option<String> = None;
                if depth == ReviewDepth::Fast
                    && let Some(submit_tc) = tool_calls
                        .iter()
                        .find(|tc| tc.function.name == "submit_review_result")
                {
                    match parse_structured_review_json(
                        &submit_tc.function.arguments,
                        &default_repo_name,
                    ) {
                        Ok(parsed) => {
                            submitted_structured = Some(parsed);
                        }
                        Err(detail) => {
                            submit_parse_error = Some(detail);
                        }
                    }
                }

                if submitted_structured.is_some() || tool_calls.is_empty() {
                    let (raw_clean_markdown, structured) = if let Some(parsed) =
                        submitted_structured
                    {
                        (render_structured_markdown(&parsed, ai_locale), parsed)
                    } else {
                        let markdown = content_text.trim();
                        if markdown.is_empty() {
                            return Err(collate_error(
                                "INCOMPLETE_OUTPUT",
                                "executor.emptyReportOutput",
                                &[],
                            ));
                        }
                        if contains_leaked_tool_markup(markdown) {
                            if !flags.leaked_markup_retried {
                                flags.leaked_markup_retried = true;
                                messages.push(ChatMessage::user(ai_t(
                                    "desktop",
                                    "reportAudit.leakedMarkupRetryPrompt",
                                    &[],
                                    ai_locale,
                                )));
                                continue;
                            }
                            return Err(collate_error(
                                "INCOMPLETE_OUTPUT",
                                "executor.leakedToolMarkup",
                                &[],
                            ));
                        }
                        let (stripped, extracted) =
                            extract_trailing_findings_comment(markdown, &default_repo_name);
                        match extracted {
                            Some(Ok(parsed)) => {
                                let body = if stripped.trim().is_empty() {
                                    // 若修复重试时模型仅补充了尾块注释，优先保留上一轮 assistant 输出的正文报告。
                                    let prior_body = if flags.findings_repair_retried {
                                        messages
                                            .iter()
                                            .rev()
                                            .skip(1)
                                            .find(|m| m.role == "assistant")
                                            .and_then(|m| m.content.as_deref())
                                            .map(|c| {
                                                let (s, _) = extract_trailing_findings_comment(
                                                    c.trim(),
                                                    &default_repo_name,
                                                );
                                                s
                                            })
                                            .filter(|s| !s.trim().is_empty())
                                    } else {
                                        None
                                    };
                                    prior_body.unwrap_or_else(|| {
                                        render_structured_markdown(&parsed, ai_locale)
                                    })
                                } else {
                                    stripped
                                };
                                (body, parsed)
                            }
                            Some(Err(detail)) => {
                                if !flags.findings_repair_retried {
                                    flags.findings_repair_retried = true;
                                    let repair_prompt = if ai_locale == Locale::En {
                                        format!(
                                            "Your trailing collate-findings-v1 JSON block could not be parsed ({detail}). Reply with the review and a valid single-line `<!-- collate-findings-v1 {{\"summary\":\"...\",\"findings\":[...]}} -->` comment."
                                        )
                                    } else {
                                        format!(
                                            "你末尾的 collate-findings-v1 JSON 块解析失败（{detail}）。请重新输出完整报告并在末尾附上合法的单行 `<!-- collate-findings-v1 {{\"summary\":\"...\",\"findings\":[...]}} -->` 注释。"
                                        )
                                    };
                                    messages.push(ChatMessage::user(repair_prompt));
                                    continue;
                                }
                                let body = if stripped.trim().is_empty() {
                                    markdown.to_string()
                                } else {
                                    stripped
                                };
                                (body, StructuredReview::parse_failed())
                            }
                            None => {
                                if depth == ReviewDepth::Fast || headless_out.is_some() {
                                    if !flags.findings_repair_retried {
                                        flags.findings_repair_retried = true;
                                        let prompt = if depth == ReviewDepth::Fast {
                                            if ai_locale == Locale::En {
                                                "Please finish by calling submit_review_result(summary, findings) or appending a valid `<!-- collate-findings-v1 {\"summary\":\"...\",\"findings\":[...]} -->` comment."
                                            } else {
                                                "请调用 submit_review_result(summary, findings) 结束审查，或在回复末尾附加合法的 `<!-- collate-findings-v1 {\"summary\":\"...\",\"findings\":[...]} -->` 注释。"
                                            }
                                        } else if ai_locale == Locale::En {
                                            "Your report is missing the required trailing structured findings comment. Please append a valid single-line `<!-- collate-findings-v1 {\"summary\":\"...\",\"findings\":[...]} -->` comment summarizing all verified issues (or `\"findings\":[]` if none)."
                                        } else {
                                            "你的审查报告缺少必需的末尾结构化摘要注释。请在回复末尾另起一行附加合法的单行 `<!-- collate-findings-v1 {\"summary\":\"...\",\"findings\":[...]} -->` 注释，汇总所有已核实的问题（无问题则填 `\"findings\":[]`）。"
                                        };
                                        messages.push(ChatMessage::user(prompt));
                                        continue;
                                    }
                                    (markdown.to_string(), StructuredReview::parse_failed())
                                } else {
                                    (markdown.to_string(), StructuredReview::default())
                                }
                            }
                        }
                    };
                    let clean_markdown = attach_dependency_summary_table(
                        raw_clean_markdown,
                        dependency_vuln_table.as_deref(),
                    );

                    if cancel.is_cancelled() {
                        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                    }
                    let orchestration_meta = coordinator.build_report_meta();
                    {
                        let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                        t.state = "finalizing".to_string();
                        t.progress = Some(desktop_t("executor.savingReport"));
                    }
                    self.emit_task_snapshot(&running);

                    let mut final_limitations = runtime
                        .limitations
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    final_limitations.extend(coordinator.get_limitations());
                    if flags.loop_guard_triggered {
                        final_limitations.push(ai_t(
                            "desktop",
                            "reportAudit.limitationLoopGuardTriggered",
                            &[],
                            ai_locale,
                        ));
                    } else if flags.soft_round_limit_reached {
                        let rounds_s = soft_round_limit.to_string();
                        final_limitations.push(ai_t(
                            "desktop",
                            "reportAudit.limitationRoundLimitReached",
                            &[("rounds", &rounds_s)],
                            ai_locale,
                        ));
                    } else if flags.context_soft_limit_reached {
                        final_limitations.push(ai_t(
                            "desktop",
                            "reportAudit.limitationContextBudgetReached",
                            &[],
                            ai_locale,
                        ));
                    }

                    let fetched_count = runtime
                        .fetched_diffs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .len();
                    let read_files_vec: Vec<Value> = runtime
                        .read_files
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .values()
                        .map(|r| {
                            json!({
                                "repoId": r.repo_id,
                                "repoName": r.repo_name,
                                "path": r.path,
                            })
                        })
                        .collect();
                    let total_calls_now = calls.load(Ordering::SeqCst);
                    let calls_s = total_calls_now.to_string();

                    if is_codebase {
                        if profile.config.max_tool_calls == 0 {
                            final_limitations.push(ai_t(
                                "desktop",
                                "reportAudit.limitationMaxToolsZeroCodebase",
                                &[],
                                ai_locale,
                            ));
                        } else {
                            let read_s = read_files_vec.len().to_string();
                            let total_s = total_scope_files.to_string();
                            final_limitations.push(ai_t(
                                "desktop",
                                "reportAudit.limitationReadFiles",
                                &[("read", &read_s), ("total", &total_s), ("calls", &calls_s)],
                                ai_locale,
                            ));
                        }
                        if total_excluded_files > 0 {
                            let ex_s = total_excluded_files.to_string();
                            final_limitations.push(ai_t(
                                "desktop",
                                "reportAudit.limitationExcludedFiles",
                                &[("count", &ex_s)],
                                ai_locale,
                            ));
                        }
                    } else {
                        if profile.config.max_tool_calls == 0 {
                            final_limitations.push(ai_t(
                                "desktop",
                                "reportAudit.limitationMaxToolsZeroDiff",
                                &[],
                                ai_locale,
                            ));
                        } else {
                            let fetched_s = fetched_count.to_string();
                            let prov_s = coverage.provided.len().to_string();
                            final_limitations.push(ai_t(
                                "desktop",
                                "reportAudit.limitationFetchedDiffs",
                                &[("fetched", &fetched_s), ("total", &prov_s), ("calls", &calls_s)],
                                ai_locale,
                            ));
                        }
                        if !coverage.omitted.is_empty() {
                            let om_s = coverage.omitted.len().to_string();
                            final_limitations.push(ai_t(
                                "desktop",
                                "reportAudit.limitationOmittedDiffs",
                                &[("count", &om_s)],
                                ai_locale,
                            ));
                        }
                    }

                    let audit_heading = ai_t("desktop", "reportAudit.heading", &[], ai_locale);
                    let bullets = final_limitations
                        .iter()
                        .map(|s| format!("- {s}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let final_markdown =
                        format!("{clean_markdown}\n\n---\n\n## {audit_heading}\n\n{bullets}\n");

                    let mut metadata = Map::new();
                    metadata.insert("profileId".to_string(), json!(profile.id));
                    metadata.insert("profileVersion".to_string(), json!(profile.version));
                    metadata.insert("model".to_string(), json!(profile.config.model));
                    metadata.insert("reviewDepth".to_string(), json!(depth.as_str()));
                    metadata.insert("trigger".to_string(), json!(trigger));
                    let thinking_mode = profile.config.thinking.trim();
                    if !thinking_mode.is_empty() {
                        metadata.insert("thinking".to_string(), json!(thinking_mode));
                    }
                    if let Some(ref bid) = batch_id {
                        metadata.insert("batchId".to_string(), json!(bid));
                    }
                    if let Some((ref sid, ref skill_name, _)) = custom_skill {
                        metadata.insert("skillId".to_string(), json!(sid));
                        metadata.insert("skillName".to_string(), json!(skill_name));
                    }
                    if let Some(ref dep_meta) = dependency_audit_meta {
                        metadata.insert("dependencyAudit".to_string(), dep_meta.clone());
                    }
                    metadata.insert("usage".to_string(), Value::Object(next_usage.clone()));
                    metadata.insert("toolCalls".to_string(), json!(total_calls_now));
                    let duration_ms = prior_elapsed_ms
                        .saturating_add(segment_started_at.elapsed().as_millis() as u64)
                        .max(1);
                    metadata.insert("durationMs".to_string(), json!(duration_ms));
                    metadata.insert("fetchedDiffCount".to_string(), json!(fetched_count));
                    if is_codebase {
                        metadata.insert("fetchedFileCount".to_string(), json!(read_files_vec.len()));
                        metadata.insert("totalScopeFiles".to_string(), json!(total_scope_files));
                        metadata.insert("readFiles".to_string(), Value::Array(read_files_vec));
                    }
                    metadata.insert("reviewTarget".to_string(), review_target.clone());
                    metadata.insert("promptVersion".to_string(), json!("review-v4"));
                    if !structured.findings.is_empty()
                        || !structured.summary.is_empty()
                        || depth == ReviewDepth::Fast
                    {
                        metadata.insert(
                            "severityCounts".to_string(),
                            serde_json::to_value(&structured.severity_counts).unwrap_or(Value::Null),
                        );
                        metadata.insert(
                            "findings".to_string(),
                            serde_json::to_value(&structured.findings).unwrap_or(Value::Null),
                        );
                        if !structured.summary.is_empty() {
                            metadata.insert("summary".to_string(), json!(structured.summary));
                        }
                    }
                    if structured.structured_parse_failed {
                        metadata.insert("structuredParseFailed".to_string(), json!(true));
                    }
                    if let Some(meta) = orchestration_meta {
                        metadata.insert(
                            "orchestration".to_string(),
                            serde_json::to_value(meta).unwrap_or(Value::Null),
                        );
                    }

                    let should_archive = match &save_policy {
                        ReportSavePolicy::Always => true,
                        ReportSavePolicy::Never => false,
                        ReportSavePolicy::FailOnly {
                            fail_on,
                            min_confidence,
                            touched_paths,
                        } => !filter_blocking_findings(
                            &structured.findings,
                            *fail_on,
                            *min_confidence,
                            touched_paths.as_ref(),
                        )
                        .is_empty(),
                    };

                    let final_cov = Coverage {
                        complete: coverage.complete,
                        provided: coverage.provided.clone(),
                        omitted: coverage.omitted.clone(),
                        limitations: final_limitations,
                    };
                    let saved_report_id = if should_archive {
                        let finished = self
                            .core
                            .call(
                                "reviews.finish",
                                json!({
                                    "reviewId": created_review_id,
                                    "expectedVersion": expected_version,
                                    "rawMarkdown": final_markdown,
                                    "coverage": final_cov,
                                    "metadata": Value::Object(metadata),
                                    "trigger": trigger,
                                }),
                            )
                            .await?;
                        let rid = finished
                            .get("reportId")
                            .and_then(Value::as_str)
                            .map(String::from);
                        {
                            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(s) = finished.get("state").and_then(Value::as_str) {
                                t.state = s.to_string();
                            }
                            t.report_id = rid.clone();
                            t.elapsed_ms = Some(duration_ms);
                            t.resumable = None;
                            t.progress = Some(desktop_t("executor.archived"));
                        }
                        rid
                    } else {
                        let _ = self
                            .core
                            .call(
                                "reviews.completeWithoutReport",
                                json!({
                                    "reviewId": created_review_id,
                                    "expectedVersion": expected_version,
                                    "coverage": final_cov,
                                }),
                            )
                            .await;
                        {
                            let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                            t.state = "completed".to_string();
                            t.elapsed_ms = Some(duration_ms);
                            t.resumable = None;
                        }
                        None
                    };

                    report_saved = true;
                    self.remove_checkpoint(&task_id);
                    let input_versions = if is_codebase {
                        json!({ "targets": repositories })
                    } else {
                        json!({ "snapshotIds": snapshots.iter().map(|s| &s.id).collect::<Vec<_>>() })
                    };
                    let _ = self
                        .core
                        .call(
                            "runs.finish",
                            json!({
                                "runId": run_id,
                                "state": "completed",
                                "usage": next_usage,
                                "inputVersions": input_versions,
                                "output": final_markdown,
                            }),
                        )
                        .await;
                    if let Some(slot) = headless_out.as_ref() {
                        *slot.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(HeadlessReviewOutcome {
                                review_id: created_review_id.clone(),
                                report_id: saved_report_id,
                                markdown: final_markdown,
                                structured,
                                profile_id: profile.id.clone(),
                                model: profile.config.model.clone(),
                                depth,
                                usage: next_usage,
                                tool_calls: total_calls_now,
                                duration_ms,
                                provided_paths: Vec::new(),
                                effective_exclusions: Vec::new(),
                                review_rule_version_id: None,
                            });
                    }
                    self.emit_task_snapshot(&running);
                    return Ok(());
                }

                let mut round_valid_calls: usize = 0;
                let mut round_invalid_calls: usize = 0;
                let mut round_duplicate_calls: usize = 0;
                let mut round_budget_blocked_calls: usize = 0;
                // 单轮取证增量上限：按模型有效软水位等比缩放，避免一次并行读取把小上下文模型顶穿。
                let round_tool_budget =
                    (context_soft_limit_bytes(&profile.config) / 4).max(8 * 1024);
                let mut round_tool_bytes: usize = 0;
                let mut last_protocol_error: Option<AppError> = None;
                let mut round_outcomes: Vec<String> = vec![String::new(); tool_calls.len()];
                let mut spawn_indices: Vec<usize> = Vec::new();
                let mut spawn_calls: Vec<ToolCall> = Vec::new();

                for (i, tc) in tool_calls.iter().enumerate() {
                    if loop_cancel.is_cancelled() {
                        return Err(if deadline_fired.load(Ordering::SeqCst) {
                            collate_error("TIMEOUT", "core.timeout", &[])
                        } else {
                            collate_error("CANCELLED", "core.cancelled", &[])
                        });
                    }
                    let exceeded =
                        effective_max_tool_calls.is_some_and(|lim| flags.lead_calls >= lim);
                    let round_budget_reached = round_tool_bytes >= round_tool_budget;
                    if tool_calls_blocked(
                        flags.leaked_markup_retried,
                        flags.loop_guard_triggered,
                        flags.soft_round_limit_reached,
                        flags.context_soft_limit_reached,
                        exceeded,
                    ) || round_budget_reached
                    {
                        round_budget_blocked_calls += 1;
                        let blocked_key = if round_budget_reached
                            && !(flags.leaked_markup_retried
                                || flags.loop_guard_triggered
                                || flags.soft_round_limit_reached
                                || flags.context_soft_limit_reached
                                || exceeded)
                        {
                            "reportAudit.roundContextNotice"
                        } else {
                            blocked_tool_notice_key(
                                flags.loop_guard_triggered,
                                flags.soft_round_limit_reached,
                                flags.context_soft_limit_reached,
                            )
                        };
                        round_outcomes[i] = json!({
                            "notice": ai_t("desktop", blocked_key, &[], ai_locale),
                        })
                        .to_string();
                        continue;
                    }
                    flags.lead_calls += 1;
                    let total_now = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    {
                        let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                        t.tool_calls = Some(total_now);
                    }
                    if tc.function.name == "submit_review_result" {
                        round_invalid_calls += 1;
                        let detail = submit_parse_error
                            .as_deref()
                            .unwrap_or("invalid submit_review_result payload");
                        round_outcomes[i] = json!({
                            "error": {
                                "code": "INVALID_ARGUMENT",
                                "message": format!("Invalid submit_review_result arguments ({detail}). Required fields: summary (string), findings (array of {{severity, confidence, path, title, evidence, fix}})."),
                            }
                        })
                        .to_string();
                        continue;
                    }
                    if tc.function.name == "spawn_subagent" {
                        spawn_indices.push(i);
                        spawn_calls.push(tc.clone());
                        continue;
                    }
                    let running_detail = Arc::clone(&running);
                    let coord_detail = Arc::clone(&coordinator);
                    let emit_detail = Arc::clone(&self.emit_review);
                    let detail_cb: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |detail: String| {
                        let snap = {
                            let mut t = running_detail.task.lock().unwrap_or_else(|e| e.into_inner());
                            t.progress = Some(detail.clone());
                            serde_json::to_value(&*t).unwrap_or(Value::Null)
                        };
                        coord_detail.set_lead_detail(&detail);
                        (emit_detail)(snap);
                    });
                    let outcome = runtime
                        .execute_readonly_tool_call(
                            tc.clone(),
                            Arc::clone(&seen_tool_calls),
                            detail_cb,
                            true,
                        )
                        .await;
                    if outcome.valid {
                        round_valid_calls += 1;
                        if outcome.duplicate {
                            round_duplicate_calls += 1;
                        }
                    } else {
                        round_invalid_calls += 1;
                        if let Some(err) = outcome.protocol_error {
                            last_protocol_error = Some(err);
                        }
                    }
                    round_tool_bytes = round_tool_bytes.saturating_add(outcome.content.len());
                    round_outcomes[i] = outcome.content;
                }

                if !spawn_calls.is_empty() {
                    match coordinator.spawn_batch(&spawn_calls).await {
                        Ok(sub_outcomes) => {
                            for (j, outcome) in sub_outcomes.into_iter().enumerate() {
                                round_tool_bytes =
                                    round_tool_bytes.saturating_add(outcome.content.len());
                                round_outcomes[spawn_indices[j]] = outcome.content;
                                if outcome.valid {
                                    round_valid_calls += 1;
                                } else {
                                    round_invalid_calls += 1;
                                    if let Some(err) = outcome.protocol_error {
                                        last_protocol_error = Some(err);
                                    }
                                }
                            }
                        }
                        Err(abort) => {
                            interrupted_pending_batch = Some(PendingTurnBatch {
                                tool_calls,
                                round_outcomes,
                                spawn_indices,
                                round_valid_calls,
                                round_invalid_calls,
                                round_duplicate_calls,
                                round_budget_blocked_calls,
                                round_tool_bytes,
                                last_protocol_error,
                                subagent_batch: abort.pending,
                            });
                            return Err(abort.error);
                        }
                    }
                }

                for (i, tc) in tool_calls.into_iter().enumerate() {
                    messages.push(ChatMessage::tool(tc.id, std::mem::take(&mut round_outcomes[i])));
                }

                if round_duplicate_calls > 0
                    && round_duplicate_calls == round_valid_calls
                    && round_invalid_calls == 0
                {
                    flags.consecutive_duplicate_rounds += 1;
                    if flags.consecutive_duplicate_rounds >= 3 {
                        flags.loop_guard_triggered = true;
                    }
                } else {
                    flags.consecutive_duplicate_rounds = 0;
                }
                if round_budget_blocked_calls > 0
                    && round_valid_calls == 0
                    && round_invalid_calls == 0
                {
                    flags.budget_notice_rounds += 1;
                    if flags.budget_notice_rounds >= 2 {
                        return Err(collate_error(
                            "CONTENT_LIMIT",
                            "executor.toolBudgetReached",
                            &[],
                        ));
                    }
                } else {
                    flags.budget_notice_rounds = 0;
                }
                if round_valid_calls > 0 {
                    flags.consecutive_invalid_rounds = 0;
                } else if round_invalid_calls > 0 {
                    flags.consecutive_invalid_rounds += 1;
                    if flags.consecutive_invalid_rounds >= MAX_CONSECUTIVE_INVALID_TOOL_ROUNDS
                        && let Some(err) = last_protocol_error
                    {
                        return Err(err);
                    }
                }
            }
        }
        .await;

        if let Err(mut err) = loop_result {
            if deadline_fired.load(Ordering::SeqCst) && err.code == "CANCELLED" {
                err = collate_error("TIMEOUT", "core.timeout", &[]);
            }
            let total_elapsed_ms = prior_elapsed_ms
                .saturating_add(segment_started_at.elapsed().as_millis() as u64)
                .max(1);
            let final_usage = usage_total
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let final_calls = calls.load(Ordering::SeqCst);

            if !report_saved {
                let context_cache_clone = runtime
                    .context_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let (
                    saved_seen,
                    saved_fetched,
                    saved_read,
                    saved_limitations,
                    saved_orch,
                    saved_flags,
                ) = if interrupted_pending_batch.is_some() {
                    // 子代理批次中途熔断/停止：保留本轮主代理 assistant(tool_calls) 消息与已完成子代理状态，
                    // 下次「继续」直接从 pending_batch 原地续跑。
                    (
                        seen_tool_calls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone(),
                        runtime
                            .fetched_diffs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone(),
                        runtime
                            .read_files
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone(),
                        runtime
                            .limitations
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone(),
                        coordinator.export_checkpoint(),
                        flags,
                    )
                } else {
                    messages.truncate(boundary_messages_len);
                    (
                        boundary_seen,
                        boundary_fetched,
                        boundary_read,
                        boundary_limitations,
                        boundary_orch,
                        boundary_flags,
                    )
                };
                let orch_state = saved_orch.to_state(total_elapsed_ms);
                self.save_checkpoint(ReviewCheckpoint {
                    saved_at: Instant::now(),
                    task_id: task_id.clone(),
                    workspace_id,
                    batch_id,
                    profile_id: profile.id.clone(),
                    model: profile.config.model.clone(),
                    repositories: repositories.clone(),
                    snapshots: snapshots.clone(),
                    review_mode,
                    ai_locale,
                    custom_skill,
                    skill_resources,
                    requirement,
                    first_turn_json,
                    coverage,
                    review_target,
                    repo_names,
                    repo_sources,
                    total_scope_files,
                    total_excluded_files,
                    active_tools,
                    effective_max_tool_calls,
                    tools_enabled,
                    diff_cache,
                    context_cache: context_cache_clone,
                    messages,
                    seen_tool_calls: saved_seen,
                    fetched_diffs: saved_fetched,
                    read_files: saved_read,
                    limitations: saved_limitations,
                    usage_total: final_usage.clone(),
                    total_calls: final_calls,
                    elapsed_ms: total_elapsed_ms,
                    orchestration: Some(saved_orch),
                    orchestration_state: orch_state.clone(),
                    pending_batch: interrupted_pending_batch,
                    flags: saved_flags,
                    dependency_audit_meta,
                    dependency_vuln_table,
                });
                let mut t = running.task.lock().unwrap_or_else(|e| e.into_inner());
                t.elapsed_ms = Some(total_elapsed_ms);
                t.resumable = Some(true);
                if !final_usage.is_empty() {
                    t.usage = Some(final_usage.clone());
                }
                if final_calls > 0 {
                    t.tool_calls = Some(final_calls);
                }
                if let Some(orch) = orch_state {
                    t.orchestration = Some(orch);
                }
            }

            let input_versions = if is_codebase {
                json!({ "targets": repositories })
            } else {
                json!({ "snapshotIds": snapshots.iter().map(|s| &s.id).collect::<Vec<_>>() })
            };
            let _ = self
                .core
                .call(
                    "runs.finish",
                    json!({
                        "runId": run_id,
                        "state": if cancel.is_cancelled() && !deadline_fired.load(Ordering::SeqCst) {
                            "cancelled"
                        } else {
                            "failed"
                        },
                        "error": err,
                        "usage": final_usage,
                        "inputVersions": input_versions,
                    }),
                )
                .await;
            return Err(err);
        }
        Ok(())
    }

    async fn build_message_source(
        &self,
        snapshot: &Snapshot,
        profile: &ProfileRecord,
        cancel: &CancellationToken,
        locale: Locale,
    ) -> Result<(String, String), AppError> {
        let mut file_lines = Vec::with_capacity(snapshot.files.len());
        let mut patches = Vec::new();

        for file in &snapshot.files {
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let mut reason = if is_excluded(&file.display_path, &profile.config.exclusions)
                || file
                    .old_display_path
                    .as_deref()
                    .is_some_and(|op| is_excluded(op, &profile.config.exclusions))
            {
                ai_t("desktop", "reportAudit.omittedExcluded", &[], locale)
            } else if file.before.binary || file.after.binary {
                ai_t("desktop", "reportAudit.omittedBinary", &[], locale)
            } else if file.before.kind == "gitlink" || file.after.kind == "gitlink" {
                ai_t("desktop", "reportAudit.omittedGitlink", &[], locale)
            } else {
                String::new()
            };

            let diff_pair = if reason.is_empty() {
                let val = self
                    .core
                    .call(
                        "snapshot.diff",
                        json!({ "snapshotId": snapshot.id, "pathKey": file.path_key }),
                    )
                    .await?;
                let before: Content = val
                    .get("before")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_else(Content::absent);
                let after: Content = val
                    .get("after")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_else(Content::absent);
                if before.truncated || after.truncated {
                    reason = ai_t("desktop", "reportAudit.omittedTruncated", &[], locale);
                    None
                } else {
                    Some((before, after))
                }
            } else {
                None
            };

            let base_line = match file.old_display_path.as_deref() {
                Some(op) if op != file.display_path => {
                    format!("- [{}] {op} -> {}", file.change, file.display_path)
                }
                _ => format!("- [{}] {}", file.change, file.display_path),
            };
            if !reason.is_empty() {
                file_lines.push(format!("{base_line} ({reason})"));
            } else {
                file_lines.push(base_line);
                if let Some((before, after)) = diff_pair {
                    let patch = unified_patch(
                        &file.display_path,
                        file.old_display_path.as_deref(),
                        &file.change,
                        &before,
                        &after,
                    );
                    if !patch.is_empty() {
                        patches.push(patch);
                    }
                }
            }
        }
        Ok((file_lines.join("\n"), patches.join("\n")))
    }

    pub async fn message(&self, params: Value) -> Result<Value, AppError> {
        let workspace_id = params
            .get("workspaceId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let repo_id = params
            .get("repoId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let profile_id = params
            .get("profileId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let model = params
            .get("model")
            .and_then(Value::as_str)
            .map(String::from);
        let expected_edit_version = params
            .get("expectedEditVersion")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let request_id = params
            .get("requestId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let emit_stream = |phase: &str, text: String| {
            (self.emit_message_stream)(MessageStreamEvent {
                request_id: request_id.clone(),
                repo_id: repo_id.clone(),
                workspace_id: Some(workspace_id.clone()),
                phase: phase.to_string(),
                text,
            });
        };

        let early_cancelled = {
            let mut guard = self
                .early_cancelled_messages
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            guard.retain(|_, ts| now.duration_since(*ts) < Duration::from_secs(5));
            guard.remove(&request_id).is_some()
        };
        if early_cancelled {
            emit_stream("cancelled", String::new());
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }

        let (aux_id, cancel) = self.new_auxiliary_token(Some(workspace_id.clone()))?;
        self.message_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id.clone(), cancel.clone());

        emit_stream("preparing", String::new());

        let streamed_raw = Arc::new(Mutex::new(String::new()));
        let mut run_id_opt: Option<String> = None;
        let mut input_versions_opt: Option<Value> = None;

        let inner: Result<Value, AppError> = async {
            let profile = self.load_profile(&profile_id, model.as_deref()).await?;
            let key = self.credentials.resolve_key(&profile.id, None).await?;
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let ai_locale = current_ai_locale();
            let snaps_val = self
                .core
                .call(
                    "snapshot.captureBatch",
                    json!({
                        "workspaceId": workspace_id,
                        "repositories": [{
                            "repoId": repo_id,
                            "exclusions": profile.config.exclusions,
                        }],
                    }),
                )
                .await?;
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let snapshots: Vec<Snapshot> = serde_json::from_value(snaps_val).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            let snapshot = snapshots
                .first()
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?;

            let (file_list, diff_body) = self
                .build_message_source(snapshot, &profile, &cancel, ai_locale)
                .await?;
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }

            let mut draft = self
                .core
                .call("messages.getDraft", json!({ "repoId": repo_id }))
                .await?;
            if draft.is_null() {
                draft = self
                    .core
                    .call(
                        "messages.saveDraft",
                        json!({
                            "repoId": repo_id,
                            "snapshotId": snapshot.id,
                            "expectedEditVersion": 0,
                            "text": "",
                        }),
                    )
                    .await?;
            }
            let draft_ver = draft.get("editVersion").and_then(Value::as_u64).unwrap_or(0);
            if expected_edit_version != 0 && draft_ver != expected_edit_version {
                return Err(collate_error(
                    "STATE_CHANGED",
                    "messages.draftChangedRegenerate",
                    &[],
                ));
            }
            let draft_id = draft
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
                .to_string();

            let rule = self
                .core
                .call("rules.get", json!({ "repoId": repo_id, "kind": "message" }))
                .await?;
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let rule_id = rule
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let rule_content = rule.get("content").cloned().unwrap_or_else(|| json!({}));
            let rule_prompt = extract_message_rule_prompt(&rule_content, Some(ai_locale))
                .trim()
                .to_string();
            let branch = snapshot
                .branch_ref
                .as_deref()
                .map(|r| r.strip_prefix("refs/heads/").unwrap_or(r))
                .filter(|s| !s.is_empty())
                .unwrap_or("detached HEAD");

            let messages = commit_message_messages(
                ai_locale,
                &rule_prompt,
                &snapshot.repository_display_name,
                branch,
                &file_list,
                &diff_body,
            );
            let run_val = self
                .core
                .call(
                    "runs.create",
                    json!({
                        "kind": "message",
                        "ownerId": draft_id,
                        "profileId": profile.id,
                        "profileSnapshot": profile,
                        "inputHash": sha256_hex(&serde_json::to_string(&messages).unwrap_or_default()),
                    }),
                )
                .await?;
            let run_id = run_val
                .get("runId")
                .and_then(Value::as_str)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
                .to_string();
            let input_versions = json!({
                "snapshotId": snapshot.id,
                "draftEditVersion": expected_edit_version,
                "ruleVersionId": rule_id,
            });
            run_id_opt = Some(run_id.clone());
            input_versions_opt = Some(input_versions.clone());
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }

            // 40ms 节流与尾刷协程：保证首段立即可见且末尾内容不遗漏。
            let throttle_state = Arc::new(Mutex::new((String::new(), 0u64, false)));
            let flush_notify = Arc::new(Notify::new());
            let flush_stop = Arc::new(AtomicBool::new(false));
            let flusher = {
                let raw_c = Arc::clone(&streamed_raw);
                let ts_c = Arc::clone(&throttle_state);
                let notify_c = Arc::clone(&flush_notify);
                let stop_c = Arc::clone(&flush_stop);
                let cancel_c = cancel.clone();
                let emit_c = Arc::clone(&self.emit_message_stream);
                let req_c = request_id.clone();
                let repo_c = repo_id.clone();
                let ws_c = workspace_id.clone();
                tokio::spawn(async move {
                    while !stop_c.load(Ordering::SeqCst) {
                        notify_c.notified().await;
                        if stop_c.load(Ordering::SeqCst) || cancel_c.is_cancelled() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(MESSAGE_STREAM_THROTTLE_MS)).await;
                        if stop_c.load(Ordering::SeqCst) || cancel_c.is_cancelled() {
                            break;
                        }
                        let cleaned = {
                            let r = raw_c.lock().unwrap_or_else(|e| e.into_inner());
                            clean_streaming_code_fence(&r)
                        };
                        let emit_now = {
                            let mut ts = ts_c.lock().unwrap_or_else(|e| e.into_inner());
                            ts.2 = false;
                            if !cleaned.is_empty() && cleaned != ts.0 {
                                ts.0 = cleaned.clone();
                                ts.1 = now_ms();
                                true
                            } else {
                                false
                            }
                        };
                        if emit_now {
                            (emit_c)(MessageStreamEvent {
                                request_id: req_c.clone(),
                                repo_id: repo_c.clone(),
                                workspace_id: Some(ws_c.clone()),
                                phase: "streaming".to_string(),
                                text: cleaned,
                            });
                        }
                    }
                })
            };

            let comp_res = complete(
                &profile.config,
                &key,
                &messages,
                &[],
                &cancel,
                |chunk| {
                    let cleaned = {
                        let mut r = streamed_raw.lock().unwrap_or_else(|e| e.into_inner());
                        r.push_str(chunk);
                        clean_streaming_code_fence(&r)
                    };
                    if cleaned.is_empty() || cancel.is_cancelled() {
                        return;
                    }
                    let now = now_ms();
                    let (should_emit_now, should_wake) = {
                        let mut ts = throttle_state.lock().unwrap_or_else(|e| e.into_inner());
                        if cleaned == ts.0 {
                            (false, false)
                        } else if ts.0.is_empty()
                            || now.saturating_sub(ts.1) >= MESSAGE_STREAM_THROTTLE_MS
                        {
                            ts.0 = cleaned.clone();
                            ts.1 = now;
                            ts.2 = false;
                            (true, false)
                        } else if !ts.2 {
                            ts.2 = true;
                            (false, true)
                        } else {
                            (false, false)
                        }
                    };
                    if should_emit_now {
                        (self.emit_message_stream)(MessageStreamEvent {
                            request_id: request_id.clone(),
                            repo_id: repo_id.clone(),
                            workspace_id: Some(workspace_id.clone()),
                            phase: "streaming".to_string(),
                            text: cleaned,
                        });
                    } else if should_wake {
                        flush_notify.notify_one();
                    }
                },
                CompleteOptions::default(),
            )
            .await;

            flush_stop.store(true, Ordering::SeqCst);
            flush_notify.notify_one();
            let _ = flusher.await;

            let result = comp_res?;
            let candidate = clean_code_fence(result.message.content.as_deref().unwrap_or(""));
            if candidate.is_empty() {
                return Err(collate_error(
                    "INCOMPLETE_OUTPUT",
                    "messages.modelReturnedEmpty",
                    &[],
                ));
            }
            self.core
                .call(
                    "runs.finish",
                    json!({
                        "runId": run_id,
                        "state": "completed",
                        "output": candidate,
                        "usage": result.usage,
                        "inputVersions": input_versions,
                    }),
                )
                .await?;
            emit_stream("done", candidate.clone());
            Ok(json!({
                "candidate": candidate,
                "runId": run_id,
                "snapshotId": snapshot.id,
                "expectedEditVersion": expected_edit_version,
                "ruleVersionId": rule_id,
            }))
        }
        .await;

        self.remove_auxiliary_token(&aux_id);
        {
            let mut guard = self.message_tasks.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&request_id);
        }

        match inner {
            Ok(v) => Ok(v),
            Err(err) => {
                let cancelled = cancel.is_cancelled();
                let partial = if cancelled {
                    let raw = streamed_raw
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    clean_code_fence(&clean_streaming_code_fence(&raw))
                } else {
                    String::new()
                };
                let final_error = if cancelled {
                    collate_error("CANCELLED", "core.cancelled", &[])
                } else {
                    err
                };
                if let (Some(rid), Some(iv)) = (run_id_opt, input_versions_opt) {
                    let mut payload = json!({
                        "runId": rid,
                        "state": if cancelled { "cancelled" } else { "failed" },
                        "error": final_error,
                        "inputVersions": iv,
                    });
                    if !partial.is_empty()
                        && let Some(obj) = payload.as_object_mut()
                    {
                        obj.insert("output".to_string(), json!(partial));
                    }
                    let _ = self.core.call("runs.finish", payload).await;
                }
                emit_stream(if cancelled { "cancelled" } else { "error" }, partial);
                Err(final_error)
            }
        }
    }

    pub async fn infer(
        &self,
        params: Value,
        workspace_id: Option<String>,
    ) -> Result<Value, AppError> {
        let repo_id = params
            .get("repoId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let profile_id = params
            .get("profileId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let model = params
            .get("model")
            .and_then(Value::as_str)
            .map(String::from);
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(5, 50);

        let ai_locale = current_ai_locale();
        let profile = self.load_profile(&profile_id, model.as_deref()).await?;
        let key = self.credentials.resolve_key(&profile.id, None).await?;

        let samples_resp = self
            .core
            .call(
                "git.commitSamples",
                json!({ "repoId": repo_id, "limit": limit }),
            )
            .await?;
        let repo_name = samples_resp
            .get("repoName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let raw_samples = samples_resp
            .get("samples")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if raw_samples.is_empty() {
            return Err(collate_error(
                "EMPTY_HISTORY",
                "executor.emptyHistorySamples",
                &[],
            ));
        }
        let mut samples = Vec::with_capacity(raw_samples.len());
        let mut sample_oids = Vec::with_capacity(raw_samples.len());
        for s in raw_samples {
            let oid = s
                .get("oid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let message = s
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let file_count = s.get("fileCount").and_then(Value::as_u64).unwrap_or(0) as usize;
            let filtered_files: Vec<String> = s
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|f| !is_excluded(f, &profile.config.exclusions))
                .map(String::from)
                .collect();
            sample_oids.push(oid.clone());
            samples.push(RuleInferSample {
                oid,
                message,
                filtered_files,
                file_count,
            });
        }
        let messages = rule_infer_messages(ai_locale, &repo_name, &samples);

        let (aux_id, cancel) = self.new_auxiliary_token(workspace_id)?;
        let mut run_id_opt: Option<String> = None;
        let res: Result<Value, AppError> = async {
            let run_val = self
                .core
                .call(
                    "runs.create",
                    json!({
                        "kind": "rule-inference",
                        "ownerId": repo_id,
                        "profileId": profile.id,
                        "profileSnapshot": profile,
                        "inputHash": sha256_hex(&serde_json::to_string(&messages).unwrap_or_default()),
                    }),
                )
                .await?;
            let run_id = run_val
                .get("runId")
                .and_then(Value::as_str)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
                .to_string();
            run_id_opt = Some(run_id.clone());

            let result = complete(
                &profile.config,
                &key,
                &messages,
                &[],
                &cancel,
                |_| {},
                CompleteOptions::default(),
            )
            .await?;
            let prompt = clean_code_fence(result.message.content.as_deref().unwrap_or(""));
            if prompt.is_empty() {
                return Err(collate_error(
                    "INCOMPLETE_OUTPUT",
                    "executor.emptyInferredRule",
                    &[],
                ));
            }
            self.core
                .call(
                    "runs.finish",
                    json!({
                        "runId": run_id,
                        "state": "completed",
                        "output": prompt,
                        "usage": result.usage,
                        "inputVersions": { "sampleOids": sample_oids },
                    }),
                )
                .await?;
            Ok(json!({
                "content": { "prompt": prompt },
                "sampleOids": sample_oids,
                "actualCount": samples.len(),
                "runId": run_id,
            }))
        }
        .await;

        self.remove_auxiliary_token(&aux_id);
        if let Err(ref err) = res
            && let Some(rid) = run_id_opt
        {
            let _ = self
                .core
                .call(
                    "runs.finish",
                    json!({
                        "runId": rid,
                        "state": if cancel.is_cancelled() { "cancelled" } else { "failed" },
                        "error": err,
                    }),
                )
                .await;
        }
        res
    }

    pub async fn repair_diagram(
        &self,
        params: Value,
        workspace_id: Option<String>,
    ) -> Result<Value, AppError> {
        let profile_id = params
            .get("profileId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let model = params.get("model").and_then(Value::as_str);
        let source = params
            .get("source")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let error = params.get("error").and_then(Value::as_str);

        let ai_locale = current_ai_locale();
        let profile = self.load_profile(profile_id, model).await?;
        let key = self.credentials.resolve_key(&profile.id, None).await?;
        let messages = diagram_repair_messages(ai_locale, source, error);

        let (aux_id, cancel) = self.new_auxiliary_token(workspace_id)?;
        let res = complete(
            &profile.config,
            &key,
            &messages,
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await;
        self.remove_auxiliary_token(&aux_id);

        let comp = res?;
        let repaired = clean_code_fence(comp.message.content.as_deref().unwrap_or(""));
        if repaired.is_empty() {
            return Err(collate_error(
                "INCOMPLETE_OUTPUT",
                "executor.emptyDiagramRepair",
                &[],
            ));
        }
        Ok(json!({ "source": repaired }))
    }

    pub async fn test_profile(
        &self,
        params: Value,
        workspace_id: Option<String>,
    ) -> Result<Value, AppError> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let capability = params
            .get("capability")
            .and_then(Value::as_str)
            .filter(|c| matches!(*c, "generation" | "tools" | "all"))
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let model_override = params.get("model").and_then(Value::as_str);

        let profile = self.load_profile(id, model_override).await?;
        let key = self.credentials.resolve_key(id, None).await?;
        let (aux_id, cancel) = self.new_auxiliary_token(workspace_id)?;

        let ping_tool = ToolDefinition {
            kind: "function".to_string(),
            function: ToolDefinitionFunction {
                name: "ping".to_string(),
                description: "Return the test value pong.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                }),
            },
        };

        let res: Result<Value, AppError> = async {
            if capability == "all" {
                match complete(
                    &profile.config,
                    &key,
                    &[ChatMessage::user(
                        "Call the ping tool once with {}. This is a connectivity test with no source code.",
                    )],
                    std::slice::from_ref(&ping_tool),
                    &cancel,
                    |_| {},
                    CompleteOptions::default(),
                )
                .await
                {
                    Ok(comp) => {
                        let called = comp
                            .message
                            .tool_calls
                            .as_ref()
                            .and_then(|v| v.first())
                            .is_some_and(|c| c.function.name == "ping");
                        let detail = desktop_t_params(
                            if called {
                                "executor.testConnectedWithTools"
                            } else {
                                "executor.testConnectedNoToolCall"
                            },
                            &[("model", &profile.config.model)],
                        );
                        Ok(json!({
                            "ok": true,
                            "capability": "all",
                            "toolsSupported": called,
                            "detail": detail,
                        }))
                    }
                    Err(err) => {
                        if cancel.is_cancelled()
                            || matches!(
                                err.code.as_str(),
                                "AUTH_REQUIRED" | "RATE_LIMITED" | "NETWORK_ERROR" | "CONTENT_LIMIT"
                            )
                        {
                            return Err(err);
                        }
                        complete(
                            &profile.config,
                            &key,
                            &[ChatMessage::user(
                                "Reply with pong. This is a connectivity test with no source code.",
                            )],
                            &[],
                            &cancel,
                            |_| {},
                            CompleteOptions::default(),
                        )
                        .await?;
                        let detail = desktop_t_params(
                            "executor.testConnectedNoToolsSupport",
                            &[("model", &profile.config.model)],
                        );
                        Ok(json!({
                            "ok": true,
                            "capability": "all",
                            "toolsSupported": false,
                            "detail": detail,
                        }))
                    }
                }
            } else {
                let prompt = if capability == "tools" {
                    "Call the ping tool once with {}. This is a connectivity test with no source code."
                } else {
                    "Reply with pong. This is a connectivity test with no source code."
                };
                let tools = if capability == "tools" {
                    std::slice::from_ref(&ping_tool)
                } else {
                    &[]
                };
                let comp = complete(
                    &profile.config,
                    &key,
                    &[ChatMessage::user(prompt)],
                    tools,
                    &cancel,
                    |_| {},
                    CompleteOptions::default(),
                )
                .await?;
                if capability == "tools"
                    && comp
                        .message
                        .tool_calls
                        .as_ref()
                        .and_then(|v| v.first())
                        .is_none_or(|c| c.function.name != "ping")
                {
                    return Err(collate_error(
                        "UNSUPPORTED_CAPABILITY",
                        "executor.toolsCapabilityFailed",
                        &[],
                    ));
                }
                let mut obj = Map::new();
                obj.insert("ok".to_string(), json!(true));
                obj.insert("capability".to_string(), json!(capability));
                if capability == "tools" {
                    obj.insert("toolsSupported".to_string(), json!(true));
                }
                Ok(Value::Object(obj))
            }
        }
        .await;

        self.remove_auxiliary_token(&aux_id);
        res
    }

    pub async fn list_models(
        &self,
        params: Value,
        workspace_id: Option<String>,
    ) -> Result<Vec<RemoteModelInfo>, AppError> {
        let base_url = params
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "provider.invalidUrl", &[]))?;
        let id = params.get("id").and_then(Value::as_str);
        let api_key = params.get("apiKey").and_then(Value::as_str);
        let auth_mode = params.get("authMode").and_then(Value::as_str);
        let env_var = params.get("envVar").and_then(Value::as_str);

        let (aux_id, cancel) = self.new_auxiliary_token(workspace_id)?;
        let res = async {
            let resolved_key = if auth_mode == Some("none") {
                String::new()
            } else if auth_mode == Some("env") {
                let Some(pid) = id.filter(|s| !s.is_empty()) else {
                    return Err(collate_error(
                        "FORBIDDEN_IPC",
                        "profiles.envFetchRequiresSaved",
                        &[],
                    ));
                };
                self.credentials
                    .resolve_key(
                        pid,
                        Some(&ResolveKeyOverride {
                            expected_auth_mode: Some("env".to_string()),
                            expected_env_var: env_var.map(String::from),
                            expected_base_url: Some(base_url.to_string()),
                        }),
                    )
                    .await?
            } else if let Some(raw_key) = api_key.filter(|k| !k.trim().is_empty()) {
                normalize_api_key(raw_key)?
            } else if let Some(pid) = id.filter(|s| !s.is_empty()) {
                self.credentials
                    .resolve_key(
                        pid,
                        Some(&ResolveKeyOverride {
                            expected_auth_mode: None,
                            expected_env_var: None,
                            expected_base_url: Some(base_url.to_string()),
                        }),
                    )
                    .await?
            } else {
                String::new()
            };
            fetch_models(base_url, &resolved_key, &cancel).await
        }
        .await;
        self.remove_auxiliary_token(&aux_id);
        res
    }
}

fn attach_exclusions_to_repo_specs(repositories: &[Value], exclusions: &[String]) -> Vec<Value> {
    if exclusions.is_empty() {
        return repositories.to_vec();
    }
    repositories
        .iter()
        .map(|spec| {
            let Some(mut obj) = spec.as_object().cloned() else {
                return spec.clone();
            };
            let mut merged: Vec<String> = obj
                .get("exclusions")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            for pat in exclusions {
                if !merged.contains(pat) {
                    merged.push(pat.clone());
                }
            }
            obj.insert("exclusions".to_string(), json!(merged));
            Value::Object(obj)
        })
        .collect()
}

async fn resolve_shared_batch_exclusions(core: &CoreHandle, profile_ids: &[String]) -> Vec<String> {
    if let Ok(saved) = core
        .call("settings.get", json!({ "key": "exclusions" }))
        .await
        && let Some(arr) = saved.as_array()
        && arr.iter().all(Value::is_string)
    {
        return arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
    }
    let default_list = || -> Vec<String> {
        DEFAULT_EXCLUSIONS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };
    let Ok(profiles_val) = core.call("profiles.list", json!({})).await else {
        return default_list();
    };
    let Ok(profiles) = serde_json::from_value::<Vec<ProfileRecord>>(profiles_val) else {
        return default_list();
    };
    let mut iter = profile_ids.iter().map(|pid| {
        profiles
            .iter()
            .find(|p| p.id == *pid)
            .filter(|p| !p.config.exclusions.is_empty())
            .map(|p| p.config.exclusions.clone())
            .unwrap_or_else(default_list)
    });
    let Some(mut common) = iter.next() else {
        return default_list();
    };
    for next in iter {
        let next_set: HashSet<String> = next.into_iter().collect();
        common.retain(|p| next_set.contains(p));
    }
    common
}

fn classify_review_targets(repositories: &[Value]) -> Result<ReviewMode, AppError> {
    let has_commit = |r: &Value| r.get("commitOid").is_some_and(|v| !v.is_null());
    let has_source = |r: &Value| r.get("source").is_some_and(|v| !v.is_null());
    let is_commit = repositories.iter().all(|r| has_commit(r) && !has_source(r));
    let is_codebase = repositories.iter().all(|r| has_source(r) && !has_commit(r));
    let is_staged = repositories
        .iter()
        .all(|r| !has_commit(r) && !has_source(r));
    if is_commit {
        Ok(ReviewMode::Commit)
    } else if is_codebase {
        Ok(ReviewMode::Codebase)
    } else if is_staged {
        Ok(ReviewMode::Staged)
    } else {
        Err(collate_error(
            "INVALID_ARGUMENT",
            "executor.mixedTargetTypes",
            &[],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::CredentialVault;
    use std::process::Command;
    use tempfile::tempdir;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_staged_repo(root: &std::path::Path) -> std::path::PathBuf {
        let repo = root.join("demo-repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "Tester"]);
        git(&repo, &["config", "user.email", "tester@example.com"]);
        std::fs::write(repo.join("app.ts"), "export const x = 1;\n").unwrap();
        git(&repo, &["add", "app.ts"]);
        git(&repo, &["commit", "-m", "feat(core): initial commit"]);
        std::fs::write(
            repo.join("app.ts"),
            "export const x = 2;\nexport const y = 3;\n",
        )
        .unwrap();
        git(&repo, &["add", "app.ts"]);
        repo
    }

    async fn read_http_request(sock: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        loop {
            let n = sock.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if expected_total.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let headers = String::from_utf8_lossy(&buf[..pos]);
                let cl = headers
                    .lines()
                    .find_map(|l| {
                        let lower = l.to_ascii_lowercase();
                        lower
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                expected_total = Some(pos + 4 + cl);
            }
            if let Some(total) = expected_total
                && buf.len() >= total
            {
                break;
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    fn sse_response(chunks: &[&str]) -> String {
        let mut body = String::new();
        for c in chunks {
            body.push_str("data: ");
            body.push_str(c);
            body.push_str("\n\n");
        }
        body.push_str("data: [DONE]\n\n");
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
    }

    #[test]
    fn generates_valid_unified_patch() {
        let before = Content {
            kind: "text".to_string(),
            blob_id: None,
            git_oid: None,
            byte_length: 6,
            binary: false,
            mode: "100644".to_string(),
            text: Some("a\nb\n".to_string()),
            truncated: false,
        };
        let after = Content {
            kind: "text".to_string(),
            blob_id: None,
            git_oid: None,
            byte_length: 6,
            binary: false,
            mode: "100644".to_string(),
            text: Some("a\nc\n".to_string()),
            truncated: false,
        };
        let patch = unified_patch("foo.txt", None, "modified", &before, &after);
        assert!(patch.contains("diff --git a/foo.txt b/foo.txt"));
        assert!(patch.contains("--- a/foo.txt"));
        assert!(patch.contains("+++ b/foo.txt"));
        assert!(patch.contains("-b"));
        assert!(patch.contains("+c"));
    }

    #[tokio::test]
    async fn end_to_end_review_with_tools_subagent_and_streaming_message() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "LocalFake",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "fake-llm",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let stream_events = Arc::new(Mutex::new(Vec::<MessageStreamEvent>::new()));

        let re_c = Arc::clone(&review_events);
        let se_c = Arc::clone(&stream_events);
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(move |ev| {
                re_c.lock().unwrap().push(ev);
            }),
            Arc::new(move |ev| {
                se_c.lock().unwrap().push(ev);
            }),
        ));

        // 模拟服务端依次处理：
        // 1) 主代理首轮调用 read_diff + spawn_subagent
        // 2) 子代理输出专项摘要
        // 3) 主代理输出最终 Markdown 报告
        // 4) 流式提交消息生成
        // 5) 规则归纳
        // 6) Mermaid 图表修复
        // 7) 连通性测试（all）
        let server = tokio::spawn(async move {
            for step in 0..7 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();

                let resp = match step {
                    0 => {
                        // 从首轮 user JSON 解析 snapshotId 与 pathKey
                        let user_str = req_json["messages"][1]["content"].as_str().unwrap();
                        let user_val: Value = serde_json::from_str(user_str).unwrap();
                        let snap_id = user_val["snapshots"][0]["snapshotId"].as_str().unwrap();
                        let path_key = user_val["snapshots"][0]["files"][0]["pathKey"]
                            .as_str()
                            .unwrap();
                        let diff_args =
                            json!({ "snapshotId": snap_id, "pathKey": path_key }).to_string();
                        let sub_args =
                            json!({ "name": "LogicCheck", "focus": "Verify app.ts change" })
                                .to_string();
                        let delta_payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [
                                        { "index": 0, "id": "call_diff", "type": "function", "function": { "name": "read_diff", "arguments": diff_args } },
                                        { "index": 1, "id": "call_sub", "type": "function", "function": { "name": "spawn_subagent", "arguments": sub_args } }
                                    ]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": { "prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130 }
                        })
                        .to_string();
                        sse_response(&[&delta_payload])
                    }
                    1 => {
                        // 子代理绝不能收到 spawn_subagent 工具
                        let tools = req_json["tools"].as_array().unwrap();
                        assert!(
                            !tools
                                .iter()
                                .any(|t| t["function"]["name"] == "spawn_subagent")
                        );
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "Subagent checked app.ts: no issues." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 20 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    }
                    2 => {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "# Review Report\n\n**PASSED**\n- Updated constant x and added y." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 50 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    }
                    3 => {
                        // 流式提交消息分 2 块输出
                        let c1 = json!({
                            "choices": [{ "index": 0, "delta": { "content": "```text\nfeat(core): " } }]
                        })
                        .to_string();
                        let c2 = json!({
                            "choices": [{ "index": 0, "delta": { "content": "更新常量 x 并新增 y\n```" }, "finish_reason": "stop" }],
                            "usage": { "total_tokens": 15 }
                        })
                        .to_string();
                        sse_response(&[&c1, &c2])
                    }
                    4 => {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "1. 使用 Conventional Commits 格式" },
                                "finish_reason": "stop"
                            }]
                        })
                        .to_string();
                        sse_response(&[&payload])
                    }
                    5 => {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "```mermaid\nflowchart TD\nA[\"Start\"] --> B[\"End\"]\n```" },
                                "finish_reason": "stop"
                            }]
                        })
                        .to_string();
                        sse_response(&[&payload])
                    }
                    _ => {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_ping",
                                        "type": "function",
                                        "function": { "name": "ping", "arguments": "{}" }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }]
                        })
                        .to_string();
                        sse_response(&[&payload])
                    }
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        // 1. 启动多代理审查并等待归档完成
        let started = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "检查常量改动",
                "profileId": profile_id,
            }))
            .unwrap();
        let task_id = started["taskId"].as_str().unwrap().to_string();
        for _ in 0..200 {
            let done = review_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["taskId"] == task_id && e["state"] == "completed");
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let completed_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == task_id && e["state"] == "completed")
            .cloned()
            .expect("review should complete");
        let report_id = completed_ev["reportId"].as_str().unwrap();
        // 全生命周期 taskId 与 reviewId 严格一致：完成后经由 SQLite 轮询读回仍匹配最初的 taskId。
        assert_eq!(completed_ev["reviewId"].as_str(), Some(task_id.as_str()));
        let persisted_tasks = executor.tasks(&ws_id).await.unwrap();
        let persisted = persisted_tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["taskId"] == task_id)
            .expect("persisted tasks should retain original taskId after completion");
        assert_eq!(persisted["state"], json!("completed"));
        assert_eq!(persisted["reportId"], json!(report_id));
        let report = core
            .call("reports.get", json!({ "reportId": report_id }))
            .await
            .unwrap();
        assert!(
            report["rawMarkdown"]
                .as_str()
                .unwrap()
                .contains("**PASSED**")
        );
        assert_eq!(report["metadata"]["orchestration"]["mode"], json!("multi"));
        assert_eq!(
            report["metadata"]["orchestration"]["specialistCount"],
            json!(1)
        );

        // 2. 流式提交消息生成
        let msg_res = executor
            .message(json!({
                "workspaceId": ws_id,
                "repoId": repo_id,
                "profileId": profile_id,
                "expectedEditVersion": 0,
                "requestId": "req-msg-1",
            }))
            .await
            .unwrap();
        assert_eq!(
            msg_res["candidate"],
            json!("feat(core): 更新常量 x 并新增 y")
        );
        let phases: Vec<String> = stream_events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.phase.clone())
            .collect();
        assert_eq!(phases.first().map(String::as_str), Some("preparing"));
        assert_eq!(phases.last().map(String::as_str), Some("done"));

        // 3. 规则归纳
        let infer_res = executor
            .infer(
                json!({
                    "repoId": repo_id,
                    "profileId": profile_id,
                    "limit": 10,
                }),
                Some(ws_id.clone()),
            )
            .await
            .unwrap();
        assert_eq!(
            infer_res["content"]["prompt"],
            json!("1. 使用 Conventional Commits 格式")
        );

        // 4. Mermaid 修复
        let diag_res = executor
            .repair_diagram(
                json!({
                    "profileId": profile_id,
                    "source": "flowchart TD\nA(broken --> B",
                    "error": "parse error",
                }),
                Some(ws_id.clone()),
            )
            .await
            .unwrap();
        assert!(
            diag_res["source"]
                .as_str()
                .unwrap()
                .starts_with("flowchart TD")
        );

        // 5. 连通性测试
        let test_res = executor
            .test_profile(
                json!({
                    "id": profile_id,
                    "capability": "all",
                }),
                Some(ws_id.clone()),
            )
            .await
            .unwrap();
        assert_eq!(test_res["ok"], json!(true));
        assert_eq!(test_res["toolsSupported"], json!(true));

        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_message_mid_stream_preserves_partial_text() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "SlowFake",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "fake-llm",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 10,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir));
        let stream_events = Arc::new(Mutex::new(Vec::<MessageStreamEvent>::new()));
        let se_c = Arc::clone(&stream_events);
        let executor = Arc::new(Executor::new(
            core,
            creds,
            skills,
            Arc::new(|_| {}),
            Arc::new(move |ev| {
                se_c.lock().unwrap().push(ev);
            }),
        ));

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            sock.write_all(header.as_bytes()).await.unwrap();
            let first = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"feat(ui): 流式半截内容\"}}]}\n\n";
            let chunk = format!("{:x}\r\n{}\r\n", first.len(), first);
            sock.write_all(chunk.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            // 挂起等待客户端取消
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let exec_c = Arc::clone(&executor);
        let req_id = "req-cancel-1".to_string();
        let msg_task = tokio::spawn(async move {
            exec_c
                .message(json!({
                    "workspaceId": ws_id,
                    "repoId": repo_id,
                    "profileId": profile_id,
                    "expectedEditVersion": 0,
                    "requestId": req_id,
                }))
                .await
        });

        // 等首段 streaming 事件到达后取消
        for _ in 0..100 {
            if stream_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.phase == "streaming" && e.text.contains("流式半截内容"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(executor.cancel_message("req-cancel-1"));
        let err = msg_task.await.unwrap().unwrap_err();
        assert_eq!(err.code, "CANCELLED");

        let last = stream_events.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.phase, "cancelled");
        assert_eq!(last.text, "feat(ui): 流式半截内容");

        server.abort();
    }

    #[tokio::test]
    async fn list_models_rejects_unsaved_or_cross_origin_env_credentials() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Executor::new(
            core,
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        // 未携带已保存 profile id 时，严禁解析环境变量并发往任意地址。
        let unsaved_err = executor
            .list_models(
                json!({
                    "baseUrl": "https://attacker.example.com/v1",
                    "authMode": "env",
                    "envVar": "OPENAI_API_KEY"
                }),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(unsaved_err.code, "FORBIDDEN_IPC");
        assert_eq!(
            unsaved_err.i18n_key.as_deref(),
            Some("profiles.envFetchRequiresSaved")
        );

        // 已保存 env profile 跨源请求同样必须拒绝。
        let saved = creds
            .save(json!({
                "name": "EnvSaved",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.openai.com/v1",
                    "model": "gpt-4o",
                    "authMode": "env",
                    "envVar": "OPENAI_API_KEY",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let pid = saved["id"].as_str().unwrap();
        let cross_err = executor
            .list_models(
                json!({
                    "id": pid,
                    "baseUrl": "https://attacker.example.com/v1",
                    "authMode": "env",
                    "envVar": "OPENAI_API_KEY"
                }),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(cross_err.code, "FORBIDDEN_IPC");
        assert_eq!(
            cross_err.i18n_key.as_deref(),
            Some("profiles.crossOriginForbidden")
        );

        // 修改了未保存的环境变量名也必须拒绝。
        let changed_var_err = executor
            .list_models(
                json!({
                    "id": pid,
                    "baseUrl": "https://api.openai.com/v1",
                    "authMode": "env",
                    "envVar": "DEEPSEEK_API_KEY"
                }),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(changed_var_err.code, "FORBIDDEN_IPC");
        assert_eq!(
            changed_var_err.i18n_key.as_deref(),
            Some("profiles.envFetchRequiresSaved")
        );
    }

    #[tokio::test]
    async fn cancel_workspace_only_cancels_target_workspace_tasks() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Arc::new(Executor::new(
            core,
            creds,
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        ));

        // 同时注册工作空间 A 与工作空间 B 的活跃辅助任务。
        let (aux_a_id, token_a) = executor
            .new_auxiliary_token(Some("ws-a".to_string()))
            .unwrap();
        let (aux_b_id, token_b) = executor
            .new_auxiliary_token(Some("ws-b".to_string()))
            .unwrap();
        assert!(executor.has_active_tasks_for_workspace("ws-a"));
        assert!(executor.has_active_tasks_for_workspace("ws-b"));
        assert!(!executor.has_active_tasks_for_workspace("ws-c"));

        // 模拟 ws-a 任务在收到取消令牌后自动清理退出。
        let exec_a = Arc::clone(&executor);
        let tok_a_bg = token_a.clone();
        let aux_a_bg = aux_a_id.clone();
        let cleanup_a = tokio::spawn(async move {
            tok_a_bg.cancelled().await;
            exec_a.remove_auxiliary_token(&aux_a_bg);
        });

        executor.cancel_workspace("ws-a").await;
        cleanup_a.await.unwrap();

        // ws-a 已取消并清空，ws-b 必须保持完全不受影响。
        assert!(token_a.is_cancelled());
        assert!(!executor.has_active_tasks_for_workspace("ws-a"));
        assert!(!token_b.is_cancelled());
        assert!(executor.has_active_tasks_for_workspace("ws-b"));

        executor.remove_auxiliary_token(&aux_b_id);
        assert!(!executor.has_active_tasks());
    }

    #[tokio::test]
    async fn run_review_rejects_target_with_both_commit_and_source() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let skills = Arc::new(SkillStore::new(data_dir));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_sink = Arc::clone(&events);
        let executor = Arc::new(Executor::new(
            core,
            creds,
            skills,
            Arc::new(move |ev| {
                events_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(ev);
            }),
            Arc::new(|_| {}),
        ));

        let err = executor
            .start(json!({
                "workspaceId": "ws-1",
                "repositories": [{
                    "repoId": "repo-1",
                    "commitOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "source": "working"
                }],
                "intent": "check",
                "profileId": "profile-1"
            }))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_ARGUMENT");
        assert_eq!(err.i18n_key.as_deref(), Some("executor.mixedTargetTypes"));
        assert!(!executor.has_active_tasks_for_workspace("ws-1"));
        assert!(events.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        // 字段显式为 null 不应误判为混用目标。
        let mode = classify_review_targets(&[json!({
            "repoId": "repo-1",
            "commitOid": null,
            "source": "working"
        })])
        .unwrap();
        assert_eq!(mode, ReviewMode::Codebase);
    }

    #[tokio::test]
    async fn start_batch_shares_snapshot_diff_cache_and_isolates_reports() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "MultiLocal",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "model-alpha",
                    "models": ["model-alpha", "model-beta"],
                    "modelSettings": {
                        "model-beta": {
                            "thinking": "xhigh"
                        }
                    },
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let re_c = Arc::clone(&review_events);
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(move |ev| {
                re_c.lock().unwrap().push(ev);
            }),
            Arc::new(|_| {}),
        ));

        // 并发接收两个模型的首轮 read_diff 请求与次轮终稿请求，记录收到的 snapshotId 以校验单次共享快照。
        let seen_snapshots = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = Arc::clone(&seen_snapshots);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let seen_inner = Arc::clone(&seen_c);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    let model = req_json["model"].as_str().unwrap_or("unknown").to_string();
                    let messages = req_json["messages"].as_array().unwrap();
                    let has_tool_result = messages.iter().any(|m| m["role"] == "tool");
                    let resp = if !has_tool_result {
                        let user_str = messages[1]["content"].as_str().unwrap();
                        let user_val: Value = serde_json::from_str(user_str).unwrap();
                        let snap_id = user_val["snapshots"][0]["snapshotId"]
                            .as_str()
                            .unwrap()
                            .to_string();
                        let path_key = user_val["snapshots"][0]["files"][0]["pathKey"]
                            .as_str()
                            .unwrap()
                            .to_string();
                        seen_inner.lock().unwrap().push(snap_id.clone());
                        let diff_args =
                            json!({ "snapshotId": snap_id, "pathKey": path_key }).to_string();
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": format!("call_diff_{model}"),
                                        "type": "function",
                                        "function": { "name": "read_diff", "arguments": diff_args }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": { "prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    } else {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "content": format!("# Independent Report from {model}\n\nVerified change independently.")
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": { "prompt_tokens": 60, "completion_tokens": 30, "total_tokens": 90 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let started = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "targets": [
                    { "profileId": profile_id, "model": "model-alpha" },
                    { "profileId": profile_id, "model": "model-beta" }
                ]
            }))
            .unwrap();
        let started_arr = started.as_array().unwrap();
        assert_eq!(started_arr.len(), 2);
        let batch_id = started_arr[0]["batchId"].as_str().unwrap().to_string();
        assert_eq!(started_arr[1]["batchId"].as_str(), Some(batch_id.as_str()));
        let task_ids: Vec<String> = started_arr
            .iter()
            .map(|t| t["taskId"].as_str().unwrap().to_string())
            .collect();

        for _ in 0..300 {
            let done_count = {
                let evs = review_events.lock().unwrap();
                task_ids
                    .iter()
                    .filter(|tid| {
                        evs.iter()
                            .any(|e| e["taskId"] == tid.as_str() && e["state"] == "completed")
                    })
                    .count()
            };
            if done_count == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let completed_evs: Vec<Value> = {
            let evs = review_events.lock().unwrap();
            task_ids
                .iter()
                .map(|tid| {
                    evs.iter()
                        .rev()
                        .find(|e| e["taskId"] == tid.as_str() && e["state"] == "completed")
                        .cloned()
                        .expect("batch task should complete")
                })
                .collect()
        };

        // 两个模型必须严格读取同一份冻结快照。
        let snaps = seen_snapshots.lock().unwrap().clone();
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0], snaps[1]);

        let rep_a_id = completed_evs[0]["reportId"].as_str().unwrap().to_string();
        let rep_b_id = completed_evs[1]["reportId"].as_str().unwrap().to_string();
        assert_ne!(rep_a_id, rep_b_id);

        let rep_a = core
            .call("reports.get", json!({ "reportId": rep_a_id }))
            .await
            .unwrap();
        let rep_b = core
            .call("reports.get", json!({ "reportId": rep_b_id }))
            .await
            .unwrap();
        assert_eq!(rep_a["metadata"]["batchId"], json!(batch_id));
        assert_eq!(rep_b["metadata"]["batchId"], json!(batch_id));
        assert_eq!(rep_a["metadata"]["model"], json!("model-alpha"));
        assert_eq!(rep_b["metadata"]["model"], json!("model-beta"));
        assert_eq!(rep_a["metadata"]["thinking"], json!("default"));
        assert_eq!(rep_b["metadata"]["thinking"], json!("xhigh"));
        // 共享 diff_cache 命中时每路依然准确统计各自的 fetchedDiffCount。
        assert_eq!(rep_a["metadata"]["fetchedDiffCount"], json!(1));
        assert_eq!(rep_b["metadata"]["fetchedDiffCount"], json!(1));
        assert!(
            rep_a["rawMarkdown"]
                .as_str()
                .unwrap()
                .contains("model-alpha")
        );
        assert!(
            rep_b["rawMarkdown"]
                .as_str()
                .unwrap()
                .contains("model-beta")
        );
        assert_eq!(rep_a["batchReports"].as_array().unwrap().len(), 2);
        assert_eq!(rep_b["batchReports"].as_array().unwrap().len(), 2);
        assert_eq!(rep_a["snapshots"][0]["id"], rep_b["snapshots"][0]["id"]);

        // 删除其中一份独立报告后，另一份报告的快照完好且 batchReports 自动收敛为空。
        core.call("reports.delete", json!({ "reportId": rep_b_id }))
            .await
            .unwrap();
        let rep_a_after = core
            .call("reports.get", json!({ "reportId": rep_a_id }))
            .await
            .unwrap();
        assert!(rep_a_after.get("batchReports").is_none());
        assert_eq!(
            rep_a_after["snapshots"][0]["id"],
            rep_a["snapshots"][0]["id"]
        );

        server.abort();
    }

    #[tokio::test]
    async fn start_batch_isolates_partial_failure_and_supports_single_model_retry_on_same_snapshot()
    {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "PartialFail",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "model-ok",
                    "models": ["model-ok", "model-flaky"],
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let re_c = Arc::clone(&review_events);
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(move |ev| {
                re_c.lock().unwrap().push(ev);
            }),
            Arc::new(|_| {}),
        ));

        let allow_flaky = Arc::new(AtomicBool::new(false));
        let allow_c = Arc::clone(&allow_flaky);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let allow_inner = Arc::clone(&allow_c);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    let model = req_json["model"].as_str().unwrap_or("unknown").to_string();
                    let resp = if model == "model-flaky" && !allow_inner.load(Ordering::SeqCst) {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 31\r\n\r\n{\"error\":{\"message\":\"boom500\"}}"
                            .to_string()
                    } else {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": format!("# Report from {model}\n\nAll good.") },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 40 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let started = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "targets": [
                    { "profileId": profile_id, "model": "model-ok" },
                    { "profileId": profile_id, "model": "model-flaky" }
                ]
            }))
            .unwrap();
        let arr = started.as_array().unwrap();
        let batch_id = arr[0]["batchId"].as_str().unwrap().to_string();
        let ok_tid = arr[0]["taskId"].as_str().unwrap().to_string();
        let flaky_tid = arr[1]["taskId"].as_str().unwrap().to_string();

        for _ in 0..300 {
            let (ok_done, flaky_failed) = {
                let evs = review_events.lock().unwrap();
                (
                    evs.iter()
                        .any(|e| e["taskId"] == ok_tid && e["state"] == "completed"),
                    evs.iter()
                        .any(|e| e["taskId"] == flaky_tid && e["state"] == "failed"),
                )
            };
            if ok_done && flaky_failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let ok_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == ok_tid && e["state"] == "completed")
            .cloned()
            .expect("model-ok should succeed even when sibling fails");
        let flaky_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == flaky_tid && e["state"] == "failed")
            .cloned()
            .expect("model-flaky should fail");
        let snap_ids = ok_ev["snapshotIds"].as_array().cloned().unwrap();
        assert_eq!(snap_ids.len(), 1);
        assert_eq!(flaky_ev["batchId"], json!(batch_id));

        // 开启 model-flaky 正常响应后，在同 batchId 与同 snapshotIds 上单独重试该模型。
        allow_flaky.store(true, Ordering::SeqCst);
        let retried = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "profileId": profile_id,
                "model": "model-flaky",
                "batchId": batch_id,
                "snapshotIds": snap_ids,
            }))
            .unwrap();
        let retry_tid = retried["taskId"].as_str().unwrap().to_string();

        for _ in 0..300 {
            let done = review_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["taskId"] == retry_tid && e["state"] == "completed");
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let retry_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == retry_tid && e["state"] == "completed")
            .cloned()
            .expect("retried model-flaky should complete");
        let rep_ok = core
            .call(
                "reports.get",
                json!({ "reportId": ok_ev["reportId"].as_str().unwrap() }),
            )
            .await
            .unwrap();
        let rep_retry = core
            .call(
                "reports.get",
                json!({ "reportId": retry_ev["reportId"].as_str().unwrap() }),
            )
            .await
            .unwrap();
        assert_eq!(
            rep_ok["snapshots"][0]["id"],
            rep_retry["snapshots"][0]["id"]
        );
        assert_eq!(rep_retry["metadata"]["batchId"], json!(batch_id));
        assert_eq!(rep_retry["batchReports"].as_array().unwrap().len(), 2);

        server.abort();
    }

    #[tokio::test]
    async fn resume_continues_after_mid_review_429_preserving_messages_and_batch() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "Resume429",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "model-ok",
                    "models": ["model-ok", "model-429"],
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let re_c = Arc::clone(&review_events);
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(move |ev| {
                re_c.lock().unwrap().push(ev);
            }),
            Arc::new(|_| {}),
        ));

        let allow_turn2 = Arc::new(AtomicBool::new(false));
        let allow_c = Arc::clone(&allow_turn2);
        let resumed_messages = Arc::new(Mutex::new(Vec::<Value>::new()));
        let rm_c = Arc::clone(&resumed_messages);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let allow_inner = Arc::clone(&allow_c);
                let rm_inner = Arc::clone(&rm_c);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    let model = req_json["model"].as_str().unwrap_or("unknown").to_string();
                    let msgs = req_json["messages"].as_array().cloned().unwrap_or_default();
                    let has_tool_result = msgs.iter().any(|m| m["role"] == "tool");

                    let resp = if model == "model-ok" {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "# OK Report\n\nLooks good." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 30 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    } else if !has_tool_result {
                        // Turn 1: model-429 读取冻结快照中的第一份 Diff
                        let first_user = msgs[1]["content"].as_str().unwrap();
                        let parsed: Value = serde_json::from_str(first_user).unwrap();
                        let snap_id = parsed["snapshots"][0]["snapshotId"].as_str().unwrap();
                        let path_key = parsed["snapshots"][0]["files"][0]["pathKey"]
                            .as_str()
                            .unwrap();
                        let args =
                            json!({ "snapshotId": snap_id, "pathKey": path_key }).to_string();
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_diff_1",
                                        "type": "function",
                                        "function": { "name": "read_diff", "arguments": args }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": { "total_tokens": 50 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    } else if !allow_inner.load(Ordering::SeqCst) {
                        // Turn 2：模拟触发限流（Retry-After: 0 让 3 次快速失败）
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: 31\r\n\r\n{\"error\":{\"message\":\"rate429\"}}"
                            .to_string()
                    } else {
                        *rm_inner.lock().unwrap() = msgs;
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "# Resumed Report from model-429\n\nRecovered cleanly." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 70 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let started = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "targets": [
                    { "profileId": profile_id, "model": "model-ok" },
                    { "profileId": profile_id, "model": "model-429" }
                ]
            }))
            .unwrap();
        let arr = started.as_array().unwrap();
        let batch_id = arr[0]["batchId"].as_str().unwrap().to_string();
        let ok_tid = arr[0]["taskId"].as_str().unwrap().to_string();
        let tid_429 = arr[1]["taskId"].as_str().unwrap().to_string();

        for _ in 0..300 {
            let (ok_done, rate_failed) = {
                let evs = review_events.lock().unwrap();
                (
                    evs.iter()
                        .any(|e| e["taskId"] == ok_tid && e["state"] == "completed"),
                    evs.iter()
                        .any(|e| e["taskId"] == tid_429 && e["state"] == "failed"),
                )
            };
            if ok_done && rate_failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let failed_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == tid_429 && e["state"] == "failed")
            .cloned()
            .expect("model-429 should fail on turn 2");
        assert_eq!(failed_ev["error"]["code"], json!("RATE_LIMITED"));
        assert_eq!(failed_ev["resumable"], json!(true));
        assert_eq!(failed_ev["toolCalls"], json!(1));
        assert!(failed_ev["elapsedMs"].as_u64().unwrap_or(0) >= 1);

        // 轮询 reviews.tasks 也应保留内存断点标记与累计用量
        let listed = executor.tasks(&ws_id).await.unwrap();
        let listed_429 = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["taskId"] == tid_429)
            .expect("failed task should appear in tasks list");
        assert_eq!(listed_429["resumable"], json!(true));
        assert_eq!(listed_429["model"], json!("model-429"));

        // 解除 429 并点击「继续」：原样重放 Turn 2，不丢弃 Turn 1 工具结果
        allow_turn2.store(true, Ordering::SeqCst);
        let resumed = executor.resume(json!({ "taskId": tid_429 })).await.unwrap();
        assert_eq!(resumed["taskId"], json!(tid_429));
        assert_eq!(resumed["state"], json!("running"));
        assert_eq!(resumed["batchId"], json!(batch_id));

        for _ in 0..300 {
            let done = review_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["taskId"] == tid_429 && e["state"] == "completed");
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let done_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == tid_429 && e["state"] == "completed")
            .cloned()
            .expect("resumed model-429 should complete");
        let rep_id = done_ev["reportId"].as_str().unwrap();
        let rep = core
            .call("reports.get", json!({ "reportId": rep_id }))
            .await
            .unwrap();

        // 校验续跑发出的 messages 停在完整 tool 结果边界，未额外伪造 user 消息
        let sent_msgs = resumed_messages.lock().unwrap().clone();
        assert_eq!(sent_msgs.len(), 4);
        assert_eq!(sent_msgs[0]["role"], json!("system"));
        assert_eq!(sent_msgs[1]["role"], json!("user"));
        assert_eq!(sent_msgs[2]["role"], json!("assistant"));
        assert_eq!(sent_msgs[3]["role"], json!("tool"));

        // 校验报告元数据：同批次、累计 usage（50+70=120）、保留 Turn 1 的 fetchedDiffCount
        assert_eq!(rep["metadata"]["batchId"], json!(batch_id));
        assert_eq!(rep["metadata"]["fetchedDiffCount"], json!(1));
        assert_eq!(rep["metadata"]["toolCalls"], json!(1));
        assert_eq!(rep["metadata"]["usage"]["total_tokens"], json!(120));
        assert_eq!(rep["batchReports"].as_array().unwrap().len(), 2);

        // 已完成的任务不可再次 resume
        let second_resume = executor.resume(json!({ "taskId": tid_429 })).await;
        assert!(second_resume.is_err());

        server.abort();
    }

    #[tokio::test]
    async fn resume_continues_after_manual_cancel_preserving_clean_turn_boundary() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "ManualStop",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "model-stop",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let re_c = Arc::clone(&review_events);
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(move |ev| {
                re_c.lock().unwrap().push(ev);
            }),
            Arc::new(|_| {}),
        ));

        let turn2_reached = Arc::new(Notify::new());
        let t2_notify = Arc::clone(&turn2_reached);
        let stall_turn2 = Arc::new(AtomicBool::new(true));
        let stall_c = Arc::clone(&stall_turn2);
        let resumed_msgs = Arc::new(Mutex::new(Vec::<Value>::new()));
        let rm_c = Arc::clone(&resumed_msgs);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let t2_n = Arc::clone(&t2_notify);
                let stall_i = Arc::clone(&stall_c);
                let rm_i = Arc::clone(&rm_c);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    let msgs = req_json["messages"].as_array().cloned().unwrap_or_default();
                    let has_tool_result = msgs.iter().any(|m| m["role"] == "tool");
                    if !has_tool_result {
                        let first_user = msgs[1]["content"].as_str().unwrap();
                        let parsed: Value = serde_json::from_str(first_user).unwrap();
                        let snap_id = parsed["snapshots"][0]["snapshotId"].as_str().unwrap();
                        let path_key = parsed["snapshots"][0]["files"][0]["pathKey"]
                            .as_str()
                            .unwrap();
                        let args =
                            json!({ "snapshotId": snap_id, "pathKey": path_key }).to_string();
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_stop_1",
                                        "type": "function",
                                        "function": { "name": "read_diff", "arguments": args }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": { "total_tokens": 45 }
                        })
                        .to_string();
                        let _ = sock.write_all(sse_response(&[&payload]).as_bytes()).await;
                    } else if stall_i.load(Ordering::SeqCst) {
                        t2_n.notify_waiters();
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    } else {
                        *rm_i.lock().unwrap() = msgs;
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "# Resumed After Stop\n\nAll checked." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 55 }
                        })
                        .to_string();
                        let _ = sock.write_all(sse_response(&[&payload]).as_bytes()).await;
                    }
                });
            }
        });

        let started = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "profileId": profile_id,
                "model": "model-stop"
            }))
            .unwrap();
        let tid = started["taskId"].as_str().unwrap().to_string();

        // 等待 Turn 1 工具执行完、进入 Turn 2 请求后手动停止
        tokio::time::timeout(Duration::from_secs(5), turn2_reached.notified())
            .await
            .expect("should reach turn 2 before cancel");
        executor.cancel(&tid).await;

        let cancelled_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == tid && e["state"] == "cancelled")
            .cloned()
            .expect("task should emit cancelled state");
        assert_eq!(cancelled_ev["resumable"], json!(true));
        assert_eq!(cancelled_ev["toolCalls"], json!(1));

        // 放开 Turn 2 并点击继续
        stall_turn2.store(false, Ordering::SeqCst);
        let resumed = executor.resume(json!({ "taskId": tid })).await.unwrap();
        assert_eq!(resumed["state"], json!("running"));

        for _ in 0..300 {
            let done = review_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["taskId"] == tid && e["state"] == "completed");
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let done_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == tid && e["state"] == "completed")
            .cloned()
            .expect("resumed stopped task should complete");
        let rep = core
            .call(
                "reports.get",
                json!({ "reportId": done_ev["reportId"].as_str().unwrap() }),
            )
            .await
            .unwrap();
        assert_eq!(resumed_msgs.lock().unwrap().len(), 4);
        assert_eq!(rep["metadata"]["fetchedDiffCount"], json!(1));
        assert_eq!(rep["metadata"]["usage"]["total_tokens"], json!(100));

        server.abort();
    }

    #[test]
    fn save_checkpoint_refreshes_timestamp_and_never_evicts_restored_entry() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Executor::new(
            core,
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let make_cp = |id: &str, saved_at: Instant| ReviewCheckpoint {
            saved_at,
            task_id: id.to_string(),
            workspace_id: "ws-1".to_string(),
            batch_id: None,
            profile_id: "prof-1".to_string(),
            model: "test-model".to_string(),
            repositories: Vec::new(),
            snapshots: Vec::new(),
            review_mode: ReviewMode::Staged,
            ai_locale: Locale::ZhCn,
            custom_skill: None,
            skill_resources: None,
            requirement: String::new(),
            first_turn_json: String::new(),
            coverage: Coverage {
                complete: true,
                provided: Vec::new(),
                omitted: Vec::new(),
                limitations: Vec::new(),
            },
            review_target: Value::Null,
            repo_names: HashMap::new(),
            repo_sources: HashMap::new(),
            total_scope_files: 0,
            total_excluded_files: 0,
            active_tools: Vec::new(),
            effective_max_tool_calls: None,
            tools_enabled: true,
            diff_cache: Arc::new(Mutex::new(HashMap::new())),
            context_cache: HashMap::new(),
            messages: Vec::new(),
            seen_tool_calls: HashSet::new(),
            fetched_diffs: HashSet::new(),
            read_files: HashMap::new(),
            limitations: Vec::new(),
            usage_total: Map::new(),
            total_calls: 0,
            elapsed_ms: 10,
            orchestration: None,
            orchestration_state: None,
            pending_batch: None,
            flags: ReviewLoopFlags::default(),
            dependency_audit_meta: None,
            dependency_vuln_table: None,
        };

        // 预先填满 MAX_RESUMABLE_CHECKPOINTS 个断点，其中 oldest-victim 最旧
        let base = Instant::now();
        {
            let mut guard = executor.checkpoints.lock().unwrap();
            for i in 0..MAX_RESUMABLE_CHECKPOINTS {
                let id = format!("cp-{i}");
                let ts = base
                    .checked_sub(Duration::from_secs((MAX_RESUMABLE_CHECKPOINTS - i) as u64))
                    .unwrap_or(base);
                guard.insert(id.clone(), make_cp(&id, ts));
            }
        }

        // 模拟续跑失败后把一个带有很旧 saved_at 的断点原样放回
        let stale_ts = base.checked_sub(Duration::from_secs(3600)).unwrap_or(base);
        executor.save_checkpoint(make_cp("restored-task", stale_ts));

        let guard = executor.checkpoints.lock().unwrap();
        assert_eq!(guard.len(), MAX_RESUMABLE_CHECKPOINTS);
        assert!(
            guard.contains_key("restored-task"),
            "restored checkpoint must not be evicted by itself"
        );
        assert!(
            !guard.contains_key("cp-0"),
            "the genuinely oldest existing checkpoint should be evicted"
        );
        assert!(guard["restored-task"].saved_at >= base);
    }

    #[test]
    fn save_checkpoint_evicts_oldest_when_total_bytes_exceed_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Executor::new(
            core,
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let make_heavy_cp = |id: &str, saved_at: Instant, payload_bytes: usize| ReviewCheckpoint {
            saved_at,
            task_id: id.to_string(),
            workspace_id: "ws-1".to_string(),
            batch_id: None,
            profile_id: "prof-1".to_string(),
            model: "test-model".to_string(),
            repositories: Vec::new(),
            snapshots: Vec::new(),
            review_mode: ReviewMode::Staged,
            ai_locale: Locale::ZhCn,
            custom_skill: None,
            skill_resources: None,
            requirement: String::new(),
            first_turn_json: "x".repeat(payload_bytes),
            coverage: Coverage {
                complete: true,
                provided: Vec::new(),
                omitted: Vec::new(),
                limitations: Vec::new(),
            },
            review_target: Value::Null,
            repo_names: HashMap::new(),
            repo_sources: HashMap::new(),
            total_scope_files: 0,
            total_excluded_files: 0,
            active_tools: Vec::new(),
            effective_max_tool_calls: None,
            tools_enabled: true,
            diff_cache: Arc::new(Mutex::new(HashMap::new())),
            context_cache: HashMap::new(),
            messages: Vec::new(),
            seen_tool_calls: HashSet::new(),
            fetched_diffs: HashSet::new(),
            read_files: HashMap::new(),
            limitations: Vec::new(),
            usage_total: Map::new(),
            total_calls: 0,
            elapsed_ms: 10,
            orchestration: None,
            orchestration_state: None,
            pending_batch: None,
            flags: ReviewLoopFlags::default(),
            dependency_audit_meta: None,
            dependency_vuln_table: None,
        };

        let base = Instant::now();
        {
            let mut guard = executor.checkpoints.lock().unwrap();
            // 放入两个各占 30 MiB 的断点（总计 60 MiB，低于 64 MiB 上限）。
            guard.insert(
                "old-1".to_string(),
                make_heavy_cp(
                    "old-1",
                    base.checked_sub(Duration::from_secs(20)).unwrap_or(base),
                    30 * 1024 * 1024,
                ),
            );
            guard.insert(
                "old-2".to_string(),
                make_heavy_cp(
                    "old-2",
                    base.checked_sub(Duration::from_secs(10)).unwrap_or(base),
                    30 * 1024 * 1024,
                ),
            );
        }

        // 再保存一个 30 MiB 的新断点，总计 90 MiB > 64 MiB，最旧的 old-1 必须被淘汰。
        executor.save_checkpoint(make_heavy_cp("fresh", base, 30 * 1024 * 1024));
        let guard = executor.checkpoints.lock().unwrap();
        assert!(!guard.contains_key("old-1"));
        assert!(guard.contains_key("old-2"));
        assert!(guard.contains_key("fresh"));
    }

    #[test]
    fn classifies_transient_vs_cacheable_tool_errors() {
        assert!(is_cacheable_tool_error("FORBIDDEN_PATH"));
        assert!(is_cacheable_tool_error("EXCLUDED_CONTENT"));
        assert!(is_cacheable_tool_error("CONTENT_LIMIT"));
        assert!(!is_cacheable_tool_error("INTERNAL_ERROR"));
        assert!(!is_cacheable_tool_error("LOCK_BUSY"));
        assert!(!is_cacheable_tool_error("GIT_TIMEOUT"));
        assert!(!is_cacheable_tool_error("STORAGE_ERROR"));
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum LifecycleRecord {
        Batch {
            batch_id: String,
            count: usize,
        },
        Task {
            task_id: String,
            batch_id: Option<String>,
        },
        Finished {
            task_id: String,
            batch_id: Option<String>,
            state: String,
            suppress: bool,
        },
    }

    #[derive(Default)]
    struct RecordingLifecycleObserver {
        events: Mutex<Vec<LifecycleRecord>>,
    }

    impl RecordingLifecycleObserver {
        fn take(&self) -> Vec<LifecycleRecord> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }
    }

    impl ReviewLifecycleObserver for RecordingLifecycleObserver {
        fn register_batch(&self, batch_id: &str, task_ids: &[String]) {
            self.events.lock().unwrap().push(LifecycleRecord::Batch {
                batch_id: batch_id.to_string(),
                count: task_ids.len(),
            });
        }

        fn register_task(&self, task_id: &str, batch_id: Option<&str>) {
            self.events.lock().unwrap().push(LifecycleRecord::Task {
                task_id: task_id.to_string(),
                batch_id: batch_id.map(str::to_string),
            });
        }

        fn on_task_finished(
            &self,
            task_id: &str,
            batch_id: Option<&str>,
            state: &str,
            suppress: bool,
        ) {
            self.events.lock().unwrap().push(LifecycleRecord::Finished {
                task_id: task_id.to_string(),
                batch_id: batch_id.map(str::to_string),
                state: state.to_string(),
                suppress,
            });
        }
    }

    #[tokio::test]
    async fn start_batch_and_retry_notify_lifecycle_observer() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "SoundBatch",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "model-a",
                    "models": ["model-a", "model-b"],
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let fail_b = Arc::new(AtomicBool::new(false));
        let fail_b_srv = Arc::clone(&fail_b);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let fail_inner = Arc::clone(&fail_b_srv);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    let model = req_json["model"].as_str().unwrap_or("unknown").to_string();
                    let resp = if model == "model-b" && fail_inner.load(Ordering::SeqCst) {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 31\r\n\r\n{\"error\":{\"message\":\"boom500\"}}"
                            .to_string()
                    } else {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": format!("# Report from {model}\n\nLooks good.") },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 30 }
                        })
                        .to_string();
                        sse_response(&[&payload])
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let observer = Arc::new(RecordingLifecycleObserver::default());
        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Arc::new(
            Executor::new(
                core.clone(),
                Arc::clone(&creds),
                skills,
                Arc::new(|_| {}),
                Arc::new(|_| {}),
            )
            .with_lifecycle_observer(Arc::clone(&observer)),
        );

        // 1. 多模型全部成功：注册批次并在全部完成后上报 2 次 completed。
        let first = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "targets": [
                    { "profileId": profile_id, "model": "model-a" },
                    { "profileId": profile_id, "model": "model-b" }
                ]
            }))
            .unwrap();
        let first_batch_id = first[0]["batchId"].as_str().unwrap().to_string();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if !executor.has_active_tasks() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let evs = observer.take();
        assert!(matches!(
            evs.first(),
            Some(LifecycleRecord::Batch { batch_id, count: 2 }) if batch_id == &first_batch_id
        ));
        let completed_count = evs
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    LifecycleRecord::Finished {
                        batch_id: Some(b),
                        state,
                        suppress: false,
                        ..
                    } if b == &first_batch_id && state == "completed"
                )
            })
            .count();
        assert_eq!(completed_count, 2);

        fail_b.store(true, Ordering::SeqCst);

        // 2. 多模型 1 成功 + 1 失败：上报 1 completed 与 1 failed。
        let partial = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "targets": [
                    { "profileId": profile_id, "model": "model-a" },
                    { "profileId": profile_id, "model": "model-b" }
                ]
            }))
            .unwrap();
        let batch_id = partial[0]["batchId"].as_str().unwrap().to_string();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if !executor.has_active_tasks() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let evs = observer.take();
        assert!(evs.iter().any(|e| matches!(
            e,
            LifecycleRecord::Finished { batch_id: Some(b), state, suppress: false, .. }
                if b == &batch_id && state == "completed"
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            LifecycleRecord::Finished { batch_id: Some(b), state, suppress: false, .. }
                if b == &batch_id && state == "failed"
        )));

        // 3. 修复 model-b 后在同 batchId 重试单路：注册任务并上报 completed。
        fail_b.store(false, Ordering::SeqCst);
        let retry = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "profileId": profile_id,
                "model": "model-b",
                "batchId": batch_id
            }))
            .unwrap();
        let retry_tid = retry["taskId"].as_str().unwrap().to_string();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if !executor.has_active_tasks() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let evs = observer.take();
        assert!(evs.contains(&LifecycleRecord::Task {
            task_id: retry_tid.clone(),
            batch_id: Some(batch_id.clone()),
        }));
        assert!(evs.contains(&LifecycleRecord::Finished {
            task_id: retry_tid,
            batch_id: Some(batch_id),
            state: "completed".to_string(),
            suppress: false,
        }));

        server.abort();
    }

    #[tokio::test]
    async fn cancel_and_cancel_all_notify_lifecycle_observer() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let saved_prof = creds
            .save(json!({
                "name": "SoundCancel",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "model-hang",
                    "models": ["model-fast", "model-hang"],
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 30,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_prof["id"].as_str().unwrap().to_string();

        let hang_hits = Arc::new(AtomicUsize::new(0));
        let hang_hit_notify = Arc::new(Notify::new());
        let hang_hits_srv = Arc::clone(&hang_hits);
        let hang_notify_srv = Arc::clone(&hang_hit_notify);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&hang_hits_srv);
                let notify = Arc::clone(&hang_notify_srv);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    let model = req_json["model"].as_str().unwrap_or("unknown").to_string();
                    if model == "model-fast" {
                        let payload = json!({
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "# Fast report\n\nDone." },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 20 }
                        })
                        .to_string();
                        let resp = sse_response(&[&payload]);
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        hits.fetch_add(1, Ordering::SeqCst);
                        notify.notify_waiters();
                        // 挂起等待客户端取消连接，确保取消发生在真实执行中。
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        drop(sock);
                    }
                });
            }
        });

        let observer = Arc::new(RecordingLifecycleObserver::default());
        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let re_c = Arc::clone(&review_events);
        let executor = Arc::new(
            Executor::new(
                core.clone(),
                Arc::clone(&creds),
                skills,
                Arc::new(move |ev| {
                    re_c.lock().unwrap().push(ev);
                }),
                Arc::new(|_| {}),
            )
            .with_lifecycle_observer(Arc::clone(&observer)),
        );

        let wait_hang_hits = |target: usize| {
            let hits = Arc::clone(&hang_hits);
            let notify = Arc::clone(&hang_hit_notify);
            async move {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while hits.load(Ordering::SeqCst) < target {
                        let notified = notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if hits.load(Ordering::SeqCst) >= target {
                            break;
                        }
                        notified.await;
                    }
                })
                .await
                .unwrap();
            }
        };

        // 1. 单模型手动取消：不触发失败音或完成音。
        let single = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "profileId": profile_id,
                "model": "model-hang"
            }))
            .unwrap();
        let single_tid = single["taskId"].as_str().unwrap().to_string();
        wait_hang_hits(1).await;
        executor.cancel(&single_tid).await;
        assert!(!executor.has_active_tasks());
        let evs = observer.take();
        assert!(evs.iter().any(|e| matches!(
            e,
            LifecycleRecord::Finished { task_id, state, suppress: false, .. }
                if task_id == &single_tid && state == "cancelled"
        )));

        // 2. 多模型批次中一路已完成后，手动取消最后剩余的一路：整批静默。
        let batch = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "targets": [
                    { "profileId": profile_id, "model": "model-fast" },
                    { "profileId": profile_id, "model": "model-hang" }
                ]
            }))
            .unwrap();
        let fast_tid = batch[0]["taskId"].as_str().unwrap().to_string();
        let hang_tid = batch[1]["taskId"].as_str().unwrap().to_string();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let fast_done = review_events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| e["taskId"] == fast_tid && e["state"] == "completed");
                if fast_done && hang_hits.load(Ordering::SeqCst) >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        executor.cancel(&hang_tid).await;
        assert!(!executor.has_active_tasks());
        let evs = observer.take();
        assert!(evs.iter().any(|e| matches!(
            e,
            LifecycleRecord::Finished { task_id, state, .. }
                if task_id == &fast_tid && state == "completed"
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            LifecycleRecord::Finished { task_id, state, .. }
                if task_id == &hang_tid && state == "cancelled"
        )));

        // 3. 退出应用触发 cancel_all：标记 suppress=true。
        let _ = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "",
                "profileId": profile_id,
                "model": "model-hang"
            }))
            .unwrap();
        wait_hang_hits(3).await;
        executor.cancel_all().await;
        assert!(!executor.has_active_tasks());
        let evs = observer.take();
        assert!(
            evs.iter()
                .any(|e| matches!(e, LifecycleRecord::Finished { suppress: true, .. }))
        );

        server.abort();
    }

    #[tokio::test]
    async fn headless_fast_mode_inlines_small_diffs_terminates_on_submit_and_honors_fail_only() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let _saved_prof = creds
            .save(json!({
                "name": "FastHeadless",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "fast-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let return_high_finding = Arc::new(AtomicBool::new(false));
        let saw_inline_diff = Arc::new(AtomicBool::new(false));
        let saw_submit_tool = Arc::new(AtomicBool::new(false));
        let saw_subagent_tool = Arc::new(AtomicBool::new(false));

        let ret_flag = Arc::clone(&return_high_finding);
        let inline_flag = Arc::clone(&saw_inline_diff);
        let submit_flag = Arc::clone(&saw_submit_tool);
        let sub_flag = Arc::clone(&saw_subagent_tool);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let ret_f = Arc::clone(&ret_flag);
                let inl_f = Arc::clone(&inline_flag);
                let sub_f = Arc::clone(&submit_flag);
                let sa_f = Arc::clone(&sub_flag);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_idx = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let req_json: Value = serde_json::from_str(&req[body_idx..]).unwrap();
                    if let Some(tools) = req_json["tools"].as_array() {
                        if tools
                            .iter()
                            .any(|t| t["function"]["name"] == "submit_review_result")
                        {
                            sub_f.store(true, Ordering::SeqCst);
                        }
                        if tools
                            .iter()
                            .any(|t| t["function"]["name"] == "spawn_subagent")
                        {
                            sa_f.store(true, Ordering::SeqCst);
                        }
                    }
                    if let Some(user_msg) = req_json["messages"][1]["content"].as_str()
                        && user_msg.contains("inlineDiffs")
                    {
                        inl_f.store(true, Ordering::SeqCst);
                    }
                    let args = if ret_f.load(Ordering::SeqCst) {
                        json!({
                            "summary": "Found critical auth bug",
                            "findings": [{
                                "severity": "high",
                                "confidence": 92,
                                "repo": "demo-repo",
                                "path": "app.ts",
                                "startLine": 1,
                                "title": "Unchecked value",
                                "evidence": "const x = 2",
                                "impact": "wrong state",
                                "fix": "validate input"
                            }]
                        })
                    } else {
                        json!({
                            "summary": "All clean",
                            "findings": []
                        })
                    }
                    .to_string();
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_submit_1",
                                    "type": "function",
                                    "function": {
                                        "name": "submit_review_result",
                                        "arguments": args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "total_tokens": 50 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        // 1. Hook PASS（FailOnly）：不写入 reports 表，小 Diff 首轮内联，禁用子代理，submit_review_result 直接终止循环。
        let pass_out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id.clone(),
                repositories: vec![json!({ "repoId": repo_id })],
                intent: String::new(),
                profile_selector: Some("FastHeadless".into()),
                model_override: None,
                skill_id: None,
                depth: ReviewDepth::Fast,
                trigger: "hook".into(),
                save_policy: ReportSavePolicy::FailOnly {
                    fail_on: FailOnThreshold::High,
                    min_confidence: 80,
                    touched_paths: None,
                },
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(10)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();
        assert!(pass_out.report_id.is_none());
        assert!(pass_out.structured.findings.is_empty());
        assert!(saw_inline_diff.load(Ordering::SeqCst));
        assert!(saw_submit_tool.load(Ordering::SeqCst));
        assert!(!saw_subagent_tool.load(Ordering::SeqCst));
        // FailOnly PASS 必须在 SQLite 中收口为 completed（而非 cancelled），且不写入 reportId。
        let pass_inspected = core
            .call("reviews.inspect", json!({ "reviewId": pass_out.review_id }))
            .await
            .unwrap();
        assert_eq!(pass_inspected["state"], "completed");
        assert!(pass_inspected["reportId"].is_null());

        // 2. Hook FAIL（FailOnly）：完整归档报告且 trigger == "hook"，带 severityCounts 与 findings。
        return_high_finding.store(true, Ordering::SeqCst);
        let fail_out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id.clone(),
                repositories: vec![json!({ "repoId": repo_id })],
                intent: String::new(),
                profile_selector: None,
                model_override: None,
                skill_id: None,
                depth: ReviewDepth::Fast,
                trigger: "hook".into(),
                save_policy: ReportSavePolicy::FailOnly {
                    fail_on: FailOnThreshold::High,
                    min_confidence: 80,
                    touched_paths: None,
                },
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(10)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();
        let report_id = fail_out.report_id.expect("expected archived hook report");
        assert_eq!(fail_out.structured.findings.len(), 1);
        assert_eq!(fail_out.structured.severity_counts.high, 1);

        let stored = core
            .call("reports.get", json!({ "reportId": report_id }))
            .await
            .unwrap();
        assert_eq!(stored["trigger"], "hook");
        assert_eq!(stored["metadata"]["severityCounts"]["high"], 1);
        assert_eq!(stored["metadata"]["reviewDepth"], "fast");

        server.abort();
    }

    #[tokio::test]
    async fn headless_deep_mode_strips_trailing_findings_and_retries_malformed_json_once() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_root = dir.path().join("ws");
        std::fs::create_dir_all(&repo_root).unwrap();
        init_staged_repo(&repo_root);

        let core = CoreHandle::open(&data_dir).unwrap();
        let ws = core
            .call(
                "workspace.open",
                json!({ "path": repo_root.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1");

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let _saved = creds
            .save(json!({
                "name": "DeepHeadless",
                "config": {
                    "provider": "compatible",
                    "baseUrl": base_url,
                    "model": "deep-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let turn = Arc::new(AtomicUsize::new(0));
        let turn_srv = Arc::clone(&turn);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let t = Arc::clone(&turn_srv);
                tokio::spawn(async move {
                    let _req = read_http_request(&mut sock).await;
                    let n = t.fetch_add(1, Ordering::SeqCst);
                    let content = if n == 0 {
                        // 首轮畸形 JSON 尾块 -> 触发一次轻量修复重试。
                        "# Deep Review\n\nBody text.\n\n<!-- collate-findings-v1 {broken json -->"
                    } else {
                        "# Deep Review\n\nClean body text.\n\n<!-- collate-findings-v1 {\"summary\":\"1 medium\",\"findings\":[{\"severity\":\"warning\",\"confidence\":85,\"path\":\"app.ts\",\"startLine\":1,\"title\":\"Minor edge case\",\"evidence\":\"const x\",\"impact\":\"edge\",\"fix\":\"handle\"}]} -->"
                    };
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "content": content },
                            "finish_reason": "stop"
                        }],
                        "usage": { "total_tokens": 40 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id,
                repositories: vec![json!({ "repoId": repo_id })],
                intent: String::new(),
                profile_selector: Some("DeepHeadless".into()),
                model_override: None,
                skill_id: None,
                depth: ReviewDepth::Deep,
                trigger: "cli".into(),
                save_policy: ReportSavePolicy::Always,
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(15)),
                persist_progress: true,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();
        assert_eq!(turn.load(Ordering::SeqCst), 2);
        assert!(!out.markdown.contains("collate-findings-v1"));
        assert!(out.markdown.contains("Clean body text."));
        assert_eq!(out.structured.severity_counts.medium, 1);
        assert_eq!(
            out.structured.findings[0].severity,
            crate::findings::Severity::Medium
        );
        let report_id = out.report_id.expect("expected saved report");
        let stored = core
            .call("reports.get", json!({ "reportId": report_id }))
            .await
            .unwrap();
        assert_eq!(stored["trigger"], "cli");
        assert_eq!(stored["metadata"]["severityCounts"]["medium"], 1);

        server.abort();
    }

    #[tokio::test]
    async fn headless_deep_review_retries_missing_trailer_and_marks_parse_failed_when_still_absent()
    {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_staged_repo(&repo_dir);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // 模拟模型两次都漏写 `<!-- collate-findings-v1 ... -->`（即使正文指出了 High 缺陷）。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let turn = Arc::new(AtomicUsize::new(0));
        let turn_srv = Arc::clone(&turn);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let t = Arc::clone(&turn_srv);
                tokio::spawn(async move {
                    let _req = read_http_request(&mut sock).await;
                    t.fetch_add(1, Ordering::SeqCst);
                    let content =
                        "# Deep Review\n\nFound a critical auth bypass in app.ts (no trailer).";
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "content": content },
                            "finish_reason": "stop"
                        }],
                        "usage": { "total_tokens": 30 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        creds
            .save(json!({
                "name": "DeepMissingTrailer",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-deep-no-trailer",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id,
                repositories: vec![json!({ "repoId": repo_id })],
                intent: String::new(),
                profile_selector: Some("DeepMissingTrailer".into()),
                model_override: None,
                skill_id: None,
                depth: ReviewDepth::Deep,
                trigger: "cli".into(),
                save_policy: ReportSavePolicy::Never,
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(15)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();
        // 必须触发一次修复重试（共 2 轮），且仍缺失时必须标记 structured_parse_failed = true，绝不静默 PASS。
        assert_eq!(turn.load(Ordering::SeqCst), 2);
        assert!(out.structured.structured_parse_failed);

        server.abort();
    }

    #[tokio::test]
    async fn dependency_security_zero_vuln_archives_in_codebase_and_omitted_diff_modes() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);
        // Stage an extra file that will be omitted via exclusions in diff mode (`coverage.omitted` non-empty).
        std::fs::write(git_repo.join("ignored.tmp"), "excluded diff file\n").unwrap();
        git(&git_repo, &["add", "ignored.tmp"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // Point profile at an unreachable port to prove the 0-vuln fast-path makes zero LLM calls.
        let saved_profile = creds
            .save(json!({
                "name": "DepZeroVuln",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "http://127.0.0.1:9/v1",
                    "model": "unused-zero-vuln-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_profile["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        ));

        // 1. Diff mode with omitted file (`coverage.complete == false`, `coverage.omitted` non-empty) must archive cleanly.
        let diff_out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id.clone(),
                repositories: vec![json!({ "repoId": repo_id })],
                intent: String::new(),
                profile_selector: Some("DepZeroVuln".into()),
                model_override: None,
                skill_id: Some(BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string()),
                depth: ReviewDepth::Deep,
                trigger: "cli".into(),
                save_policy: ReportSavePolicy::Always,
                extra_exclusions: vec!["*.tmp".to_string()],
                timeout: Some(Duration::from_secs(15)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .expect("diff 0-vuln review with omitted files must archive without completeCoverageMismatch");
        let diff_report_id = diff_out.report_id.expect("diff report must be archived");
        let diff_stored = core
            .call("reports.get", json!({ "reportId": diff_report_id }))
            .await
            .unwrap();
        assert_eq!(diff_stored["coverage"]["complete"], false);
        assert_eq!(
            diff_stored["metadata"]["dependencyAudit"]["shortCircuited"],
            true
        );

        // 2. Codebase mode (`coverage.provided == []`, `coverage.complete == false`) must archive cleanly via Desktop `start`.
        let started = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id, "targetKind": "repository", "source": "working", "paths": [] }],
                "intent": "full repo dependency security audit",
                "profileId": profile_id,
                "skillId": BUILTIN_DEPENDENCY_SECURITY_SKILL_ID,
            }))
            .unwrap();
        let cb_task_id = started["taskId"].as_str().unwrap().to_string();

        let mut final_task = Value::Null;
        for _ in 0..200 {
            let tasks = executor.tasks(&ws_id).await.unwrap();
            if let Some(t) = tasks.as_array().and_then(|arr| {
                arr.iter()
                    .find(|t| t["taskId"].as_str() == Some(&cb_task_id))
            }) {
                let st = t["state"].as_str().unwrap_or("");
                if matches!(st, "completed" | "failed" | "cancelled") {
                    final_task = t.clone();
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            final_task["state"], "completed",
            "codebase 0-vuln dependency review failed: {final_task}"
        );
        let cb_report_id = final_task["reportId"]
            .as_str()
            .expect("codebase report must be archived");
        let cb_stored = core
            .call("reports.get", json!({ "reportId": cb_report_id }))
            .await
            .unwrap();
        assert_eq!(cb_stored["coverage"]["complete"], false);
        assert_eq!(
            cb_stored["metadata"]["dependencyAudit"]["shortCircuited"],
            true
        );
    }

    #[tokio::test]
    async fn dependency_security_start_batch_shares_osv_query_and_deduplicates_zero_vuln_report() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);
        std::fs::write(
            git_repo.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#,
        )
        .unwrap();
        git(&git_repo, &["add", "package-lock.json"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // Mock OSV server controlled by `return_vuln` toggle, counting `/v1/querybatch` calls.
        let osv_batch_calls = Arc::new(AtomicUsize::new(0));
        let return_vuln = Arc::new(AtomicBool::new(false));
        let osv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let osv_addr = osv_listener.local_addr().unwrap();
        let osv_calls_bg = Arc::clone(&osv_batch_calls);
        let return_vuln_bg = Arc::clone(&return_vuln);
        let osv_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = osv_listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&osv_calls_bg);
                let has_vuln = Arc::clone(&return_vuln_bg);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = if path == "/v1/querybatch" {
                        calls.fetch_add(1, Ordering::SeqCst);
                        // Brief delay so sibling batch tasks definitely contend on the shared OnceCell.
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        if has_vuln.load(Ordering::SeqCst) {
                            json!({ "results": [{ "vulns": [{ "id": "CVE-2021-23337" }] }] })
                                .to_string()
                        } else {
                            json!({ "results": [{}] }).to_string()
                        }
                    } else if path == "/v1/vulns/CVE-2021-23337" {
                        json!({
                            "id": "CVE-2021-23337",
                            "summary": "Command Injection in lodash",
                            "database_specific": { "severity": "HIGH" },
                            "affected": [{
                                "package": { "ecosystem": "npm", "name": "lodash" },
                                "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": "4.17.21" }] }]
                            }]
                        })
                        .to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Mock LLM server for the >0-vuln part of the test.
        let llm_calls = Arc::new(AtomicUsize::new(0));
        let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let llm_addr = llm_listener.local_addr().unwrap();
        let llm_calls_bg = Arc::clone(&llm_calls);
        let llm_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = llm_listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&llm_calls_bg);
                tokio::spawn(async move {
                    let _ = read_http_request(&mut sock).await;
                    calls.fetch_add(1, Ordering::SeqCst);
                    let content = "# 依赖安全审查\n\n确认 `lodash@4.17.20` 存在 CVE-2021-23337。\n\n<!-- collate-findings-v1 {\"summary\":\"发现 lodash 高危漏洞\",\"findings\":[{\"severity\":\"high\",\"confidence\":90,\"path\":\"package-lock.json\",\"title\":\"lodash CVE-2021-23337\",\"evidence\":\"lodash 4.17.20\",\"impact\":\"命令注入\",\"fix\":\"升级到 4.17.21\"}]} -->";
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "content": content },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 50, "completion_tokens": 30, "total_tokens": 80 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let saved_profile = creds
            .save(json!({
                "name": "BatchDepProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{llm_addr}/v1"),
                    "model": "model-a",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved_profile["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Arc::new(
            Executor::new(
                core.clone(),
                Arc::clone(&creds),
                skills,
                Arc::new(|_| {}),
                Arc::new(|_| {}),
            )
            .with_osv_base_url(format!("http://{osv_addr}")),
        );

        // 1. 0-vuln batch with 2 models: OSV queried ONCE, LLM called 0 times, BOTH tasks complete, ONLY 1 report archived.
        let created_zero = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "batch dep audit 0 vuln",
                "skillId": BUILTIN_DEPENDENCY_SECURITY_SKILL_ID,
                "targets": [
                    { "profileId": profile_id, "model": "model-a" },
                    { "profileId": profile_id, "model": "model-b" }
                ]
            }))
            .unwrap();
        let zero_ids: Vec<String> = created_zero
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["taskId"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(zero_ids.len(), 2);

        for _ in 0..200 {
            let tasks = executor.tasks(&ws_id).await.unwrap();
            let done = zero_ids.iter().all(|id| {
                tasks.as_array().is_some_and(|arr| {
                    arr.iter().any(|t| {
                        t["taskId"].as_str() == Some(id.as_str())
                            && t["state"].as_str() == Some("completed")
                    })
                })
            });
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(osv_batch_calls.load(Ordering::SeqCst), 1);
        assert_eq!(llm_calls.load(Ordering::SeqCst), 0);
        let reports_after_zero = core
            .call("reports.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        assert_eq!(
            reports_after_zero["items"].as_array().unwrap().len(),
            1,
            "0-vuln multi-model batch must archive exactly 1 report instead of N duplicates"
        );

        // 2. >0-vuln batch with 2 models: OSV queried ONCE (+1 total), BOTH models run independently and archive 2 reports.
        return_vuln.store(true, Ordering::SeqCst);
        let created_vuln = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "batch dep audit with vuln",
                "skillId": BUILTIN_DEPENDENCY_SECURITY_SKILL_ID,
                "targets": [
                    { "profileId": profile_id, "model": "model-a" },
                    { "profileId": profile_id, "model": "model-b" }
                ]
            }))
            .unwrap();
        let vuln_ids: Vec<String> = created_vuln
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["taskId"].as_str().unwrap().to_string())
            .collect();
        for _ in 0..200 {
            let tasks = executor.tasks(&ws_id).await.unwrap();
            let done = vuln_ids.iter().all(|id| {
                tasks.as_array().is_some_and(|arr| {
                    arr.iter().any(|t| {
                        t["taskId"].as_str() == Some(id.as_str())
                            && t["state"].as_str() == Some("completed")
                    })
                })
            });
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            osv_batch_calls.load(Ordering::SeqCst),
            2,
            "second batch must also share a single OSV querybatch request"
        );
        assert_eq!(llm_calls.load(Ordering::SeqCst), 2);
        let reports_after_vuln = core
            .call("reports.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        assert_eq!(
            reports_after_vuln["items"].as_array().unwrap().len(),
            3,
            "1 report from 0-vuln batch + 2 model-specific reports from vuln batch"
        );

        osv_server.abort();
        llm_server.abort();
    }

    #[tokio::test]
    async fn dependency_security_headless_fast_mode_preserves_osv_summary_table_with_submit_tool() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);
        std::fs::write(
            git_repo.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#,
        )
        .unwrap();
        git(&git_repo, &["add", "package-lock.json"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // Mock OSV returning 1 high vulnerability on lodash@4.17.20.
        let osv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let osv_addr = osv_listener.local_addr().unwrap();
        let osv_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = osv_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = if path == "/v1/querybatch" {
                        json!({ "results": [{ "vulns": [{ "id": "CVE-2021-23337" }] }] })
                            .to_string()
                    } else if path == "/v1/vulns/CVE-2021-23337" {
                        json!({
                            "id": "CVE-2021-23337",
                            "summary": "Command Injection in lodash",
                            "database_specific": { "severity": "HIGH" },
                            "affected": [{
                                "package": { "ecosystem": "npm", "name": "lodash" },
                                "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": "4.17.21" }] }]
                            }]
                        })
                        .to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let saw_fast_dep_prompt = Arc::new(AtomicBool::new(false));
        let saw_flag_bg = Arc::clone(&saw_fast_dep_prompt);
        let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let llm_addr = llm_listener.local_addr().unwrap();
        let llm_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = llm_listener.accept().await else {
                    break;
                };
                let saw = Arc::clone(&saw_flag_bg);
                tokio::spawn(async move {
                    let req_raw = read_http_request(&mut sock).await;
                    let body_idx = req_raw.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                    let parsed: Value =
                        serde_json::from_str(&req_raw[body_idx..]).unwrap_or(Value::Null);
                    let sys = parsed["messages"][0]["content"].as_str().unwrap_or("");
                    if sys.contains("submit_review_result") {
                        saw.store(true, Ordering::SeqCst);
                    }
                    let submit_args = json!({
                        "summary": "Verified reachable CVE-2021-23337 in lodash@4.17.20.",
                        "findings": [{
                            "severity": "high",
                            "confidence": 92,
                            "path": "package-lock.json",
                            "title": "Confirmed Reachable: lodash@4.17.20 (CVE-2021-23337)",
                            "evidence": "lodash 4.17.20 locked in package-lock.json",
                            "impact": "Command injection via template API",
                            "fix": "Upgrade lodash to >= 4.17.21"
                        }]
                    })
                    .to_string();
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_submit_1",
                                    "type": "function",
                                    "function": {
                                        "name": "submit_review_result",
                                        "arguments": submit_args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "prompt_tokens": 60, "completion_tokens": 40, "total_tokens": 100 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        creds
            .save(json!({
                "name": "FastDepProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{llm_addr}/v1"),
                    "model": "mock-fast-dep",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 4,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        )
        .with_osv_base_url(format!("http://{osv_addr}"));

        let out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id,
                repositories: vec![json!({ "repoId": repo_id })],
                intent: String::new(),
                profile_selector: Some("FastDepProfile".into()),
                model_override: None,
                skill_id: Some(BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string()),
                depth: ReviewDepth::Fast,
                trigger: "hook".into(),
                save_policy: ReportSavePolicy::Always,
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(15)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();

        assert!(saw_fast_dep_prompt.load(Ordering::SeqCst));
        assert_eq!(out.structured.findings.len(), 1);
        assert!(
            out.markdown.contains("CVE-2021-23337")
                && out.markdown.contains("4.17.21")
                && (out.markdown.contains("依赖漏洞汇总表")
                    || out.markdown.contains("Dependency Vulnerability Summary")),
            "Fast mode submit_review_result report must preserve authoritative OSV vulnerability summary table: {}",
            out.markdown
        );

        osv_server.abort();
        llm_server.abort();
    }

    #[tokio::test]
    async fn shared_batch_dependency_audit_groups_by_exclusions_and_hands_over_zero_vuln_claim() {
        let coord = SharedBatchDependencyAudit::new();
        let g1 = coord.group_for_exclusions(&["b/**".to_string(), "a/**".to_string()]);
        let g2 = coord.group_for_exclusions(&[
            "a/**".to_string(),
            "b/**".to_string(),
            "a/**".to_string(),
        ]);
        let g3 = coord.group_for_exclusions(&["c/**".to_string()]);
        assert!(Arc::ptr_eq(&g1, &g2));
        assert!(!Arc::ptr_eq(&g1, &g3));

        // Holder A acquires claim; Waiter B waits; Cancelled Waiter D aborts cleanly.
        let tok_a = CancellationToken::new();
        let tok_b = CancellationToken::new();
        let tok_d = CancellationToken::new();
        let claim_a = match g1.try_claim_zero_vuln_archive(&tok_a).await.unwrap() {
            ZeroVulnArchiveDecision::Claimed(c) => c,
            ZeroVulnArchiveDecision::AlreadyArchived(_) => {
                panic!("first caller must win archive claim")
            }
        };

        let g_b = Arc::clone(&g1);
        let tok_b_bg = tok_b.clone();
        let waiter_b =
            tokio::spawn(async move { g_b.try_claim_zero_vuln_archive(&tok_b_bg).await });

        let g_d = Arc::clone(&g1);
        let tok_d_bg = tok_d.clone();
        let waiter_d =
            tokio::spawn(async move { g_d.try_claim_zero_vuln_archive(&tok_d_bg).await });

        tokio::time::sleep(Duration::from_millis(20)).await;
        tok_d.cancel();
        let err_d = waiter_d
            .await
            .unwrap()
            .err()
            .expect("cancelled waiter must error");
        assert_eq!(err_d.code, "CANCELLED");

        // Drop Holder A without committing -> Waiter B must automatically take over!
        drop(claim_a);
        let claim_b = match waiter_b.await.unwrap().unwrap() {
            ZeroVulnArchiveDecision::Claimed(c) => c,
            ZeroVulnArchiveDecision::AlreadyArchived(_) => {
                panic!("waiter must inherit archive claim after holder drops uncommitted")
            }
        };
        claim_b.mark_archived(Some("rep-group-1".to_string()));

        // Subsequent callers see ARCHIVED with the exact group's reportId and skip duplicate archiving.
        let next = g1
            .try_claim_zero_vuln_archive(&CancellationToken::new())
            .await
            .unwrap();
        match next {
            ZeroVulnArchiveDecision::AlreadyArchived(rid) => {
                assert_eq!(rid.as_deref(), Some("rep-group-1"));
            }
            ZeroVulnArchiveDecision::Claimed(_) => {
                panic!("subsequent caller must observe AlreadyArchived")
            }
        }
    }

    #[tokio::test]
    async fn dependency_security_start_batch_isolates_distinct_profile_exclusions() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);
        std::fs::create_dir_all(git_repo.join("svc_a")).unwrap();
        std::fs::create_dir_all(git_repo.join("svc_b")).unwrap();
        std::fs::write(
            git_repo.join("svc_a/requirements.txt"),
            "requests==2.32.3\n",
        )
        .unwrap();
        std::fs::write(git_repo.join("svc_b/requirements.txt"), "flask==3.0.3\n").unwrap();
        git(
            &git_repo,
            &["add", "svc_a/requirements.txt", "svc_b/requirements.txt"],
        );

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let queried_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let osv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let osv_addr = osv_listener.local_addr().unwrap();
        let bodies_bg = Arc::clone(&queried_bodies);
        let osv_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = osv_listener.accept().await else {
                    break;
                };
                let bodies = Arc::clone(&bodies_bg);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    bodies.lock().unwrap().push(body_str);
                    let resp_body = json!({ "results": [{}] }).to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let profile_a = creds
            .save(json!({
                "name": "ExclProfileA",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "model": "model-a",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": ["svc_b/**"],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_b = creds
            .save(json!({
                "name": "ExclProfileB",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "model": "model-b",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": ["svc_a/**"],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let pid_a = profile_a["id"].as_str().unwrap().to_string();
        let pid_b = profile_b["id"].as_str().unwrap().to_string();

        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let review_events_cb = Arc::clone(&review_events);
        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Arc::new(
            Executor::new(
                core.clone(),
                Arc::clone(&creds),
                skills,
                Arc::new(move |v| review_events_cb.lock().unwrap().push(v)),
                Arc::new(|_| {}),
            )
            .with_osv_base_url(format!("http://{osv_addr}")),
        );

        // Two targets share Profile A's exclusions (`svc_b/**`) and one uses Profile B (`svc_a/**`).
        let created = executor
            .start_batch(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "distinct exclusions batch audit",
                "skillId": BUILTIN_DEPENDENCY_SECURITY_SKILL_ID,
                "targets": [
                    { "profileId": pid_a, "model": "model-a" },
                    { "profileId": pid_a, "model": "model-a-2" },
                    { "profileId": pid_b, "model": "model-b" }
                ]
            }))
            .unwrap();
        let task_ids: Vec<String> = created
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["taskId"].as_str().unwrap().to_string())
            .collect();
        for _ in 0..200 {
            let done = {
                let evs = review_events.lock().unwrap();
                task_ids.iter().all(|id| {
                    evs.iter().any(|e| {
                        e["taskId"].as_str() == Some(id.as_str())
                            && e["state"].as_str() == Some("completed")
                    })
                })
            };
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let bodies = queried_bodies.lock().unwrap().clone();
        assert_eq!(
            bodies.len(),
            2,
            "profiles with different exclusions must not share a single OSV scan (while same-exclusion targets deduplicate): {bodies:?}"
        );
        assert!(
            bodies
                .iter()
                .any(|b| b.contains("requests") && !b.contains("flask")),
            "Profile A must scan only svc_a (requests): {bodies:?}"
        );
        assert!(
            bodies
                .iter()
                .any(|b| b.contains("flask") && !b.contains("requests")),
            "Profile B must scan only svc_b (flask): {bodies:?}"
        );

        let reports = core
            .call("reports.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        assert_eq!(
            reports["items"].as_array().unwrap().len(),
            2,
            "each distinct exclusion scope must archive its own 0-vuln report"
        );

        // Verify the deduplicated Profile A sibling carries `sharedReportId` pointing to Profile A's
        // archived report, never Profile B's report.
        let events = review_events.lock().unwrap().clone();
        let final_for = |tid: &str| {
            events
                .iter()
                .rev()
                .find(|e| {
                    e["taskId"].as_str() == Some(tid) && e["state"].as_str() == Some("completed")
                })
                .cloned()
                .expect("completed event must exist")
        };
        let ev_a1 = final_for(&task_ids[0]);
        let ev_a2 = final_for(&task_ids[1]);
        let ev_b = final_for(&task_ids[2]);
        let rep_b = ev_b["reportId"]
            .as_str()
            .expect("group B must archive its own report");
        let (rep_a, shared_a) = match (ev_a1["reportId"].as_str(), ev_a2["reportId"].as_str()) {
            (Some(r1), None) => (r1, ev_a2["sharedReportId"].as_str()),
            (None, Some(r2)) => (r2, ev_a1["sharedReportId"].as_str()),
            other => panic!("expected exactly one archived report in group A, got {other:?}"),
        };
        assert_eq!(
            shared_a,
            Some(rep_a),
            "deduplicated sibling must reference its own exclusion group's reportId"
        );
        assert_ne!(rep_a, rep_b);

        osv_server.abort();
    }

    #[tokio::test]
    async fn resume_preserves_dependency_vuln_table_in_archived_report() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let _git_repo = init_staged_repo(&repo_dir);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // Mock LLM that returns a report without the vulnerability summary table, so we can
        // verify `resume` re-attaches `dependency_vuln_table` from `ReviewCheckpoint`.
        let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let llm_addr = llm_listener.local_addr().unwrap();
        let llm_server = tokio::spawn(async move {
            let (mut sock, _) = llm_listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let chunk = json!({
                "choices": [{
                    "delta": {
                        "content": "## 审查结论\n\n已核实 lodash 仅作为传递依赖存在。\n\n## 发现明细\n\n- 传递依赖待升级。\n\n<!-- collate-findings-v1 {\"summary\":\"1 个传递依赖漏洞\",\"findings\":[]} -->"
                    },
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            let body = sse_response(&[chunk.as_str()]);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let saved = creds
            .save(json!({
                "name": "ResumeDepTableProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{llm_addr}/v1"),
                    "model": "test-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved["id"].as_str().unwrap().to_string();

        let snaps_val = core
            .call(
                "snapshot.captureBatch",
                json!({
                    "workspaceId": ws_id,
                    "repositories": [{ "repoId": repo_id, "targetKind": "staged" }],
                }),
            )
            .await
            .unwrap();
        let snaps: Vec<Snapshot> = serde_json::from_value(snaps_val).unwrap();
        let snap_ids: Vec<String> = snaps.iter().map(|s| s.id.clone()).collect();
        let created = core
            .call(
                "reviews.create",
                json!({
                    "workspaceId": ws_id,
                    "snapshotIds": snap_ids,
                    "intent": "resume dependency vuln table",
                    "profileId": profile_id,
                    "policy": { "exclusions": [] },
                }),
            )
            .await
            .unwrap();
        let review_id = created["reviewId"].as_str().unwrap().to_string();
        core.call(
            "reviews.fail",
            json!({
                "reviewId": review_id,
                "error": collate_error("RATE_LIMITED", "provider.rateLimited", &[]),
            }),
        )
        .await
        .unwrap();

        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let review_events_cb = Arc::clone(&review_events);
        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(move |v| review_events_cb.lock().unwrap().push(v)),
            Arc::new(|_| {}),
        ));

        let expected_table = "## 依赖漏洞汇总表（OSV.dev 权威清单）\n\n| 包名 | 当前版本 | 漏洞编号 | 公告等级 | 本次变更引入 | 建议修复版本 | 所在锁文件 |\n| :--- | :--- | :--- | :---: | :---: | :--- | :--- |\n| `lodash` | `4.17.20` | `CVE-2021-23337` | HIGH | 是 | `4.17.21` | `repo:package-lock.json` |\n".to_string();
        executor.save_checkpoint(ReviewCheckpoint {
            saved_at: Instant::now(),
            task_id: review_id.clone(),
            workspace_id: ws_id.clone(),
            batch_id: None,
            profile_id: profile_id.clone(),
            model: "test-model".to_string(),
            repositories: vec![json!({ "repoId": repo_id })],
            snapshots: snaps,
            review_mode: ReviewMode::Staged,
            ai_locale: Locale::ZhCn,
            custom_skill: Some((
                BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string(),
                dependency_security_skill_name(Locale::ZhCn).to_string(),
                dependency_security_skill_prompt(Locale::ZhCn).to_string(),
            )),
            skill_resources: None,
            requirement: dependency_security_skill_prompt(Locale::ZhCn).to_string(),
            first_turn_json: "{}".to_string(),
            coverage: Coverage {
                complete: false,
                provided: Vec::new(),
                omitted: Vec::new(),
                limitations: Vec::new(),
            },
            review_target: json!({ "kind": "staged" }),
            repo_names: HashMap::from([(repo_id.clone(), "repo".to_string())]),
            repo_sources: HashMap::new(),
            total_scope_files: 1,
            total_excluded_files: 0,
            active_tools: Vec::new(),
            effective_max_tool_calls: Some(0),
            tools_enabled: false,
            diff_cache: Arc::new(Mutex::new(HashMap::new())),
            context_cache: HashMap::new(),
            messages: vec![
                ChatMessage::system("system".to_string()),
                ChatMessage::user("{}".to_string()),
            ],
            seen_tool_calls: HashSet::new(),
            fetched_diffs: HashSet::new(),
            read_files: HashMap::new(),
            limitations: Vec::new(),
            usage_total: Map::new(),
            total_calls: 0,
            elapsed_ms: 50,
            orchestration: None,
            orchestration_state: None,
            pending_batch: None,
            flags: ReviewLoopFlags::default(),
            dependency_audit_meta: Some(
                json!({ "vulnerabilityCount": 1, "shortCircuited": false }),
            ),
            dependency_vuln_table: Some(expected_table),
        });

        executor
            .resume(json!({ "taskId": review_id }))
            .await
            .unwrap();

        for _ in 0..200 {
            let done = review_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["taskId"] == review_id && e["state"] == "completed");
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let done_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == review_id && e["state"] == "completed")
            .cloned()
            .expect("resumed review must complete");
        let rep_id = done_ev["reportId"].as_str().unwrap();
        let rep = core
            .call("reports.get", json!({ "reportId": rep_id }))
            .await
            .unwrap();
        let md = rep["rawMarkdown"].as_str().unwrap();
        assert!(
            md.contains("依赖漏洞汇总表（OSV.dev 权威清单）") && md.contains("CVE-2021-23337"),
            "resumed report must retain dependency_vuln_table from checkpoint: {md}"
        );
        assert_eq!(
            rep["metadata"]["dependencyAudit"]["vulnerabilityCount"],
            json!(1)
        );

        llm_server.abort();
    }

    #[tokio::test]
    async fn headless_dependency_audit_errors_when_all_lockfiles_fail_to_parse() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);
        // Corrupt lockfile: 0 public packages extracted due to parse error.
        std::fs::write(git_repo.join("package-lock.json"), "{ invalid json").unwrap();
        git(&git_repo, &["add", "package-lock.json"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let saved = creds
            .save(json!({
                "name": "HeadlessBrokenLockProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "model": "test-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved["id"].as_str().unwrap().to_string();

        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Arc::new(
            Executor::new(
                core.clone(),
                Arc::clone(&creds),
                skills,
                Arc::new(|_| {}),
                Arc::new(|_| {}),
            )
            .with_osv_base_url("http://127.0.0.1:1".to_string()),
        );

        let err = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id,
                repositories: vec![json!({ "repoId": repo_id, "targetKind": "staged" })],
                intent: "hook gate broken lockfile".to_string(),
                profile_selector: Some(profile_id),
                model_override: None,
                skill_id: Some(BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string()),
                depth: ReviewDepth::Fast,
                trigger: "hook".to_string(),
                save_policy: ReportSavePolicy::FailOnly {
                    fail_on: FailOnThreshold::High,
                    min_confidence: 0,
                    touched_paths: None,
                },
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(10)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .expect_err(
                "broken lockfile with 0 queried packages must not silently pass headless gate",
            );
        assert_eq!(err.code, "DEPENDENCY_AUDIT_INCOMPLETE");
    }

    #[tokio::test]
    async fn desktop_dependency_review_attaches_authoritative_table_when_model_omits_it() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);
        std::fs::write(
            git_repo.join("package-lock.json"),
            json!({
                "lockfileVersion": 3,
                "packages": {
                    "": { "name": "demo" },
                    "node_modules/lodash": {
                        "version": "4.17.20",
                        "resolved": "https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        git(&git_repo, &["add", "package-lock.json"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // Mock OSV returning 1 vulnerability for lodash@4.17.20.
        let osv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let osv_addr = osv_listener.local_addr().unwrap();
        let osv_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = osv_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let first = req.lines().next().unwrap_or("");
                    let body = if first.contains("/v1/querybatch") {
                        json!({ "results": [{ "vulns": [{ "id": "GHSA-desk-0001" }] }] })
                            .to_string()
                    } else {
                        json!({
                            "id": "GHSA-desk-0001",
                            "aliases": ["CVE-2021-23337"],
                            "summary": "Command injection in lodash",
                            "database_specific": { "severity": "HIGH" },
                            "affected": [{
                                "package": { "ecosystem": "npm", "name": "lodash" },
                                "ranges": [{ "type": "SEMVER", "events": [{ "fixed": "4.17.21" }] }]
                            }]
                        })
                        .to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Mock LLM that omits the vulnerability summary table in Desktop Deep mode.
        let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let llm_addr = llm_listener.local_addr().unwrap();
        let llm_server = tokio::spawn(async move {
            let (mut sock, _) = llm_listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let chunk = json!({
                "choices": [{
                    "delta": {
                        "content": "## 审查结论\n\n核实 lodash 存在高危命令注入风险。\n\n## 发现明细\n\n- 升级 lodash 至 4.17.21。\n\n<!-- collate-findings-v1 {\"summary\":\"1 个高危依赖漏洞\",\"findings\":[]} -->"
                    },
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            let body = sse_response(&[chunk.as_str()]);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let saved = creds
            .save(json!({
                "name": "DesktopDepTableProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{llm_addr}/v1"),
                    "model": "test-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved["id"].as_str().unwrap().to_string();

        let review_events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let review_events_cb = Arc::clone(&review_events);
        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Arc::new(
            Executor::new(
                core.clone(),
                Arc::clone(&creds),
                skills,
                Arc::new(move |v| review_events_cb.lock().unwrap().push(v)),
                Arc::new(|_| {}),
            )
            .with_osv_base_url(format!("http://{osv_addr}")),
        );

        let started = executor
            .start(json!({
                "workspaceId": ws_id,
                "repositories": [{ "repoId": repo_id }],
                "intent": "desktop dependency review fallback table",
                "profileId": profile_id,
                "skillId": BUILTIN_DEPENDENCY_SECURITY_SKILL_ID,
            }))
            .unwrap();
        let task_id = started["taskId"].as_str().unwrap().to_string();

        for _ in 0..200 {
            let done = review_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["taskId"] == task_id && e["state"] == "completed");
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let done_ev = review_events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e["taskId"] == task_id && e["state"] == "completed")
            .cloned()
            .expect("desktop dependency review must complete");
        let rep_id = done_ev["reportId"].as_str().unwrap();
        let rep = core
            .call("reports.get", json!({ "reportId": rep_id }))
            .await
            .unwrap();
        let md = rep["rawMarkdown"].as_str().unwrap();
        assert!(
            md.contains("CVE-2021-23337")
                && md.contains("4.17.21")
                && (md.contains("依赖漏洞汇总表")
                    || md.contains("Dependency Vulnerability Summary")),
            "Desktop dependency review must attach authoritative OSV table when model omits it: {md}"
        );

        osv_server.abort();
        llm_server.abort();
    }

    #[tokio::test]
    async fn zero_vuln_complete_without_report_propagates_state_changed_error() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let _git_repo = init_staged_repo(&repo_dir);

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        let saved = creds
            .save(json!({
                "name": "ZeroVulnNoReportConflictProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "model": "test-model",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let profile_id = saved["id"].as_str().unwrap().to_string();

        let created = core
            .call(
                "reviews.create",
                json!({
                    "workspaceId": ws_id,
                    "mode": "codebase",
                    "targets": [{ "repoId": repo_id, "source": "working", "paths": [] }],
                    "profileId": profile_id,
                    "intent": "zero vuln completeWithoutReport conflict test",
                    "policy": { "exclusions": [] },
                }),
            )
            .await
            .unwrap();
        let review_id = created["reviewId"].as_str().unwrap().to_string();
        let version = created["version"].as_u64().unwrap();

        // Cancel the review in SQLite before completeWithoutReport runs, simulating a concurrent
        // cancellation / version mismatch that makes reviews.completeWithoutReport return STATE_CHANGED.
        core.call("reviews.cancel", json!({ "reviewId": review_id }))
            .await
            .unwrap();

        let skills = Arc::new(SkillStore::new(data_dir));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );
        let profile = executor.load_profile(&profile_id, None).await.unwrap();

        let running = Arc::new(RunningReview {
            task: Arc::new(Mutex::new(TaskSnapshot {
                task_id: review_id.clone(),
                workspace_id: ws_id.clone(),
                state: "running".to_string(),
                batch_id: None,
                profile_id: Some(profile.id.clone()),
                model: Some(profile.config.model.clone()),
                snapshot_ids: None,
                report_id: None,
                shared_report_id: None,
                review_id: Some(review_id.clone()),
                preview: None,
                progress: None,
                error: None,
                usage: None,
                tool_calls: None,
                elapsed_ms: None,
                resumable: None,
                orchestration: None,
            })),
            cancel: CancellationToken::new(),
            done_flag: Arc::new(AtomicBool::new(false)),
            done_notify: Arc::new(Notify::new()),
            review_id: Arc::new(Mutex::new(Some(review_id.clone()))),
        });

        let dep_audit = DependencyAuditResult {
            lockfiles: Vec::new(),
            skipped_lockfiles: Vec::new(),
            ecosystem_counts: std::collections::BTreeMap::new(),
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
            elapsed_ms: 1,
        };

        let err = executor
            .finish_zero_vuln_dependency_review(
                ZeroVulnFinishInput {
                    task_id: review_id.clone(),
                    batch_id: None,
                    repositories: vec![json!({ "repoId": repo_id })],
                    snapshots: Vec::new(),
                    profile,
                    created_review_id: review_id.clone(),
                    expected_version: version,
                    review_mode: ReviewMode::Codebase,
                    ai_locale: Locale::En,
                    custom_skill: None,
                    coverage: Coverage {
                        complete: false,
                        provided: Vec::new(),
                        omitted: Vec::new(),
                        limitations: Vec::new(),
                    },
                    review_target: Value::Null,
                    dep_audit,
                    started_at: Instant::now(),
                    depth: ReviewDepth::Fast,
                    trigger: "desktop".to_string(),
                    save_policy: ReportSavePolicy::Never,
                    batch_audit_group: None,
                    headless_out: None,
                },
                Arc::clone(&running),
            )
            .await
            .expect_err("reviews.completeWithoutReport failure must propagate instead of silently succeeding");
        assert_eq!(err.code, "STATE_CHANGED");
        assert_ne!(
            running.task.lock().unwrap().state,
            "completed",
            "in-memory task state must not be marked completed when DB update failed"
        );
        let inspected = core
            .call("reviews.inspect", json!({ "reviewId": review_id }))
            .await
            .unwrap();
        assert_eq!(inspected["state"].as_str(), Some("cancelled"));
    }

    #[tokio::test]
    async fn read_diff_rejects_omitted_large_snapshot_diff_with_content_limit() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_repo = init_staged_repo(&repo_dir);

        // Create a one-sided > 5 MiB staged change so snapshot.diff returns
        // before.text = Some(...) and after = { truncated: true, text: None }.
        let huge_after = format!("{}\ntail\n", "z".repeat(5 * 1024 * 1024 + 1024));
        std::fs::write(git_repo.join("huge_one_side.txt"), "small before\n").unwrap();
        git(&git_repo, &["add", "huge_one_side.txt"]);
        git(&git_repo, &["commit", "-m", "add small baseline"]);
        std::fs::write(git_repo.join("huge_one_side.txt"), &huge_after).unwrap();
        git(&git_repo, &["add", "huge_one_side.txt"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let opened = core
            .call("workspace.open", json!({ "path": repo_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();
        let batch = core
            .call(
                "snapshot.captureBatch",
                json!({ "workspaceId": ws_id, "repositories": [{ "repoId": repo_id }] }),
            )
            .await
            .unwrap();
        let snap: Snapshot = serde_json::from_value(batch[0].clone()).unwrap();
        let huge_file = snap
            .files
            .iter()
            .find(|f| f.display_path == "huge_one_side.txt")
            .unwrap()
            .clone();

        let profile: ProfileRecord = serde_json::from_value(json!({
            "id": "p1",
            "name": "test",
            "hasKey": false,
            "version": 1,
            "config": {
                "provider": "compatible",
                "baseUrl": "http://127.0.0.1:1/v1",
                "model": "test-model",
                "authMode": "none",
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 10,
                "timeoutSeconds": 10,
                "exclusions": [],
                "thinking": "default"
            }
        }))
        .unwrap();

        let runtime = ReviewRuntime {
            core: core.clone(),
            snapshots: vec![snap.clone()],
            profile,
            review_id: "r1".to_string(),
            review_mode: ReviewMode::Staged,
            ai_locale: Locale::En,
            allow_git_history: true,
            skill_resources: None,
            repo_names: HashMap::from([(snap.repo_id.clone(), "repo".to_string())]),
            repo_sources: HashMap::new(),
            calls: Arc::new(AtomicUsize::new(0)),
            fetched_diffs: Mutex::new(HashSet::new()),
            read_files: Mutex::new(HashMap::new()),
            limitations: Mutex::new(Vec::new()),
            diff_cache: Arc::new(Mutex::new(HashMap::new())),
            context_cache: Mutex::new(HashMap::new()),
        };

        let tool_call: ToolCall = serde_json::from_value(json!({
            "id": "call_1",
            "type": "function",
            "function": {
                "name": "read_diff",
                "arguments": json!({
                    "snapshotId": snap.id,
                    "pathKey": huge_file.path_key,
                })
                .to_string(),
            }
        }))
        .unwrap();

        let outcome = runtime
            .execute_readonly_tool_call(
                tool_call,
                Arc::new(Mutex::new(HashSet::new())),
                Arc::new(|_| {}),
                false,
            )
            .await;

        assert_eq!(outcome.status.as_deref(), Some("failed"));
        let parsed: Value = serde_json::from_str(&outcome.content).unwrap();
        assert_eq!(parsed["error"]["code"].as_str(), Some("CONTENT_LIMIT"));
        assert!(runtime.fetched_diffs.lock().unwrap().is_empty());
        assert_eq!(runtime.limitations.lock().unwrap().len(), 1);
    }

    #[test]
    fn truncate_patch_utf8_respects_limit_and_line_boundary() {
        let small = "diff --git a/a b/a\n+ok\n".to_string();
        let (out, truncated) = truncate_patch_utf8(small.clone(), 1024);
        assert!(!truncated);
        assert_eq!(out, small);

        let large = format!("header\n{}\n", "+你好世界\n".repeat(100));
        let (cut, truncated) = truncate_patch_utf8(large, 64);
        assert!(truncated);
        assert!(cut.len() <= 64);
        assert!(cut.ends_with('\n'));
    }

    #[tokio::test]
    async fn headless_codebase_review_on_plain_folder_emits_progress_and_archives_report() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let plain_dir = dir.path().join("plain-app");
        std::fs::create_dir_all(plain_dir.join("src")).unwrap();
        std::fs::write(
            plain_dir.join("src/main.rs"),
            "pub fn unsafe_eval(x: &str) { println!(\"{x}\"); }\n",
        )
        .unwrap();

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let resolved = core
            .call(
                "workspace.resolveForPath",
                json!({ "path": plain_dir.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = resolved["workspaceId"].as_str().unwrap().to_string();
        assert_eq!(resolved["kind"], "folder");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let saw_codebase_mode = Arc::new(AtomicBool::new(false));
        let saw_codebase_srv = Arc::clone(&saw_codebase_mode);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let flag = Arc::clone(&saw_codebase_srv);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    if req.contains("\\\"mode\\\":\\\"codebase\\\"")
                        || req.contains("\"mode\":\"codebase\"")
                    {
                        flag.store(true, Ordering::SeqCst);
                    }
                    let args = json!({
                        "summary": "Folder reviewed",
                        "findings": [{
                            "severity": "medium",
                            "confidence": 88,
                            "repo": "plain-app",
                            "path": "src/main.rs",
                            "startLine": 1,
                            "title": "Sample folder finding",
                            "evidence": "println",
                            "impact": "low",
                            "fix": "use tracing"
                        }]
                    })
                    .to_string();
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_cb_1",
                                    "type": "function",
                                    "function": {
                                        "name": "submit_review_result",
                                        "arguments": args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "total_tokens": 40 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        creds
            .save(json!({
                "name": "FolderCodebase",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-folder",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 10,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let progress_events = Arc::new(Mutex::new(Vec::<(f64, String)>::new()));
        let progress_sink = Arc::clone(&progress_events);

        let out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id.clone(),
                repositories: vec![json!({
                    "repoId": ws_id,
                    "targetKind": "workspace",
                    "source": "working",
                    "paths": [],
                })],
                intent: "Review plain folder".into(),
                profile_selector: Some("FolderCodebase".into()),
                model_override: None,
                skill_id: None,
                depth: ReviewDepth::Fast,
                trigger: "mcp".into(),
                save_policy: ReportSavePolicy::Always,
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(15)),
                persist_progress: true,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: Some(HeadlessProgressCallback(Arc::new(move |pct, msg| {
                    progress_sink.lock().unwrap().push((pct, msg));
                }))),
            })
            .await
            .unwrap();

        assert!(saw_codebase_mode.load(Ordering::SeqCst));
        assert_eq!(out.structured.findings.len(), 1);
        let report_id = out.report_id.expect("plain folder report must be saved");
        let stored = core
            .call("reports.get", json!({ "reportId": report_id }))
            .await
            .unwrap();
        assert_eq!(stored["workspaceId"], ws_id);
        assert_eq!(stored["trigger"], "mcp");
        assert!(
            progress_events.lock().unwrap().len() >= 2,
            "expected live progress callbacks during headless review"
        );

        server.abort();
    }

    #[tokio::test]
    async fn headless_multi_target_codebase_review_uses_deterministic_manifest_order_default_repo()
    {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let ws_dir = dir.path().join("multi-ws");
        let repo_z = ws_dir.join("zebra-repo");
        let repo_a = ws_dir.join("alpha-repo");
        std::fs::create_dir_all(&repo_z).unwrap();
        std::fs::create_dir_all(&repo_a).unwrap();
        for repo in [&repo_z, &repo_a] {
            let status = std::process::Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(repo)
                .status()
                .unwrap();
            assert!(status.success());
            let _ = std::process::Command::new("git")
                .args(["config", "user.name", "Test"])
                .current_dir(repo)
                .status();
            let _ = std::process::Command::new("git")
                .args(["config", "user.email", "test@example.com"])
                .current_dir(repo)
                .status();
            std::fs::write(repo.join("lib.rs"), "pub fn run() {}\n").unwrap();
            let _ = std::process::Command::new("git")
                .args(["add", "lib.rs"])
                .current_dir(repo)
                .status();
            let _ = std::process::Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(repo)
                .status();
        }

        let core = CoreHandle::open(&data_dir).unwrap();
        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));
        let resolved = core
            .call(
                "workspace.resolveForPath",
                json!({ "path": ws_dir.to_string_lossy() }),
            )
            .await
            .unwrap();
        let ws_id = resolved["workspaceId"].as_str().unwrap().to_string();
        let repos = resolved["repositories"].as_array().unwrap();
        let zebra_id = repos
            .iter()
            .find(|r| r["displayName"].as_str() == Some("zebra-repo"))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let alpha_id = repos
            .iter()
            .find(|r| r["displayName"].as_str() == Some("alpha-repo"))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _req = read_http_request(&mut sock).await;
                    // 故意省略 finding 的 `repo` 字段，验证默认归属严格按 manifest 首个目标（zebra-repo）决定。
                    let args = json!({
                        "summary": "Multi-repo codebase reviewed",
                        "findings": [{
                            "severity": "medium",
                            "confidence": 90,
                            "path": "lib.rs",
                            "startLine": 1,
                            "title": "Missing repo field finding",
                            "evidence": "pub fn run()",
                            "impact": "low",
                            "fix": "document it"
                        }]
                    })
                    .to_string();
                    let payload = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_cb_multi_1",
                                    "type": "function",
                                    "function": {
                                        "name": "submit_review_result",
                                        "arguments": args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "total_tokens": 35 }
                    })
                    .to_string();
                    let resp = sse_response(&[&payload]);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        creds
            .save(json!({
                "name": "MultiCodebase",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-multi",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 10,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            skills,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        // 显式把 zebra-repo 放在 targets 首位（字母序在 alpha-repo 之后），验证严格按 manifest 顺序归属而非 HashMap 随机顺序。
        let out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id,
                repositories: vec![
                    json!({
                        "repoId": zebra_id,
                        "targetKind": "repository",
                        "source": "working",
                        "paths": [],
                    }),
                    json!({
                        "repoId": alpha_id,
                        "targetKind": "repository",
                        "source": "working",
                        "paths": [],
                    }),
                ],
                intent: "Review multi-repo codebase".into(),
                profile_selector: Some("MultiCodebase".into()),
                model_override: None,
                skill_id: None,
                depth: ReviewDepth::Fast,
                trigger: "mcp".into(),
                save_policy: ReportSavePolicy::Always,
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(15)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();

        assert_eq!(out.structured.findings.len(), 1);
        assert_eq!(
            out.structured.findings[0].repo, "zebra-repo",
            "omitted finding repo must deterministically fall back to first manifest target"
        );

        server.abort();
    }

    #[tokio::test]
    async fn headless_review_wires_git_history_and_skill_file_tools_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let ws_dir = tmp.path().join("ws");
        let repo_dir = ws_dir.join("app");
        std::fs::create_dir_all(&repo_dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&repo_dir)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "Tester"]);
        run_git(&["config", "user.email", "tester@example.invalid"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(
            repo_dir.join("auth.ts"),
            "export function login() { return true; }\n",
        )
        .unwrap();
        run_git(&["add", "auth.ts"]);
        run_git(&["commit", "-m", "init auth"]);
        let c1 = run_git(&["rev-parse", "HEAD"]);
        std::fs::write(
            repo_dir.join("auth.ts"),
            "export function login(token: string) { return token.length > 0; }\n",
        )
        .unwrap();
        run_git(&["add", "auth.ts"]);

        let core = CoreHandle::open(&data_dir).unwrap();
        let opened = core
            .call("workspace.open", json!({ "path": ws_dir }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let repo_id = repos[0]["id"].as_str().unwrap().to_string();

        // Install a multi-file skill with rules/auth-check.md
        let skill_src = tmp.path().join("my-skill");
        std::fs::create_dir_all(skill_src.join("rules")).unwrap();
        std::fs::write(
            skill_src.join("SKILL.md"),
            "---\nname: Auth Guide\ndescription: Checks auth\n---\n\nConsult rules/auth-check.md.\n",
        )
        .unwrap();
        std::fs::write(
            skill_src.join("rules/auth-check.md"),
            "# Auth Rule\nAlways verify token signature.\n",
        )
        .unwrap();
        let skills = Arc::new(SkillStore::new(data_dir.clone()));
        let installed = skills
            .import(
                "folder",
                Some(skill_src.to_string_lossy().as_ref()),
                None,
                None,
            )
            .await
            .unwrap();

        let creds = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_dir.join("secrets")),
        ));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let req_count = Arc::new(AtomicUsize::new(0));
        let seen_tool_results = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_first_body = Arc::new(Mutex::new(String::new()));
        let repo_id_srv = repo_id.clone();
        let c1_srv = c1.clone();
        let req_count_srv = Arc::clone(&req_count);
        let seen_results_srv = Arc::clone(&seen_tool_results);
        let seen_first_srv = Arc::clone(&seen_first_body);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let step = req_count_srv.fetch_add(1, Ordering::SeqCst);
                let repo_id_c = repo_id_srv.clone();
                let c1_c = c1_srv.clone();
                let seen_results_c = Arc::clone(&seen_results_srv);
                let seen_first_c = Arc::clone(&seen_first_srv);
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    if step == 0 {
                        *seen_first_c.lock().unwrap() = body.to_string();
                        let parsed: Value = serde_json::from_str(body).unwrap();
                        let user_msg = parsed["messages"][1]["content"].as_str().unwrap();
                        let user_json: Value = serde_json::from_str(user_msg).unwrap();
                        let path_key = user_json["snapshots"][0]["files"][0]["pathKey"]
                            .as_str()
                            .unwrap()
                            .to_string();
                        let payload = json!({
                            "choices": [{
                                "delta": {
                                    "tool_calls": [
                                        {
                                            "index": 0,
                                            "id": "call_skill_list",
                                            "type": "function",
                                            "function": {
                                                "name": "list_skill_files",
                                                "arguments": "{}"
                                            }
                                        },
                                        {
                                            "index": 1,
                                            "id": "call_skill_read",
                                            "type": "function",
                                            "function": {
                                                "name": "read_skill_file",
                                                "arguments": json!({ "path": "rules/auth-check.md" }).to_string()
                                            }
                                        },
                                        {
                                            "index": 2,
                                            "id": "call_git_log",
                                            "type": "function",
                                            "function": {
                                                "name": "git_log",
                                                "arguments": json!({ "repoId": repo_id_c, "limit": 5 }).to_string()
                                            }
                                        },
                                        {
                                            "index": 3,
                                            "id": "call_git_blame",
                                            "type": "function",
                                            "function": {
                                                "name": "git_blame",
                                                "arguments": json!({ "repoId": repo_id_c, "pathKey": path_key, "startLine": 1, "endLine": 5 }).to_string()
                                            }
                                        },
                                        {
                                            "index": 4,
                                            "id": "call_git_show",
                                            "type": "function",
                                            "function": {
                                                "name": "git_show",
                                                "arguments": json!({ "repoId": repo_id_c, "commitOid": &c1_c[..8] }).to_string()
                                            }
                                        }
                                    ]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": { "total_tokens": 50 }
                        })
                        .to_string();
                        let resp = sse_response(&[&payload]);
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let parsed: Value = serde_json::from_str(body).unwrap();
                        let mut captured = Vec::new();
                        for msg in parsed["messages"].as_array().unwrap() {
                            if msg["role"] == "tool"
                                && let Some(c) = msg["content"].as_str()
                            {
                                captured.push(c.to_string());
                            }
                        }
                        *seen_results_c.lock().unwrap() = captured;
                        let args = json!({
                            "summary": "Verified with skill rules and git history",
                            "findings": []
                        })
                        .to_string();
                        let payload = json!({
                            "choices": [{
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_submit",
                                        "type": "function",
                                        "function": {
                                            "name": "submit_review_result",
                                            "arguments": args
                                        }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": { "total_tokens": 30 }
                        })
                        .to_string();
                        let resp = sse_response(&[&payload]);
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        creds
            .save(json!({
                "name": "SkillGitMock",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-skill-git",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 20,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();

        let executor = Executor::new(
            core.clone(),
            Arc::clone(&creds),
            Arc::clone(&skills),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let out = executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: ws_id,
                repositories: vec![json!({ "repoId": repo_id })],
                intent: "Verify skill files + git history".into(),
                profile_selector: Some("SkillGitMock".into()),
                model_override: None,
                skill_id: Some(installed.id.clone()),
                depth: ReviewDepth::Fast,
                trigger: "cli".into(),
                save_policy: ReportSavePolicy::Never,
                extra_exclusions: Vec::new(),
                timeout: Some(Duration::from_secs(15)),
                persist_progress: false,
                existing_review_id: None,
                cancel: None,
                skip_empty_repos: false,
                context_repo_ids: None,
                on_progress: None,
            })
            .await
            .unwrap();
        assert_eq!(
            out.structured.summary,
            "Verified with skill rules and git history"
        );

        // Verify first-turn payload advertised skillFiles and all 5 new tools
        let first_body: Value = serde_json::from_str(&seen_first_body.lock().unwrap()).unwrap();
        let tool_names: HashSet<&str> = first_body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for expected in [
            "list_skill_files",
            "read_skill_file",
            "git_log",
            "git_blame",
            "git_show",
        ] {
            assert!(
                tool_names.contains(expected),
                "missing expected tool {expected} in {tool_names:?}"
            );
        }
        let first_user = first_body["messages"][1]["content"].as_str().unwrap();
        assert!(first_user.contains("rules/auth-check.md"));

        // Verify all 5 tool executions succeeded with real contents
        let results = seen_tool_results.lock().unwrap().clone();
        assert_eq!(results.len(), 5);
        assert!(results[0].contains("rules/auth-check.md"));
        assert!(results[1].contains("Always verify token signature."));
        assert!(results[2].contains("init auth"));
        assert!(results[3].contains(&c1));
        assert!(results[4].contains("return true;"));

        server.abort();
    }
}
