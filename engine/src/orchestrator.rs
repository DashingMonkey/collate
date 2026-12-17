use crate::{
    i18n::{Locale, ai_t, collate_error, desktop_t, desktop_t_params},
    prompts::{
        ReviewMode, SubagentAssignment, subagent_first_user_message,
        subagent_system_prompt_with_options, tool_arg_error_hint,
    },
    provider::{
        ChatMessage, CompleteOptions, ProfileConfig, RequestGate, RequestPriority,
        RetryNoticeCallback, ToolCall, ToolDefinition, WaitNotice, WaitNoticeCallback, complete,
        contains_leaked_tool_markup, context_soft_limit_bytes, context_soft_limit_tokens,
        estimate_request_bytes, extract_prompt_tokens,
    },
};
use collate_core::error::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub const MAX_TOTAL_SUBAGENTS: usize = 8;
pub const MAX_SUBAGENT_SOFT_ROUNDS: usize = 120;
const MAX_CONSECUTIVE_INVALID_TOOL_ROUNDS: usize = 3;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLane {
    pub id: String,
    pub name: String,
    pub role: String,
    pub kind: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolEvent {
    pub id: String,
    pub lane_id: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewOrchestrationState {
    pub mode: String,
    pub started_at: u64,
    pub updated_at: u64,
    pub phases: Vec<Value>,
    pub lanes: Vec<AgentLane>,
    pub tools: Vec<AgentToolEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportOrchestrationLaneMeta {
    pub id: String,
    pub name: String,
    pub role: String,
    pub kind: String,
    pub status: String,
    pub files_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportOrchestrationMeta {
    pub mode: String,
    pub duration_ms: u64,
    pub specialist_count: usize,
    pub lanes: Vec<ReportOrchestrationLaneMeta>,
}

#[derive(Debug, Clone)]
pub struct ToolExecutionOutcome {
    pub content: String,
    pub valid: bool,
    pub duplicate: bool,
    pub protocol_error: Option<AppError>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub file_path: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SpawnSubagentParams {
    pub name: String,
    pub role: Option<String>,
    pub focus: String,
    pub target_repos: Option<Vec<String>>,
    pub target_paths: Option<Vec<String>>,
}

pub fn parse_spawn_subagent_args(raw: &str) -> Result<SpawnSubagentParams, String> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|_| "arguments must be valid JSON".to_string())?;
    let Some(obj) = parsed.as_object() else {
        return Err("arguments must be a JSON object".to_string());
    };
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 60)
        .ok_or_else(|| "name: must be a non-empty string (<= 60 chars)".to_string())?
        .to_string();

    let role = match obj.get("role") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= 60)
                .ok_or_else(|| "role: must be a non-empty string (<= 60 chars)".to_string())?;
            Some(s.to_string())
        }
    };

    let focus = obj
        .get("focus")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 1200)
        .ok_or_else(|| "focus: must be a non-empty string (<= 1200 chars)".to_string())?
        .to_string();

    let target_repos = parse_opt_string_array(obj.get("targetRepos"), "targetRepos", 20, 120)?;
    let target_paths = parse_opt_string_array(obj.get("targetPaths"), "targetPaths", 30, 300)?;

    Ok(SpawnSubagentParams {
        name,
        role,
        focus,
        target_repos,
        target_paths,
    })
}

fn parse_opt_string_array(
    val: Option<&Value>,
    field: &str,
    max_items: usize,
    max_len: usize,
) -> Result<Option<Vec<String>>, String> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let Some(arr) = v.as_array() else {
        return Err(format!("{field}: must be an array of strings"));
    };
    if arr.len() > max_items {
        return Err(format!("{field}: at most {max_items} items allowed"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= max_len)
            .ok_or_else(|| {
                format!("{field}: items must be non-empty strings (<= {max_len} chars)")
            })?;
        out.push(s.to_string());
    }
    Ok(Some(out))
}

/// 子代理与主代理一致：配置为 0 时禁用工具（Some(0)），否则 None（不设人工次数硬上限）。
pub fn compute_subagent_tool_budget(effective_lead_budget: Option<usize>) -> Option<usize> {
    match effective_lead_budget {
        Some(0) => Some(0),
        _ => None,
    }
}

/// 触发整批熔断暂停的错误类别：
/// - `CANCELLED`：用户手动停止或同批其他车道触发熔断；
/// - `AUTH_REQUIRED`：鉴权失败是全局配置问题，继续跑队列只会重复报错；
/// - `RATE_LIMITED`：瞬时并发限流已在 `complete()` 内经 AIMD 降档 + 共享冷却 + 3 次重试吸收；
///   走到这里说明属于硬配额耗尽、长冷却（>60s）或连续重试耗尽，应立即熔断整批并保留断点，
///   禁止再唤醒后续排队子代理继续撞墙。
fn is_batch_abort_error(err: &AppError, cancel: &CancellationToken) -> bool {
    if cancel.is_cancelled() {
        return true;
    }
    matches!(
        err.code.as_str(),
        "CANCELLED" | "AUTH_REQUIRED" | "RATE_LIMITED"
    )
}

/// 子代理单车道内存级断点：保存上一轮完整消息边界与工具去重集，
/// 支持 429 熔断或手动停止后原地续跑，不丢失已读文件与上下文。
#[derive(Debug, Clone)]
pub struct SubagentResumeState {
    pub params: SpawnSubagentParams,
    pub lane_id: String,
    pub lane_role: String,
    pub messages: Vec<ChatMessage>,
    pub seen_calls: HashSet<String>,
    pub rounds: usize,
    pub sub_calls: usize,
    pub consecutive_invalid_rounds: usize,
    pub consecutive_duplicate_rounds: usize,
    pub budget_notice_rounds: usize,
    pub wrap_up_prompted: bool,
    pub leaked_markup_retried: bool,
    pub loop_guard_triggered: bool,
    pub soft_round_limit_reached: bool,
    pub context_soft_limit_reached: bool,
    pub last_prompt_tokens: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum BatchSlotState {
    Done(ToolExecutionOutcome),
    Pending {
        params: SpawnSubagentParams,
        lane_id: String,
        lane_role: String,
    },
    Paused(SubagentResumeState),
}

/// 整批子代理执行中途被 429 熔断或手动停止时保存的批次快照。
#[derive(Debug, Clone)]
pub struct PendingSubagentBatch {
    pub slots: Vec<BatchSlotState>,
}

/// 批次熔断中断返回值：携带触发错误与可原地恢复的批次快照。
#[derive(Debug)]
pub struct BatchAbort {
    pub error: AppError,
    pub pending: PendingSubagentBatch,
}

/// 本轮是否应拒绝模型返回的工具调用。主车道与子代理共用同一判定，
/// 避免 `allow_tools` 已禁用而逐条执行仍放行的漏洞。
pub fn tool_calls_blocked(
    leaked_markup_retried: bool,
    loop_guard_triggered: bool,
    soft_round_limit_reached: bool,
    context_soft_limit_reached: bool,
    exceeded_budget: bool,
) -> bool {
    leaked_markup_retried
        || loop_guard_triggered
        || soft_round_limit_reached
        || context_soft_limit_reached
        || exceeded_budget
}

/// 被拒绝的工具调用回填哪种提示；与 `tool_calls_blocked` 的优先级保持一致。
pub fn blocked_tool_notice_key(
    loop_guard_triggered: bool,
    soft_round_limit_reached: bool,
    context_soft_limit_reached: bool,
) -> &'static str {
    if loop_guard_triggered {
        "reportAudit.loopGuardNotice"
    } else if soft_round_limit_reached {
        "reportAudit.roundLimitNotice"
    } else if context_soft_limit_reached {
        "reportAudit.contextBudgetNotice"
    } else {
        "reportAudit.leakedMarkupRetryPrompt"
    }
}

pub type ToolExecFn = Arc<
    dyn Fn(
            ToolCall,
            Arc<Mutex<HashSet<String>>>,
            Arc<dyn Fn(String) + Send + Sync>,
        ) -> Pin<Box<dyn Future<Output = ToolExecutionOutcome> + Send>>
        + Send
        + Sync,
>;

pub type UsageCallback = Arc<dyn Fn(Map<String, Value>) + Send + Sync>;
pub type ToolCountCallback = Arc<dyn Fn(usize) + Send + Sync>;
pub type ProgressCallback = Arc<dyn Fn(String, ReviewOrchestrationState) + Send + Sync>;

pub struct SubagentCoordinatorOptions {
    pub mode: ReviewMode,
    pub profile_config: ProfileConfig,
    pub api_key: String,
    pub ai_locale: Locale,
    pub requirement: String,
    pub first_turn_json: String,
    pub readonly_tools: Vec<ToolDefinition>,
    pub effective_lead_budget: Option<usize>,
    pub cancel: CancellationToken,
    pub execute_tool_call: ToolExecFn,
    pub on_usage: UsageCallback,
    pub on_tool_call_count: ToolCountCallback,
    pub on_progress: ProgressCallback,
    pub max_soft_rounds: Option<usize>,
    pub max_concurrent_subagents: usize,
    pub request_gate: Option<RequestGate>,
}

struct SharedState {
    started_at: u64,
    lanes: Vec<AgentLane>,
    tools: Vec<AgentToolEvent>,
    limitations: Vec<String>,
    has_lead_lane: bool,
    subagent_seq: usize,
    subagent_quota_used: usize,
    tool_event_seq: usize,
    last_emit_at: u64,
    current_progress: String,
}

/// 内存级编排断点快照：用于在失败或手动停止后原样恢复子代理车道与进度。
#[derive(Debug, Clone)]
pub struct OrchestrationCheckpoint {
    lanes: Vec<AgentLane>,
    tools: Vec<AgentToolEvent>,
    limitations: Vec<String>,
    has_lead_lane: bool,
    subagent_seq: usize,
    subagent_quota_used: usize,
    tool_event_seq: usize,
    current_progress: String,
}

impl OrchestrationCheckpoint {
    pub fn to_state(&self, elapsed_ms: u64) -> Option<ReviewOrchestrationState> {
        if !self.has_lead_lane {
            return None;
        }
        let now = now_ms();
        let tail_start = self.tools.len().saturating_sub(40);
        Some(ReviewOrchestrationState {
            mode: "multi".to_string(),
            started_at: now.saturating_sub(elapsed_ms),
            updated_at: now,
            phases: Vec::new(),
            lanes: self.lanes.clone(),
            tools: self.tools[tail_start..].to_vec(),
        })
    }
}

impl SharedState {
    fn ensure_lead_lane(&mut self) {
        if self.has_lead_lane {
            return;
        }
        self.has_lead_lane = true;
        self.lanes.push(AgentLane {
            id: "lead".to_string(),
            name: desktop_t("executor.multiAgentLeadName"),
            role: desktop_t("executor.multiAgentLeadRole"),
            kind: "lead".to_string(),
            status: "running".to_string(),
            detail: Some(desktop_t("executor.subagentLeadDelegating")),
            files: Vec::new(),
            findings: None,
            result: None,
            started_at: Some(self.started_at),
            ended_at: None,
        });
    }

    fn snapshot(&self) -> ReviewOrchestrationState {
        let tail_start = self.tools.len().saturating_sub(40);
        ReviewOrchestrationState {
            mode: "multi".to_string(),
            started_at: self.started_at,
            updated_at: now_ms(),
            phases: Vec::new(),
            lanes: self.lanes.clone(),
            tools: self.tools[tail_start..].to_vec(),
        }
    }

    fn count_sub_done(&self) -> (usize, usize) {
        let mut total = 0;
        let mut done = 0;
        for l in &self.lanes {
            if l.kind == "sub" {
                total += 1;
                if l.status == "done" || l.status == "failed" {
                    done += 1;
                }
            }
        }
        (done, total)
    }
}

/// 主 Agent 按需派发子代理的运行时协调器。
pub struct SubagentCoordinator {
    opts: Arc<SubagentCoordinatorOptions>,
    state: Arc<Mutex<SharedState>>,
}

impl SubagentCoordinator {
    pub fn new(opts: SubagentCoordinatorOptions) -> Self {
        Self {
            opts: Arc::new(opts),
            state: Arc::new(Mutex::new(SharedState {
                started_at: now_ms(),
                lanes: Vec::new(),
                tools: Vec::new(),
                limitations: Vec::new(),
                has_lead_lane: false,
                subagent_seq: 0,
                subagent_quota_used: 0,
                tool_event_seq: 0,
                last_emit_at: 0,
                current_progress: String::new(),
            })),
        }
    }

    pub fn from_checkpoint(
        opts: SubagentCoordinatorOptions,
        checkpoint: OrchestrationCheckpoint,
        elapsed_ms: u64,
    ) -> Self {
        Self {
            opts: Arc::new(opts),
            state: Arc::new(Mutex::new(SharedState {
                started_at: now_ms().saturating_sub(elapsed_ms),
                lanes: checkpoint.lanes,
                tools: checkpoint.tools,
                limitations: checkpoint.limitations,
                has_lead_lane: checkpoint.has_lead_lane,
                subagent_seq: checkpoint.subagent_seq,
                subagent_quota_used: checkpoint.subagent_quota_used,
                tool_event_seq: checkpoint.tool_event_seq,
                last_emit_at: 0,
                current_progress: checkpoint.current_progress,
            })),
        }
    }

    pub fn export_checkpoint(&self) -> OrchestrationCheckpoint {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        OrchestrationCheckpoint {
            lanes: guard.lanes.clone(),
            tools: guard.tools.clone(),
            limitations: guard.limitations.clone(),
            has_lead_lane: guard.has_lead_lane,
            subagent_seq: guard.subagent_seq,
            subagent_quota_used: guard.subagent_quota_used,
            tool_event_seq: guard.tool_event_seq,
            current_progress: guard.current_progress.clone(),
        }
    }

    pub fn get_limitations(&self) -> Vec<String> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.subagent_seq == 0 {
            return Vec::new();
        }
        let sub_lanes: Vec<&AgentLane> = guard.lanes.iter().filter(|l| l.kind == "sub").collect();
        let succeeded = sub_lanes.iter().filter(|l| l.status == "done").count();
        let failed = sub_lanes.iter().filter(|l| l.status == "failed").count();
        let total_s = sub_lanes.len().to_string();
        let succ_s = succeeded.to_string();
        let fail_s = failed.to_string();
        let mut out = vec![ai_t(
            "desktop",
            "reportAudit.limitationSubagentsSummary",
            &[
                ("total", &total_s),
                ("succeeded", &succ_s),
                ("failed", &fail_s),
            ],
            self.opts.ai_locale,
        )];
        out.extend(guard.limitations.clone());
        out
    }

    fn emit_state(
        state: &Arc<Mutex<SharedState>>,
        on_progress: &ProgressCallback,
        immediate: bool,
        next_progress: Option<String>,
    ) {
        let payload = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.has_lead_lane {
                return;
            }
            if let Some(p) = next_progress {
                guard.current_progress = p;
            }
            let now = now_ms();
            if !immediate && now.saturating_sub(guard.last_emit_at) < 90 {
                return;
            }
            guard.last_emit_at = now;
            (guard.current_progress.clone(), guard.snapshot())
        };
        (on_progress)(payload.0, payload.1);
    }

    pub fn set_lead_detail(&self, detail: &str) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.has_lead_lane {
                return;
            }
            if let Some(lead) = guard.lanes.iter_mut().find(|l| l.kind == "lead") {
                lead.detail = Some(detail.to_string());
            }
        }
        Self::emit_state(
            &self.state,
            &self.opts.on_progress,
            true,
            Some(detail.to_string()),
        );
    }

    pub fn build_report_meta(&self) -> Option<ReportOrchestrationMeta> {
        let meta = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.subagent_seq == 0 || !guard.has_lead_lane {
                return None;
            }
            let now = now_ms();
            if let Some(lead) = guard.lanes.iter_mut().find(|l| l.kind == "lead") {
                lead.status = "done".to_string();
                lead.ended_at = Some(now);
                lead.detail = Some(desktop_t("executor.multiAgentLeadDone"));
            }
            let sub_lanes: Vec<ReportOrchestrationLaneMeta> = guard
                .lanes
                .iter()
                .filter(|l| l.kind == "sub")
                .map(|l| ReportOrchestrationLaneMeta {
                    id: l.id.clone(),
                    name: l.name.clone(),
                    role: l.role.clone(),
                    kind: l.kind.clone(),
                    status: l.status.clone(),
                    files_count: l.files.len(),
                    findings: l.findings,
                    duration_ms: l
                        .started_at
                        .zip(l.ended_at)
                        .map(|(s, e)| e.saturating_sub(s)),
                    summary: l.result.clone(),
                })
                .collect();
            ReportOrchestrationMeta {
                mode: "multi".to_string(),
                duration_ms: now.saturating_sub(guard.started_at),
                specialist_count: sub_lanes.len(),
                lanes: sub_lanes,
            }
        };
        Self::emit_state(&self.state, &self.opts.on_progress, true, None);
        Some(meta)
    }

    /// 并发执行主代理单轮发出的全部 spawn_subagent 调用，返回与入参顺序一一对应的工具结果。
    /// 若遇 429 熔断、鉴权失败或手动停止，则立即停止拉起后续排队子代理并返回可原地续跑的批次断点。
    pub async fn spawn_batch(
        &self,
        tool_calls: &[ToolCall],
    ) -> Result<Vec<ToolExecutionOutcome>, Box<BatchAbort>> {
        let max_conc = self.opts.max_concurrent_subagents.min(MAX_TOTAL_SUBAGENTS);
        let mut slots = Vec::with_capacity(tool_calls.len());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for tc in tool_calls {
                match parse_spawn_subagent_args(&tc.function.arguments) {
                    Err(detail) => {
                        slots.push(BatchSlotState::Done(ToolExecutionOutcome {
                            valid: false,
                            duplicate: false,
                            protocol_error: Some(collate_error(
                                "PROVIDER_PROTOCOL_ERROR",
                                "executor.invalidSubagentToolArgs",
                                &[],
                            )),
                            content: json!({
                                "error": {
                                    "code": "INVALID_ARGUMENT",
                                    "message": tool_arg_error_hint(
                                        "spawn_subagent",
                                        self.opts.mode,
                                        &detail,
                                        self.opts.ai_locale,
                                    )
                                }
                            })
                            .to_string(),
                            kind: Some("search".to_string()),
                            title: Some("spawn_subagent".to_string()),
                            file_path: None,
                            status: Some("failed".to_string()),
                        }));
                    }
                    Ok(params) => {
                        if max_conc == 0 {
                            slots.push(BatchSlotState::Done(ToolExecutionOutcome {
                                valid: true,
                                duplicate: false,
                                protocol_error: None,
                                content: json!({
                                    "notice": ai_t(
                                        "desktop",
                                        "reportAudit.subagentDisabledNotice",
                                        &[],
                                        self.opts.ai_locale,
                                    )
                                })
                                .to_string(),
                                kind: Some("search".to_string()),
                                title: Some(format!("spawn_subagent {}", params.name)),
                                file_path: None,
                                status: Some("completed".to_string()),
                            }));
                        } else if guard.subagent_quota_used >= MAX_TOTAL_SUBAGENTS {
                            let limit_s = MAX_TOTAL_SUBAGENTS.to_string();
                            slots.push(BatchSlotState::Done(ToolExecutionOutcome {
                                valid: true,
                                duplicate: false,
                                protocol_error: None,
                                content: json!({
                                    "notice": ai_t(
                                        "desktop",
                                        "reportAudit.subagentLimitNotice",
                                        &[("limit", &limit_s)],
                                        self.opts.ai_locale,
                                    )
                                })
                                .to_string(),
                                kind: Some("search".to_string()),
                                title: Some(format!("spawn_subagent {}", params.name)),
                                file_path: None,
                                status: Some("completed".to_string()),
                            }));
                        } else {
                            guard.ensure_lead_lane();
                            guard.subagent_seq += 1;
                            guard.subagent_quota_used += 1;
                            let lane_id = format!("sub-{}", guard.subagent_seq);
                            let lane_role = params
                                .role
                                .clone()
                                .unwrap_or_else(|| desktop_t("executor.subagentFallback"));
                            // 所有新派发车道一律先入队为 idle，严格由 FIFO 调度器拿到并发槽位后才切换为 running，
                            // 彻底杜绝并发数=1 时因 Tokio 抢锁乱序同时出现两条 running 车道的竞态问题。
                            guard.lanes.push(AgentLane {
                                id: lane_id.clone(),
                                name: params.name.clone(),
                                role: lane_role.clone(),
                                kind: "sub".to_string(),
                                status: "idle".to_string(),
                                detail: Some(desktop_t("executor.subagentLaneQueued")),
                                files: Vec::new(),
                                findings: None,
                                result: None,
                                started_at: None,
                                ended_at: None,
                            });
                            slots.push(BatchSlotState::Pending {
                                params,
                                lane_id,
                                lane_role,
                            });
                        }
                    }
                }
            }
        }

        self.run_prepared_batch(slots).await
    }

    /// 从 429 熔断或手动停止保存的批次断点原地续跑未完成子代理（已完成车道直接复用结果，不重跑）。
    pub async fn resume_batch(
        &self,
        pending: PendingSubagentBatch,
    ) -> Result<Vec<ToolExecutionOutcome>, Box<BatchAbort>> {
        self.run_prepared_batch(pending.slots).await
    }

    async fn run_prepared_batch(
        &self,
        mut slots: Vec<BatchSlotState>,
    ) -> Result<Vec<ToolExecutionOutcome>, Box<BatchAbort>> {
        let sub_budget = compute_subagent_tool_budget(self.opts.effective_lead_budget);
        let max_conc = self.opts.max_concurrent_subagents.min(MAX_TOTAL_SUBAGENTS);

        // 用户在暂停后把最大并发数改为 0：保留已完成子代理结果，其余未完成车道返回禁用提示并收口。
        if max_conc == 0 {
            let mut touched_lanes = false;
            let mut results = Vec::with_capacity(slots.len());
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = now_ms();
                for slot in slots {
                    match slot {
                        BatchSlotState::Done(o) => results.push(o),
                        BatchSlotState::Pending {
                            params, lane_id, ..
                        }
                        | BatchSlotState::Paused(SubagentResumeState {
                            params, lane_id, ..
                        }) => {
                            if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                                lane.status = "idle".to_string();
                                lane.ended_at = Some(now);
                                lane.detail = Some(desktop_t("executor.subagentLaneSkipped"));
                                touched_lanes = true;
                            }
                            results.push(ToolExecutionOutcome {
                                valid: true,
                                duplicate: false,
                                protocol_error: None,
                                content: json!({
                                    "notice": ai_t(
                                        "desktop",
                                        "reportAudit.subagentDisabledNotice",
                                        &[],
                                        self.opts.ai_locale,
                                    )
                                })
                                .to_string(),
                                kind: Some("search".to_string()),
                                title: Some(format!("spawn_subagent {}", params.name)),
                                file_path: None,
                                status: Some("completed".to_string()),
                            });
                        }
                    }
                }
                if touched_lanes
                    && let Some(lead) = guard.lanes.iter_mut().find(|l| l.kind == "lead")
                {
                    lead.status = "running".to_string();
                    lead.detail = Some(desktop_t("executor.subagentLeadVerifying"));
                }
            }
            if touched_lanes {
                Self::emit_state(
                    &self.state,
                    &self.opts.on_progress,
                    true,
                    Some(desktop_t("executor.subagentLeadVerifying")),
                );
            }
            return Ok(results);
        }

        let mut pending_queue: VecDeque<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| match slot {
                BatchSlotState::Pending { .. } | BatchSlotState::Paused(_) => Some(idx),
                BatchSlotState::Done(_) => None,
            })
            .collect();

        if pending_queue.is_empty() {
            return Ok(slots
                .into_iter()
                .map(|slot| match slot {
                    BatchSlotState::Done(o) => o,
                    _ => unreachable!(),
                })
                .collect());
        }

        let (done_now, total_now) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.ensure_lead_lane();
            if let Some(lead) = guard.lanes.iter_mut().find(|l| l.kind == "lead") {
                lead.status = "running".to_string();
                lead.ended_at = None;
                lead.detail = Some(desktop_t("executor.subagentLeadDelegating"));
            }
            for &idx in &pending_queue {
                let lane_id = match &slots[idx] {
                    BatchSlotState::Pending { lane_id, .. } => lane_id,
                    BatchSlotState::Paused(r) => &r.lane_id,
                    BatchSlotState::Done(_) => continue,
                };
                if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == *lane_id) {
                    lane.status = "idle".to_string();
                    lane.ended_at = None;
                    lane.detail = Some(desktop_t("executor.subagentLaneQueued"));
                }
            }
            guard.count_sub_done()
        };
        let done_s = done_now.to_string();
        let total_s = total_now.to_string();
        Self::emit_state(
            &self.state,
            &self.opts.on_progress,
            true,
            Some(desktop_t_params(
                "executor.subagentRunningProgress",
                &[("done", &done_s), ("total", &total_s)],
            )),
        );

        let batch_cancel = self.opts.cancel.child_token();
        let mut join_set: JoinSet<(usize, SubagentRunResult)> = JoinSet::new();
        let mut active_meta: HashMap<usize, (String, String)> = HashMap::new();
        let mut task_slots: HashMap<tokio::task::Id, usize> = HashMap::new();
        let mut abnormal_reasons: HashMap<usize, String> = HashMap::new();
        let mut abort_error: Option<AppError> = None;
        let mut circuit_broken = false;

        let allowed_lanes = || -> usize {
            let adaptive = self
                .opts
                .request_gate
                .as_ref()
                .map_or(max_conc, |g| g.current_cap());
            max_conc.min(adaptive).max(1)
        };

        loop {
            if !circuit_broken && !self.opts.cancel.is_cancelled() {
                let cap_now = allowed_lanes();
                let mut launched_any = false;
                while join_set.len() < cap_now {
                    let Some(slot_idx) = pending_queue.pop_front() else {
                        break;
                    };
                    let launch = match &slots[slot_idx] {
                        BatchSlotState::Pending {
                            params,
                            lane_id,
                            lane_role,
                        } => LaunchSpec::Fresh {
                            params: params.clone(),
                            lane_id: lane_id.clone(),
                            lane_role: lane_role.clone(),
                        },
                        BatchSlotState::Paused(resume) => LaunchSpec::Resume(resume.clone()),
                        BatchSlotState::Done(_) => continue,
                    };
                    let (lane_id, lane_name, is_resume) = match &launch {
                        LaunchSpec::Fresh {
                            params, lane_id, ..
                        } => (lane_id.clone(), params.name.clone(), false),
                        LaunchSpec::Resume(r) => (r.lane_id.clone(), r.params.name.clone(), true),
                    };
                    {
                        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                            lane.status = "running".to_string();
                            if lane.started_at.is_none() {
                                lane.started_at = Some(now_ms());
                            }
                            lane.ended_at = None;
                            lane.detail = Some(if is_resume {
                                desktop_t("executor.subagentLaneResuming")
                            } else {
                                desktop_t("executor.multiAgentLaneStarting")
                            });
                        }
                    }
                    launched_any = true;
                    active_meta.insert(slot_idx, (lane_id, lane_name));
                    let opts = Arc::clone(&self.opts);
                    let state = Arc::clone(&self.state);
                    let task_cancel = batch_cancel.clone();
                    let handle = join_set.spawn(async move {
                        let res =
                            run_single_subagent(opts, state, launch, sub_budget, task_cancel).await;
                        (slot_idx, res)
                    });
                    task_slots.insert(handle.id(), slot_idx);
                }
                if launched_any {
                    Self::emit_state(&self.state, &self.opts.on_progress, true, None);
                }
            }

            if join_set.is_empty() {
                break;
            }

            let observed_cap = allowed_lanes();
            let can_scale_up = !circuit_broken
                && !pending_queue.is_empty()
                && join_set.len() < max_conc
                && self.opts.request_gate.is_some();

            let joined = if can_scale_up {
                let gate = self.opts.request_gate.as_ref().expect("checked is_some");
                tokio::select! {
                    biased;
                    _ = self.opts.cancel.cancelled(), if !circuit_broken => {
                        circuit_broken = true;
                        batch_cancel.cancel();
                        continue;
                    }
                    next = join_set.join_next_with_id() => next,
                    _ = gate.wait_cap_increased(observed_cap) => {
                        continue;
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = self.opts.cancel.cancelled(), if !circuit_broken => {
                        circuit_broken = true;
                        batch_cancel.cancel();
                        continue;
                    }
                    next = join_set.join_next_with_id() => next,
                }
            };

            let Some(join_res) = joined else {
                break;
            };

            match join_res {
                Ok((task_id, (slot_idx, run_res))) => {
                    task_slots.remove(&task_id);
                    active_meta.remove(&slot_idx);
                    match run_res {
                        SubagentRunResult::Completed(outcome) => {
                            slots[slot_idx] = BatchSlotState::Done(outcome);
                        }
                        SubagentRunResult::Aborted {
                            error,
                            resume,
                            is_trigger,
                        } => {
                            slots[slot_idx] = BatchSlotState::Paused(resume);
                            if !circuit_broken {
                                circuit_broken = true;
                                batch_cancel.cancel();
                            }
                            if abort_error.is_none() && (is_trigger || error.code != "CANCELLED") {
                                abort_error = Some(error);
                            }
                        }
                    }
                }
                Err(join_err) => {
                    let reason = if join_err.is_panic() {
                        "subagent task panicked".to_string()
                    } else if join_err.is_cancelled() {
                        "subagent task cancelled".to_string()
                    } else {
                        format!("subagent task failed: {join_err}")
                    };
                    if let Some(slot_idx) = task_slots.remove(&join_err.id()) {
                        abnormal_reasons.insert(slot_idx, reason);
                    }
                }
            }
        }

        // 若存在异常退出的任务，先兜底更新其车道状态与结果。
        if !active_meta.is_empty() {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = now_ms();
            for (slot_idx, (lane_id, lane_name)) in active_meta {
                let detail = abnormal_reasons
                    .remove(&slot_idx)
                    .unwrap_or_else(|| "subagent exited without output".to_string());
                if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id)
                    && matches!(lane.status.as_str(), "running" | "idle")
                {
                    lane.status = "failed".to_string();
                    lane.ended_at = Some(now);
                    lane.detail = Some(desktop_t_params(
                        "executor.multiAgentLaneFailed",
                        &[("detail", &detail)],
                    ));
                }
                guard.limitations.push(ai_t(
                    "desktop",
                    "reportAudit.limitationSpecialistFailed",
                    &[("name", &lane_name), ("code", "INTERNAL_ERROR")],
                    self.opts.ai_locale,
                ));
                slots[slot_idx] = BatchSlotState::Done(ToolExecutionOutcome {
                    valid: true,
                    duplicate: false,
                    protocol_error: None,
                    content: json!({
                        "error": { "code": "INTERNAL_ERROR", "message": detail }
                    })
                    .to_string(),
                    kind: Some("search".to_string()),
                    title: Some(format!("spawn_subagent {lane_name}")),
                    file_path: None,
                    status: Some("failed".to_string()),
                });
            }
        }

        if circuit_broken || self.opts.cancel.is_cancelled() {
            // 尚未拉起的排队车道明确标记为暂停，绝不继续启动也不误标为红色失败。
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                for &idx in &pending_queue {
                    let lane_id = match &slots[idx] {
                        BatchSlotState::Pending { lane_id, .. } => lane_id,
                        BatchSlotState::Paused(r) => &r.lane_id,
                        BatchSlotState::Done(_) => continue,
                    };
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == *lane_id) {
                        lane.status = "idle".to_string();
                        lane.ended_at = None;
                        lane.detail = Some(desktop_t("executor.subagentLanePaused"));
                    }
                }
            }
            Self::emit_state(&self.state, &self.opts.on_progress, true, None);
            let final_err = if self.opts.cancel.is_cancelled() {
                collate_error("CANCELLED", "core.cancelled", &[])
            } else {
                abort_error.unwrap_or_else(|| collate_error("CANCELLED", "core.cancelled", &[]))
            };
            return Err(Box::new(BatchAbort {
                error: final_err,
                pending: PendingSubagentBatch { slots },
            }));
        }

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(lead) = guard.lanes.iter_mut().find(|l| l.kind == "lead") {
                lead.detail = Some(desktop_t("executor.subagentLeadVerifying"));
            }
        }
        Self::emit_state(
            &self.state,
            &self.opts.on_progress,
            true,
            Some(desktop_t("executor.subagentLeadVerifying")),
        );

        let results = slots
            .into_iter()
            .map(|slot| match slot {
                BatchSlotState::Done(o) => o,
                _ => unreachable!("all slots settled when batch finishes without abort"),
            })
            .collect();
        Ok(results)
    }
}

enum LaunchSpec {
    Fresh {
        params: SpawnSubagentParams,
        lane_id: String,
        lane_role: String,
    },
    Resume(SubagentResumeState),
}

enum SubagentRunResult {
    Completed(ToolExecutionOutcome),
    Aborted {
        error: AppError,
        resume: SubagentResumeState,
        is_trigger: bool,
    },
}

async fn run_single_subagent(
    opts: Arc<SubagentCoordinatorOptions>,
    state: Arc<Mutex<SharedState>>,
    launch: LaunchSpec,
    max_sub_calls: Option<usize>,
    cancel: CancellationToken,
) -> SubagentRunResult {
    let (
        params,
        lane_id,
        lane_role,
        mut messages,
        agent_seen_calls,
        mut rounds,
        mut sub_calls,
        mut consecutive_invalid_rounds,
        mut consecutive_duplicate_rounds,
        mut budget_notice_rounds,
        mut wrap_up_prompted,
        mut leaked_markup_retried,
        mut loop_guard_triggered,
        mut soft_round_limit_reached,
        mut context_soft_limit_reached,
        mut last_prompt_tokens,
    ) = match launch {
        LaunchSpec::Fresh {
            params,
            lane_id,
            lane_role,
        } => {
            let assignment = SubagentAssignment {
                name: &params.name,
                role: params.role.as_deref(),
                focus: &params.focus,
                target_repos: params.target_repos.as_deref(),
                target_paths: params.target_paths.as_deref(),
            };
            let has_skill_files = opts
                .readonly_tools
                .iter()
                .any(|t| t.function.name == "read_skill_file");
            let initial_messages = vec![
                ChatMessage::system(subagent_system_prompt_with_options(
                    opts.mode,
                    &opts.requirement,
                    opts.ai_locale,
                    has_skill_files,
                )),
                ChatMessage::user(subagent_first_user_message(
                    &assignment,
                    &opts.first_turn_json,
                    opts.ai_locale,
                )),
            ];
            (
                params,
                lane_id,
                lane_role,
                initial_messages,
                Arc::new(Mutex::new(HashSet::<String>::new())),
                0,
                0,
                0,
                0,
                0,
                false,
                false,
                false,
                false,
                false,
                None,
            )
        }
        LaunchSpec::Resume(r) => (
            r.params,
            r.lane_id,
            r.lane_role,
            r.messages,
            Arc::new(Mutex::new(r.seen_calls)),
            r.rounds,
            r.sub_calls,
            r.consecutive_invalid_rounds,
            r.consecutive_duplicate_rounds,
            r.budget_notice_rounds,
            r.wrap_up_prompted,
            r.leaked_markup_retried,
            r.loop_guard_triggered,
            r.soft_round_limit_reached,
            r.context_soft_limit_reached,
            r.last_prompt_tokens,
        ),
    };
    let soft_max_rounds = opts
        .max_soft_rounds
        .unwrap_or(MAX_SUBAGENT_SOFT_ROUNDS)
        .max(2);
    let hard_max_rounds = match max_sub_calls {
        Some(limit) => (limit + 6).max(12),
        None => soft_max_rounds + 6,
    };

    // 维护上一轮完整边界，确保 429 熔断或手动停止时本车道可无损回滚到合法消息边界并原地续跑。
    let mut boundary_messages_len = messages.len();
    let mut boundary_seen_calls = agent_seen_calls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut boundary_files_len = {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .lanes
            .iter()
            .find(|l| l.id == lane_id)
            .map_or(0, |l| l.files.len())
    };
    let mut boundary_rounds = rounds;
    let mut boundary_sub_calls = sub_calls;
    let mut boundary_consecutive_invalid_rounds = consecutive_invalid_rounds;
    let mut boundary_consecutive_duplicate_rounds = consecutive_duplicate_rounds;
    let mut boundary_budget_notice_rounds = budget_notice_rounds;
    let mut boundary_wrap_up_prompted = wrap_up_prompted;
    let mut boundary_leaked_markup_retried = leaked_markup_retried;
    let mut boundary_loop_guard_triggered = loop_guard_triggered;
    let mut boundary_soft_round_limit_reached = soft_round_limit_reached;
    let mut boundary_context_soft_limit_reached = context_soft_limit_reached;
    let mut boundary_last_prompt_tokens = last_prompt_tokens;

    let inner: Result<ToolExecutionOutcome, AppError> = async {
        loop {
            boundary_messages_len = messages.len();
            boundary_seen_calls = agent_seen_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            boundary_files_len = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .lanes
                    .iter()
                    .find(|l| l.id == lane_id)
                    .map_or(0, |l| l.files.len())
            };
            boundary_rounds = rounds;
            boundary_sub_calls = sub_calls;
            boundary_consecutive_invalid_rounds = consecutive_invalid_rounds;
            boundary_consecutive_duplicate_rounds = consecutive_duplicate_rounds;
            boundary_budget_notice_rounds = budget_notice_rounds;
            boundary_wrap_up_prompted = wrap_up_prompted;
            boundary_leaked_markup_retried = leaked_markup_retried;
            boundary_loop_guard_triggered = loop_guard_triggered;
            boundary_soft_round_limit_reached = soft_round_limit_reached;
            boundary_context_soft_limit_reached = context_soft_limit_reached;
            boundary_last_prompt_tokens = last_prompt_tokens;

            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            rounds += 1;
            if rounds > hard_max_rounds {
                return Err(collate_error(
                    "CONTENT_LIMIT",
                    "executor.toolBudgetReached",
                    &[],
                ));
            }
            let budget_allows = match max_sub_calls {
                Some(limit) => limit > 0 && sub_calls < limit,
                None => true,
            };
            if opts.profile_config.max_tool_calls > 0
                && max_sub_calls != Some(0)
                && rounds >= soft_max_rounds
            {
                soft_round_limit_reached = true;
            }
            // 上下文接近模型窗口或本地输入预算时提前收尾：结合字节估算与上轮真实 prompt_tokens。
            let hit_byte_soft =
                estimate_request_bytes(&messages, &opts.readonly_tools, &opts.profile_config)
                    >= context_soft_limit_bytes(&opts.profile_config);
            let hit_token_soft = context_soft_limit_tokens(&opts.profile_config)
                .zip(last_prompt_tokens)
                .is_some_and(|(limit, actual)| actual >= limit);
            if opts.profile_config.max_tool_calls > 0
                && !context_soft_limit_reached
                && (hit_byte_soft || hit_token_soft)
            {
                context_soft_limit_reached = true;
            }
            let allow_tools = opts.profile_config.max_tool_calls > 0
                && budget_allows
                && !leaked_markup_retried
                && !loop_guard_triggered
                && !soft_round_limit_reached
                && !context_soft_limit_reached;

            if opts.profile_config.max_tool_calls > 0
                && (loop_guard_triggered || soft_round_limit_reached || context_soft_limit_reached)
                && !wrap_up_prompted
            {
                wrap_up_prompted = true;
                let wrap_key = if loop_guard_triggered {
                    "reportAudit.loopGuardWrapUpPrompt"
                } else if soft_round_limit_reached {
                    "reportAudit.roundLimitWrapUpPrompt"
                } else {
                    "reportAudit.contextBudgetWrapUpPrompt"
                };
                messages.push(ChatMessage::user(ai_t(
                    "desktop",
                    wrap_key,
                    &[],
                    opts.ai_locale,
                )));
            }

            // 子代理只拿只读工具，绝不注入 spawn_subagent，彻底杜绝递归派发。
            let round_tools = if allow_tools {
                opts.readonly_tools.as_slice()
            } else {
                &[]
            };
            let pre_call_detail = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .lanes
                    .iter()
                    .find(|l| l.id == lane_id)
                    .and_then(|l| l.detail.clone())
            };
            let retried_429 = Arc::new(AtomicBool::new(false));
            let retried_429_cb = Arc::clone(&retried_429);
            let retry_state = Arc::clone(&state);
            let retry_on_progress = Arc::clone(&opts.on_progress);
            let retry_lane_id = lane_id.clone();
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
                {
                    let mut guard = retry_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == retry_lane_id) {
                        lane.detail = Some(msg);
                    }
                }
                SubagentCoordinator::emit_state(&retry_state, &retry_on_progress, true, None);
            });
            let wait_state = Arc::clone(&state);
            let wait_on_progress = Arc::clone(&opts.on_progress);
            let wait_lane_id = lane_id.clone();
            let wait_pre_detail = pre_call_detail.clone();
            let on_wait = WaitNoticeCallback::new(move |notice| {
                let next_detail = match notice {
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
                    WaitNotice::Resumed => wait_pre_detail.clone(),
                };
                {
                    let mut guard = wait_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == wait_lane_id) {
                        lane.detail = next_detail;
                    }
                }
                SubagentCoordinator::emit_state(&wait_state, &wait_on_progress, true, None);
            });
            let result = complete(
                &opts.profile_config,
                &opts.api_key,
                &messages,
                round_tools,
                &cancel,
                |_| {},
                CompleteOptions {
                    on_retry: Some(on_retry),
                    request_gate: opts.request_gate.clone(),
                    request_priority: RequestPriority::Subagent,
                    on_wait: Some(on_wait),
                    ..CompleteOptions::default()
                },
            )
            .await?;
            if retried_429.swap(false, Ordering::SeqCst) {
                {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                        lane.detail = pre_call_detail;
                    }
                }
                SubagentCoordinator::emit_state(&state, &opts.on_progress, true, None);
            }
            if let Some(pt) = extract_prompt_tokens(&result.usage) {
                last_prompt_tokens = Some(pt);
            }
            (opts.on_usage)(result.usage);
            let tool_calls = result.message.tool_calls.clone().unwrap_or_default();
            let content_text = result.message.content.clone().unwrap_or_default();
            messages.push(result.message);

            if tool_calls.is_empty() {
                let text = content_text.trim();
                if !text.is_empty() && contains_leaked_tool_markup(text) {
                    if !leaked_markup_retried {
                        leaked_markup_retried = true;
                        messages.push(ChatMessage::user(ai_t(
                            "desktop",
                            "reportAudit.leakedMarkupRetryPrompt",
                            &[],
                            opts.ai_locale,
                        )));
                        continue;
                    }
                    return Err(collate_error(
                        "INCOMPLETE_OUTPUT",
                        "executor.leakedToolMarkup",
                        &[],
                    ));
                }
                let (files_snapshot, done_count, total_count) = {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    let mut files_out = Vec::new();
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                        lane.status = "done".to_string();
                        lane.ended_at = Some(now_ms());
                        let fcount_s = lane.files.len().to_string();
                        lane.detail = Some(desktop_t_params(
                            "executor.subagentLaneDone",
                            &[("files", &fcount_s)],
                        ));
                        let summary: String = text.chars().take(220).collect();
                        lane.result = Some(summary);
                        files_out = lane.files.clone();
                    }
                    let (d, t) = guard.count_sub_done();
                    (files_out, d, t)
                };
                let d_s = done_count.to_string();
                let t_s = total_count.to_string();
                SubagentCoordinator::emit_state(
                    &state,
                    &opts.on_progress,
                    true,
                    Some(desktop_t_params(
                        "executor.subagentRunningProgress",
                        &[("done", &d_s), ("total", &t_s)],
                    )),
                );
                return Ok(ToolExecutionOutcome {
                    valid: true,
                    duplicate: false,
                    protocol_error: None,
                    content: json!({
                        "subagent": params.name,
                        "role": lane_role,
                        "inspectedFiles": files_snapshot,
                        "toolCalls": sub_calls,
                        "report": text,
                    })
                    .to_string(),
                    kind: Some("search".to_string()),
                    title: Some(format!("spawn_subagent {}", params.name)),
                    file_path: None,
                    status: Some("completed".to_string()),
                });
            }

            let mut round_valid_calls: usize = 0;
            let mut round_invalid_calls: usize = 0;
            let mut round_duplicate_calls: usize = 0;
            let mut round_budget_blocked_calls: usize = 0;
            // 单轮取证增量上限：按模型有效软水位等比缩放，避免一次并行读取把小上下文模型顶穿。
            let round_tool_budget =
                (context_soft_limit_bytes(&opts.profile_config) / 4).max(8 * 1024);
            let mut round_tool_bytes: usize = 0;
            let mut last_protocol_error: Option<AppError> = None;

            for tc in tool_calls {
                if cancel.is_cancelled() {
                    return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                }
                let exceeded_budget = max_sub_calls.is_some_and(|lim| sub_calls >= lim);
                let round_budget_reached = round_tool_bytes >= round_tool_budget;
                if tool_calls_blocked(
                    leaked_markup_retried,
                    loop_guard_triggered,
                    soft_round_limit_reached,
                    context_soft_limit_reached,
                    exceeded_budget,
                ) || round_budget_reached
                {
                    round_budget_blocked_calls += 1;
                    let blocked_key = if round_budget_reached
                        && !(leaked_markup_retried
                            || loop_guard_triggered
                            || soft_round_limit_reached
                            || context_soft_limit_reached
                            || exceeded_budget)
                    {
                        "reportAudit.roundContextNotice"
                    } else {
                        blocked_tool_notice_key(
                            loop_guard_triggered,
                            soft_round_limit_reached,
                            context_soft_limit_reached,
                        )
                    };
                    messages.push(ChatMessage::tool(
                        tc.id,
                        json!({
                            "notice": ai_t("desktop", blocked_key, &[], opts.ai_locale)
                        })
                        .to_string(),
                    ));
                    continue;
                }

                sub_calls += 1;
                (opts.on_tool_call_count)(1);

                let state_for_detail = Arc::clone(&state);
                let lane_id_for_detail = lane_id.clone();
                let on_progress_for_detail = Arc::clone(&opts.on_progress);
                let detail_cb: Arc<dyn Fn(String) + Send + Sync> =
                    Arc::new(move |detail: String| {
                        {
                            let mut guard =
                                state_for_detail.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(lane) =
                                guard.lanes.iter_mut().find(|l| l.id == lane_id_for_detail)
                            {
                                lane.detail = Some(detail);
                            }
                        }
                        SubagentCoordinator::emit_state(
                            &state_for_detail,
                            &on_progress_for_detail,
                            false,
                            None,
                        );
                    });

                let outcome =
                    (opts.execute_tool_call)(tc.clone(), Arc::clone(&agent_seen_calls), detail_cb)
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

                {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    let mut lane_name = params.name.clone();
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                        lane_name = lane.name.clone();
                        if let Some(fp) = &outcome.file_path
                            && !lane.files.contains(fp)
                        {
                            lane.files.push(fp.clone());
                        }
                        if let Some(title) = &outcome.title {
                            lane.detail = Some(title.clone());
                        }
                    }
                    if let Some(title) = &outcome.title {
                        guard.tool_event_seq += 1;
                        let ev_id = format!("t-{}", guard.tool_event_seq);
                        guard.tools.push(AgentToolEvent {
                            id: ev_id,
                            lane_id: lane_id.clone(),
                            kind: outcome.kind.unwrap_or_else(|| "read".to_string()),
                            title: format!("{lane_name}: {title}"),
                            status: outcome.status.unwrap_or_else(|| "completed".to_string()),
                            at: now_ms(),
                        });
                        if guard.tools.len() > 60 {
                            let excess = guard.tools.len() - 60;
                            guard.tools.drain(..excess);
                        }
                    }
                }
                SubagentCoordinator::emit_state(&state, &opts.on_progress, false, None);
                round_tool_bytes = round_tool_bytes.saturating_add(outcome.content.len());
                messages.push(ChatMessage::tool(tc.id, outcome.content));
            }

            if round_duplicate_calls > 0
                && round_duplicate_calls == round_valid_calls
                && round_invalid_calls == 0
            {
                consecutive_duplicate_rounds += 1;
                if consecutive_duplicate_rounds >= 3 {
                    loop_guard_triggered = true;
                }
            } else {
                consecutive_duplicate_rounds = 0;
            }
            if round_budget_blocked_calls > 0 && round_valid_calls == 0 && round_invalid_calls == 0
            {
                budget_notice_rounds += 1;
                if budget_notice_rounds >= 2 {
                    return Err(collate_error(
                        "CONTENT_LIMIT",
                        "executor.toolBudgetReached",
                        &[],
                    ));
                }
            } else {
                budget_notice_rounds = 0;
            }
            if round_valid_calls > 0 {
                consecutive_invalid_rounds = 0;
            } else if round_invalid_calls > 0 {
                consecutive_invalid_rounds += 1;
                if consecutive_invalid_rounds >= MAX_CONSECUTIVE_INVALID_TOOL_ROUNDS
                    && let Some(err) = last_protocol_error
                {
                    return Err(err);
                }
            }
        }
    }
    .await;

    match inner {
        Ok(outcome) => SubagentRunResult::Completed(outcome),
        Err(err) => {
            if is_batch_abort_error(&err, &cancel) {
                let is_trigger = matches!(err.code.as_str(), "RATE_LIMITED" | "AUTH_REQUIRED");
                messages.truncate(boundary_messages_len);
                {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                        lane.files.truncate(boundary_files_len);
                        if is_trigger {
                            lane.status = "failed".to_string();
                            lane.ended_at = Some(now_ms());
                            lane.detail = Some(desktop_t_params(
                                "executor.multiAgentLaneFailed",
                                &[("detail", &err.message)],
                            ));
                        } else {
                            lane.status = "idle".to_string();
                            lane.ended_at = None;
                            lane.detail = Some(desktop_t("executor.subagentLanePaused"));
                        }
                    }
                }
                SubagentCoordinator::emit_state(&state, &opts.on_progress, true, None);
                let resume = SubagentResumeState {
                    params,
                    lane_id,
                    lane_role,
                    messages,
                    seen_calls: boundary_seen_calls,
                    rounds: boundary_rounds,
                    sub_calls: boundary_sub_calls,
                    consecutive_invalid_rounds: boundary_consecutive_invalid_rounds,
                    consecutive_duplicate_rounds: boundary_consecutive_duplicate_rounds,
                    budget_notice_rounds: boundary_budget_notice_rounds,
                    wrap_up_prompted: boundary_wrap_up_prompted,
                    leaked_markup_retried: boundary_leaked_markup_retried,
                    loop_guard_triggered: boundary_loop_guard_triggered,
                    soft_round_limit_reached: boundary_soft_round_limit_reached,
                    context_soft_limit_reached: boundary_context_soft_limit_reached,
                    last_prompt_tokens: boundary_last_prompt_tokens,
                };
                return SubagentRunResult::Aborted {
                    error: err,
                    resume,
                    is_trigger,
                };
            }
            let (files_snapshot, done_count, total_count) = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                let mut files_out = Vec::new();
                if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id) {
                    lane.status = "failed".to_string();
                    lane.ended_at = Some(now_ms());
                    lane.detail = Some(desktop_t_params(
                        "executor.multiAgentLaneFailed",
                        &[("detail", &err.message)],
                    ));
                    files_out = lane.files.clone();
                }
                guard.limitations.push(ai_t(
                    "desktop",
                    "reportAudit.limitationSpecialistFailed",
                    &[("name", &params.name), ("code", &err.code)],
                    opts.ai_locale,
                ));
                let (d, t) = guard.count_sub_done();
                (files_out, d, t)
            };
            let d_s = done_count.to_string();
            let t_s = total_count.to_string();
            SubagentCoordinator::emit_state(
                &state,
                &opts.on_progress,
                true,
                Some(desktop_t_params(
                    "executor.subagentRunningProgress",
                    &[("done", &d_s), ("total", &t_s)],
                )),
            );
            SubagentRunResult::Completed(ToolExecutionOutcome {
                valid: true,
                duplicate: false,
                protocol_error: None,
                content: json!({
                    "subagent": params.name,
                    "status": "failed",
                    "inspectedFiles": files_snapshot,
                    "error": { "code": err.code, "message": err.message },
                })
                .to_string(),
                kind: Some("search".to_string()),
                title: Some(format!("spawn_subagent {}", params.name)),
                file_path: None,
                status: Some("failed".to_string()),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ToolCallFunction;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn rate_limit_and_auth_abort_batch_while_budget_degrades_single_lane() {
        let cancel = CancellationToken::new();
        let rate = collate_error("RATE_LIMITED", "provider.rateLimited", &[]);
        let budget = collate_error("CONTENT_LIMIT", "provider.inputBudgetExceeded", &[]);
        let auth = collate_error("AUTH_REQUIRED", "provider.authFailed", &[]);
        assert!(is_batch_abort_error(&rate, &cancel));
        assert!(!is_batch_abort_error(&budget, &cancel));
        assert!(is_batch_abort_error(&auth, &cancel));
        cancel.cancel();
        assert!(is_batch_abort_error(&budget, &cancel));
    }

    #[test]
    fn context_budget_blocks_tool_calls_and_maps_notice() {
        assert!(!tool_calls_blocked(false, false, false, false, false));
        assert!(tool_calls_blocked(false, false, false, true, false));
        assert!(tool_calls_blocked(false, false, false, false, true));
        assert_eq!(
            blocked_tool_notice_key(false, false, true),
            "reportAudit.contextBudgetNotice"
        );
        assert_eq!(
            blocked_tool_notice_key(false, true, true),
            "reportAudit.roundLimitNotice"
        );
        assert_eq!(
            blocked_tool_notice_key(true, true, true),
            "reportAudit.loopGuardNotice"
        );
    }

    #[test]
    fn validates_spawn_subagent_arguments() {
        let ok = parse_spawn_subagent_args(
            r#"{"name":"Security","role":"Auth","focus":"Check token validation","targetRepos":["app"]}"#,
        )
        .unwrap();
        assert_eq!(ok.name, "Security");
        assert_eq!(ok.role.as_deref(), Some("Auth"));
        assert_eq!(ok.target_repos.unwrap(), vec!["app"]);

        assert!(parse_spawn_subagent_args("not json").is_err());
        assert!(parse_spawn_subagent_args(r#"{"name":"","focus":"x"}"#).is_err());
        assert!(parse_spawn_subagent_args(r#"{"name":"x","focus":""}"#).is_err());
    }

    #[tokio::test]
    async fn panicked_subagent_marks_lane_failed_and_records_limitation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });

        let coordinator = SubagentCoordinator::new(SubagentCoordinatorOptions {
            mode: ReviewMode::Staged,
            profile_config: ProfileConfig {
                base_url: format!("http://{addr}/v1"),
                model: "mock-model".to_string(),
                models: None,
                model_settings: std::collections::BTreeMap::new(),
                preset_id: None,
                provider: "compatible".to_string(),
                auth_mode: None,
                env_var: None,
                max_input_bytes: 200_000,
                max_output_tokens: 1024,
                max_tool_calls: 10,
                max_concurrency: None,
                timeout_seconds: 10,
                exclusions: Vec::new(),
                thinking: "default".to_string(),
                effective_context_tokens: None,
            },
            api_key: String::new(),
            ai_locale: Locale::ZhCn,
            requirement: "rule".to_string(),
            first_turn_json: "{}".to_string(),
            readonly_tools: Vec::new(),
            effective_lead_budget: None,
            cancel: CancellationToken::new(),
            execute_tool_call: Arc::new(|_, _, _| {
                Box::pin(async move {
                    panic!("simulated subagent tool panic");
                })
            }),
            on_usage: Arc::new(|_| {}),
            on_tool_call_count: Arc::new(|_| {}),
            on_progress: Arc::new(|_, _| {}),
            max_soft_rounds: Some(4),
            max_concurrent_subagents: crate::provider::DEFAULT_MAX_CONCURRENCY as usize,
            request_gate: None,
        });

        let call = ToolCall {
            id: "spawn_1".to_string(),
            kind: "function".to_string(),
            function: ToolCallFunction {
                name: "spawn_subagent".to_string(),
                arguments: r#"{"name":"PanicAgent","focus":"Check auth"}"#.to_string(),
            },
            extra_content: None,
        };
        let outcomes = coordinator.spawn_batch(&[call]).await.unwrap();
        server.await.unwrap();

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status.as_deref(), Some("failed"));
        assert!(outcomes[0].content.contains("subagent task panicked"));

        let meta = coordinator.build_report_meta().unwrap();
        assert_eq!(meta.lanes.len(), 1);
        assert_eq!(meta.lanes[0].status, "failed");
        assert!(meta.lanes[0].duration_ms.is_some());
        let limitations = coordinator.get_limitations().join("\n");
        assert!(limitations.contains("PanicAgent"));
    }

    #[tokio::test]
    async fn spawn_batch_queues_six_subagents_with_concurrency_two_without_dropping() {
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let active_srv = Arc::clone(&active);
        let max_active_srv = Arc::clone(&max_active);

        let server = tokio::spawn(async move {
            let mut conns = Vec::new();
            for _ in 0..6 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let active_c = Arc::clone(&active_srv);
                let max_c = Arc::clone(&max_active_srv);
                conns.push(tokio::spawn(async move {
                    let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(cur, Ordering::SeqCst);
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    tokio::time::sleep(Duration::from_millis(45)).await;
                    let body = concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                    active_c.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for c in conns {
                c.await.unwrap();
            }
        });

        let saw_queued = Arc::new(AtomicBool::new(false));
        let saw_queued_cb = Arc::clone(&saw_queued);
        let coordinator = SubagentCoordinator::new(SubagentCoordinatorOptions {
            mode: ReviewMode::Staged,
            profile_config: ProfileConfig {
                base_url: format!("http://{addr}/v1"),
                model: "mock-model".to_string(),
                models: None,
                model_settings: std::collections::BTreeMap::new(),
                preset_id: None,
                provider: "compatible".to_string(),
                auth_mode: None,
                env_var: None,
                max_input_bytes: 200_000,
                max_output_tokens: 1024,
                max_tool_calls: 10,
                max_concurrency: Some(2),
                timeout_seconds: 10,
                exclusions: Vec::new(),
                thinking: "default".to_string(),
                effective_context_tokens: None,
            },
            api_key: String::new(),
            ai_locale: Locale::ZhCn,
            requirement: "rule".to_string(),
            first_turn_json: "{}".to_string(),
            readonly_tools: Vec::new(),
            effective_lead_budget: None,
            cancel: CancellationToken::new(),
            execute_tool_call: Arc::new(|_, _, _| {
                Box::pin(async move { unreachable!("no tool calls") })
            }),
            on_usage: Arc::new(|_| {}),
            on_tool_call_count: Arc::new(|_| {}),
            on_progress: Arc::new(move |_, orch| {
                if orch
                    .lanes
                    .iter()
                    .any(|l| l.kind == "sub" && l.status == "idle")
                {
                    saw_queued_cb.store(true, Ordering::SeqCst);
                }
            }),
            max_soft_rounds: Some(4),
            max_concurrent_subagents: 2,
            request_gate: None,
        });

        let calls: Vec<ToolCall> = (1..=6)
            .map(|i| ToolCall {
                id: format!("spawn_{i}"),
                kind: "function".to_string(),
                function: ToolCallFunction {
                    name: "spawn_subagent".to_string(),
                    arguments: format!(r#"{{"name":"Agent-{i}","focus":"Check part {i}"}}"#),
                },
                extra_content: None,
            })
            .collect();
        let outcomes = coordinator.spawn_batch(&calls).await.unwrap();
        server.await.unwrap();

        assert_eq!(outcomes.len(), 6);
        assert!(
            outcomes
                .iter()
                .all(|o| o.status.as_deref() == Some("completed"))
        );
        assert!(max_active.load(Ordering::SeqCst) <= 2);
        assert!(saw_queued.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn spawn_batch_strictly_serial_when_concurrency_one_never_shows_two_running_lanes() {
        use std::sync::atomic::AtomicUsize;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let max_http_active = Arc::new(AtomicUsize::new(0));
        let cur_http_active = Arc::new(AtomicUsize::new(0));

        let seen_order_srv = Arc::clone(&seen_order);
        let max_http_srv = Arc::clone(&max_http_active);
        let cur_http_srv = Arc::clone(&cur_http_active);
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let active = cur_http_srv.fetch_add(1, Ordering::SeqCst) + 1;
                max_http_srv.fetch_max(active, Ordering::SeqCst);
                let mut buf = vec![0u8; 16 * 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                for name in ["Agent-1", "Agent-2", "Agent-3", "Agent-4"] {
                    if req.contains(name) {
                        seen_order_srv.lock().unwrap().push(name.to_string());
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(35)).await;
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                cur_http_srv.fetch_sub(1, Ordering::SeqCst);
            }
        });

        let max_running_lanes = Arc::new(AtomicUsize::new(0));
        let max_running_cb = Arc::clone(&max_running_lanes);
        let coordinator = SubagentCoordinator::new(SubagentCoordinatorOptions {
            mode: ReviewMode::Staged,
            profile_config: ProfileConfig {
                base_url: format!("http://{addr}/v1"),
                model: "mock-model".to_string(),
                models: None,
                model_settings: std::collections::BTreeMap::new(),
                preset_id: None,
                provider: "compatible".to_string(),
                auth_mode: None,
                env_var: None,
                max_input_bytes: 200_000,
                max_output_tokens: 1024,
                max_tool_calls: 10,
                max_concurrency: Some(1),
                timeout_seconds: 10,
                exclusions: Vec::new(),
                thinking: "default".to_string(),
                effective_context_tokens: None,
            },
            api_key: String::new(),
            ai_locale: Locale::ZhCn,
            requirement: "rule".to_string(),
            first_turn_json: "{}".to_string(),
            readonly_tools: Vec::new(),
            effective_lead_budget: None,
            cancel: CancellationToken::new(),
            execute_tool_call: Arc::new(|_, _, _| Box::pin(async move { unreachable!() })),
            on_usage: Arc::new(|_| {}),
            on_tool_call_count: Arc::new(|_| {}),
            on_progress: Arc::new(move |_, orch| {
                let running_subs = orch
                    .lanes
                    .iter()
                    .filter(|l| l.kind == "sub" && l.status == "running")
                    .count();
                max_running_cb.fetch_max(running_subs, Ordering::SeqCst);
            }),
            max_soft_rounds: Some(4),
            max_concurrent_subagents: 1,
            request_gate: None,
        });

        let calls: Vec<ToolCall> = (1..=4)
            .map(|i| ToolCall {
                id: format!("serial_{i}"),
                kind: "function".to_string(),
                function: ToolCallFunction {
                    name: "spawn_subagent".to_string(),
                    arguments: format!(r#"{{"name":"Agent-{i}","focus":"Inspect {i}"}}"#),
                },
                extra_content: None,
            })
            .collect();

        let outcomes = coordinator.spawn_batch(&calls).await.unwrap();
        server.await.unwrap();
        assert_eq!(outcomes.len(), 4);
        assert_eq!(
            max_running_lanes.load(Ordering::SeqCst),
            1,
            "UI must never show more than 1 running subagent when maxConcurrency=1"
        );
        assert_eq!(max_http_active.load(Ordering::SeqCst), 1);
        assert_eq!(
            *seen_order.lock().unwrap(),
            vec!["Agent-1", "Agent-2", "Agent-3", "Agent-4"],
            "subagents must dispatch in strict FIFO order"
        );
    }

    #[tokio::test]
    async fn spawn_batch_429_circuit_breaker_stops_queued_subagents_and_resumes_from_checkpoint() {
        use std::sync::atomic::AtomicUsize;

        // Case 1: max_concurrent_subagents = 0 returns notice without creating lanes
        let disabled = SubagentCoordinator::new(SubagentCoordinatorOptions {
            mode: ReviewMode::Staged,
            profile_config: ProfileConfig {
                base_url: "http://127.0.0.1:9/v1".to_string(),
                model: "mock-model".to_string(),
                models: None,
                model_settings: std::collections::BTreeMap::new(),
                preset_id: None,
                provider: "compatible".to_string(),
                auth_mode: None,
                env_var: None,
                max_input_bytes: 200_000,
                max_output_tokens: 1024,
                max_tool_calls: 10,
                max_concurrency: Some(0),
                timeout_seconds: 10,
                exclusions: Vec::new(),
                thinking: "default".to_string(),
                effective_context_tokens: None,
            },
            api_key: String::new(),
            ai_locale: Locale::En,
            requirement: "rule".to_string(),
            first_turn_json: "{}".to_string(),
            readonly_tools: Vec::new(),
            effective_lead_budget: None,
            cancel: CancellationToken::new(),
            execute_tool_call: Arc::new(|_, _, _| Box::pin(async move { unreachable!() })),
            on_usage: Arc::new(|_| {}),
            on_tool_call_count: Arc::new(|_| {}),
            on_progress: Arc::new(|_, _| {}),
            max_soft_rounds: Some(4),
            max_concurrent_subagents: 0,
            request_gate: None,
        });
        let single_call = ToolCall {
            id: "spawn_0".to_string(),
            kind: "function".to_string(),
            function: ToolCallFunction {
                name: "spawn_subagent".to_string(),
                arguments: r#"{"name":"Agent","focus":"Check"}"#.to_string(),
            },
            extra_content: None,
        };
        let res = disabled.spawn_batch(&[single_call]).await.unwrap();
        assert_eq!(res.len(), 1);
        assert!(res[0].content.contains("max concurrency = 0"));
        assert!(disabled.build_report_meta().is_none());

        // Case 2: 3 subagents with concurrency=1:
        // - Req 1 (Sub-1): completes immediately ("Sub-1 done")
        // - Req 2 (Sub-2 round 1): calls read_file("a.rs")
        // - Req 3 (Sub-2 round 2): returns 429 Retry-After: 120 -> circuit breaker stops batch immediately!
        //   Sub-3 MUST NOT start!
        // - After resume_batch:
        //   - Sub-1 is NOT re-run; Sub-2 resumes directly at round 2 (req 4 ALREADY contains "a.rs" tool result!)
        //   - Req 4 (Sub-2 round 2 resumed): returns "Sub-2 done"
        //   - Req 5 (Sub-3 round 1): returns "Sub-3 done"
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let req_count = Arc::new(AtomicUsize::new(0));
        let resumed_req_saw_tool_result = Arc::new(AtomicBool::new(false));
        let req_count_srv = Arc::clone(&req_count);
        let saw_tool_srv = Arc::clone(&resumed_req_saw_tool_result);

        let server = tokio::spawn(async move {
            let mut buf = vec![0u8; 32 * 1024];
            for idx in 0..5 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let body_str = String::from_utf8_lossy(&buf[..n]);
                req_count_srv.fetch_add(1, Ordering::SeqCst);
                let resp = match idx {
                    0 => {
                        let body = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"Sub-1 done\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    1 => {
                        let body = concat!(
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"rf_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    2 => "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 120\r\nContent-Length: 0\r\n\r\n".to_string(),
                    3 => {
                        if body_str.contains("FILE_CONTENT_A_RS") {
                            saw_tool_srv.store(true, Ordering::SeqCst);
                        }
                        let body = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"Sub-2 done\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    _ => {
                        let body = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"Sub-3 done\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                };
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let tool_exec_count = Arc::new(AtomicUsize::new(0));
        let make_opts =
            |max_conc: usize, tool_counter: Arc<AtomicUsize>| SubagentCoordinatorOptions {
                mode: ReviewMode::Staged,
                profile_config: ProfileConfig {
                    base_url: format!("http://{addr}/v1"),
                    model: "mock-model".to_string(),
                    models: None,
                    model_settings: std::collections::BTreeMap::new(),
                    preset_id: None,
                    provider: "compatible".to_string(),
                    auth_mode: None,
                    env_var: None,
                    max_input_bytes: 200_000,
                    max_output_tokens: 1024,
                    max_tool_calls: 10,
                    max_concurrency: Some(max_conc as u32),
                    timeout_seconds: 10,
                    exclusions: Vec::new(),
                    thinking: "default".to_string(),
                    effective_context_tokens: None,
                },
                api_key: String::new(),
                ai_locale: Locale::En,
                requirement: "rule".to_string(),
                first_turn_json: "{}".to_string(),
                readonly_tools: Vec::new(),
                effective_lead_budget: None,
                cancel: CancellationToken::new(),
                execute_tool_call: Arc::new(move |_tc, _seen, _detail| {
                    let c = Arc::clone(&tool_counter);
                    Box::pin(async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        ToolExecutionOutcome {
                            valid: true,
                            duplicate: false,
                            protocol_error: None,
                            content: r#"{"content":"FILE_CONTENT_A_RS"}"#.to_string(),
                            kind: Some("read".to_string()),
                            title: Some("a.rs".to_string()),
                            file_path: Some("a.rs".to_string()),
                            status: Some("completed".to_string()),
                        }
                    })
                }),
                on_usage: Arc::new(|_| {}),
                on_tool_call_count: Arc::new(|_| {}),
                on_progress: Arc::new(|_, _| {}),
                max_soft_rounds: Some(6),
                max_concurrent_subagents: max_conc,
                request_gate: None,
            };

        let calls: Vec<ToolCall> = (1..=3)
            .map(|i| ToolCall {
                id: format!("c_{i}"),
                kind: "function".to_string(),
                function: ToolCallFunction {
                    name: "spawn_subagent".to_string(),
                    arguments: format!(r#"{{"name":"Sub-{i}","focus":"Check {i}"}}"#),
                },
                extra_content: None,
            })
            .collect();

        let coord1 = SubagentCoordinator::new(make_opts(1, Arc::clone(&tool_exec_count)));
        let abort = coord1
            .spawn_batch(&calls)
            .await
            .expect_err("429 on Sub-2 must trip batch circuit breaker");
        assert_eq!(abort.error.code, "RATE_LIMITED");
        assert_eq!(
            req_count.load(Ordering::SeqCst),
            3,
            "Sub-3 must NOT be launched after Sub-2 trips 429 circuit breaker"
        );
        assert_eq!(tool_exec_count.load(Ordering::SeqCst), 1);

        let cp = coord1.export_checkpoint();
        let state_after_abort = cp.to_state(1000).unwrap();
        let sub_statuses: Vec<(&str, &str)> = state_after_abort
            .lanes
            .iter()
            .filter(|l| l.kind == "sub")
            .map(|l| (l.name.as_str(), l.status.as_str()))
            .collect();
        assert_eq!(
            sub_statuses,
            vec![("Sub-1", "done"), ("Sub-2", "failed"), ("Sub-3", "idle")]
        );

        // Also verify resuming with maxConcurrency=0 preserves Sub-1 and skips Sub-2/Sub-3 cleanly.
        let coord_zero = SubagentCoordinator::from_checkpoint(
            make_opts(0, Arc::clone(&tool_exec_count)),
            cp.clone(),
            1000,
        );
        let skipped_res = coord_zero
            .resume_batch(abort.pending.clone())
            .await
            .unwrap();
        assert_eq!(skipped_res.len(), 3);
        assert!(skipped_res[0].content.contains("Sub-1 done"));
        assert!(skipped_res[1].content.contains("max concurrency = 0"));
        assert!(skipped_res[2].content.contains("max concurrency = 0"));
        assert_eq!(
            req_count.load(Ordering::SeqCst),
            3,
            "resuming with concurrency=0 must send zero extra HTTP requests"
        );

        // Now resume normally with concurrency=1: Sub-1 reused, Sub-2 resumes from round 2, Sub-3 runs!
        let coord2 = SubagentCoordinator::from_checkpoint(
            make_opts(1, Arc::clone(&tool_exec_count)),
            cp,
            1000,
        );
        let final_outcomes = coord2.resume_batch(abort.pending).await.unwrap();
        server.await.unwrap();

        assert_eq!(final_outcomes.len(), 3);
        assert!(final_outcomes[0].content.contains("Sub-1 done"));
        assert!(final_outcomes[1].content.contains("Sub-2 done"));
        assert!(final_outcomes[2].content.contains("Sub-3 done"));
        assert!(
            resumed_req_saw_tool_result.load(Ordering::SeqCst),
            "Sub-2 must resume directly from round 2 with its read_file result preserved"
        );
        assert_eq!(
            tool_exec_count.load(Ordering::SeqCst),
            1,
            "read_file from Sub-2 round 1 must not be re-executed on resume"
        );

        let report_meta = coord2.build_report_meta().unwrap();
        assert_eq!(
            report_meta.specialist_count, 3,
            "resumed lanes must reuse original lane IDs with no duplicates"
        );
        assert!(report_meta.lanes.iter().all(|l| l.status == "done"));
    }
}
