use crate::{
    i18n::{Locale, ai_t, collate_error, desktop_t, desktop_t_params},
    prompts::{
        ReviewMode, SubagentAssignment, subagent_first_user_message, subagent_system_prompt,
        tool_arg_error_hint,
    },
    provider::{
        ChatMessage, CompleteOptions, ProfileConfig, ToolCall, ToolDefinition, complete,
        contains_leaked_tool_markup, context_soft_limit_bytes, estimate_request_bytes,
    },
};
use collate_core::error::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub const MAX_TOTAL_SUBAGENTS: usize = 8;
pub const MAX_CONCURRENT_SUBAGENTS: usize = 4;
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

fn is_fatal_provider_error(err: &AppError, cancel: &CancellationToken) -> bool {
    if cancel.is_cancelled() {
        return true;
    }
    // 鉴权失败是全局配置问题，继续跑其他车道只会重复失败；限流与单车道预算超限
    // 交给调用方做车道级降级，保留兄弟车道已产出的证据。
    matches!(err.code.as_str(), "CANCELLED" | "AUTH_REQUIRED")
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
}

struct SharedState {
    started_at: u64,
    lanes: Vec<AgentLane>,
    tools: Vec<AgentToolEvent>,
    limitations: Vec<String>,
    has_lead_lane: bool,
    subagent_seq: usize,
    tool_event_seq: usize,
    last_emit_at: u64,
    current_progress: String,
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
                tool_event_seq: 0,
                last_emit_at: 0,
                current_progress: String::new(),
            })),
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
    pub async fn spawn_batch(
        &self,
        tool_calls: &[ToolCall],
    ) -> Result<Vec<ToolExecutionOutcome>, AppError> {
        let sub_budget = compute_subagent_tool_budget(self.opts.effective_lead_budget);

        enum Prepared {
            Ready {
                params: SpawnSubagentParams,
                lane_id: String,
                lane_role: String,
            },
            Done(ToolExecutionOutcome),
        }

        let mut prepared = Vec::with_capacity(tool_calls.len());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for tc in tool_calls {
                match parse_spawn_subagent_args(&tc.function.arguments) {
                    Err(detail) => {
                        prepared.push(Prepared::Done(ToolExecutionOutcome {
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
                        if guard.subagent_seq >= MAX_TOTAL_SUBAGENTS {
                            let limit_s = MAX_TOTAL_SUBAGENTS.to_string();
                            prepared.push(Prepared::Done(ToolExecutionOutcome {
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
                            let lane_id = format!("sub-{}", guard.subagent_seq);
                            let lane_role = params
                                .role
                                .clone()
                                .unwrap_or_else(|| desktop_t("executor.subagentFallback"));
                            guard.lanes.push(AgentLane {
                                id: lane_id.clone(),
                                name: params.name.clone(),
                                role: lane_role.clone(),
                                kind: "sub".to_string(),
                                status: "running".to_string(),
                                detail: Some(desktop_t("executor.multiAgentLaneStarting")),
                                files: Vec::new(),
                                findings: None,
                                result: None,
                                started_at: Some(now_ms()),
                                ended_at: None,
                            });
                            prepared.push(Prepared::Ready {
                                params,
                                lane_id,
                                lane_role,
                            });
                        }
                    }
                }
            }
        }

        let runnable: Vec<(SpawnSubagentParams, String, String)> = prepared
            .iter()
            .filter_map(|p| match p {
                Prepared::Ready {
                    params,
                    lane_id,
                    lane_role,
                } => Some((params.clone(), lane_id.clone(), lane_role.clone())),
                Prepared::Done(_) => None,
            })
            .collect();

        if runnable.is_empty() {
            return Ok(prepared
                .into_iter()
                .map(|p| match p {
                    Prepared::Done(o) => o,
                    Prepared::Ready { .. } => unreachable!(),
                })
                .collect());
        }

        let (done_now, total_now) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(lead) = guard.lanes.iter_mut().find(|l| l.kind == "lead") {
                lead.detail = Some(desktop_t("executor.subagentLeadDelegating"));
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
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_SUBAGENTS));
        let fatal_error: Arc<Mutex<Option<AppError>>> = Arc::new(Mutex::new(None));
        let outcomes: Arc<Mutex<HashMap<String, ToolExecutionOutcome>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let mut handles = Vec::with_capacity(runnable.len());
        for (params, lane_id, lane_role) in runnable {
            let sem_clone = Arc::clone(&sem);
            let opts = Arc::clone(&self.opts);
            let state = Arc::clone(&self.state);
            let batch_cancel = batch_cancel.clone();
            let fatal_clone = Arc::clone(&fatal_error);
            let outcomes_clone = Arc::clone(&outcomes);
            let tracked_lane_id = lane_id.clone();
            let tracked_lane_name = params.name.clone();
            let handle = tokio::spawn(async move {
                let _permit = match sem_clone.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return,
                };
                if batch_cancel.is_cancelled() {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id)
                        && lane.status == "running"
                    {
                        lane.status = "failed".to_string();
                        lane.ended_at = Some(now_ms());
                    }
                    return;
                }
                match run_single_subagent(
                    opts,
                    Arc::clone(&state),
                    params,
                    lane_id.clone(),
                    lane_role,
                    sub_budget,
                    batch_cancel.clone(),
                )
                .await
                {
                    Ok(outcome) => {
                        outcomes_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(lane_id, outcome);
                    }
                    Err(err) => {
                        {
                            let mut f = fatal_clone.lock().unwrap_or_else(|e| e.into_inner());
                            if f.is_none() {
                                *f = Some(err);
                            }
                        }
                        batch_cancel.cancel();
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id)
                            && lane.status == "running"
                        {
                            lane.status = "failed".to_string();
                            lane.ended_at = Some(now_ms());
                        }
                    }
                }
            });
            handles.push((tracked_lane_id, tracked_lane_name, handle));
        }

        let mut abnormal_reasons: HashMap<String, String> = HashMap::new();
        for (lane_id, lane_name, h) in handles {
            let join_err = h.await.err();
            let reason = match join_err {
                Some(ref je) if je.is_panic() => Some("subagent task panicked".to_string()),
                Some(ref je) if je.is_cancelled() => Some("subagent task cancelled".to_string()),
                Some(ref je) => Some(format!("subagent task failed: {je}")),
                None => None,
            };
            let transitioned = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let still_running = guard
                    .lanes
                    .iter()
                    .find(|l| l.id == lane_id)
                    .is_some_and(|l| l.status == "running");
                if reason.is_some() || still_running {
                    let detail = reason
                        .clone()
                        .unwrap_or_else(|| "subagent exited without output".to_string());
                    if let Some(lane) = guard.lanes.iter_mut().find(|l| l.id == lane_id)
                        && lane.status == "running"
                    {
                        lane.status = "failed".to_string();
                        lane.ended_at = Some(now_ms());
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
                    abnormal_reasons.insert(lane_id.clone(), detail);
                    true
                } else {
                    false
                }
            };
            if transitioned {
                let (done_now, total_now) = {
                    let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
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
            }
        }

        if let Some(err) = fatal_error.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(err);
        }
        if self.opts.cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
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

        let mut map = outcomes.lock().unwrap_or_else(|e| e.into_inner());
        let mut results = Vec::with_capacity(prepared.len());
        for item in prepared {
            match item {
                Prepared::Done(o) => results.push(o),
                Prepared::Ready { lane_id, .. } => {
                    let fallback_msg = abnormal_reasons
                        .remove(&lane_id)
                        .unwrap_or_else(|| "subagent exited without output".to_string());
                    let outcome = map.remove(&lane_id).unwrap_or_else(|| ToolExecutionOutcome {
                        valid: true,
                        duplicate: false,
                        protocol_error: None,
                        content: json!({ "error": { "code": "INTERNAL_ERROR", "message": fallback_msg } }).to_string(),
                        kind: Some("search".to_string()),
                        title: Some("spawn_subagent".to_string()),
                        file_path: None,
                        status: Some("failed".to_string()),
                    });
                    results.push(outcome);
                }
            }
        }
        Ok(results)
    }
}

async fn run_single_subagent(
    opts: Arc<SubagentCoordinatorOptions>,
    state: Arc<Mutex<SharedState>>,
    params: SpawnSubagentParams,
    lane_id: String,
    lane_role: String,
    max_sub_calls: Option<usize>,
    cancel: CancellationToken,
) -> Result<ToolExecutionOutcome, AppError> {
    let assignment = SubagentAssignment {
        name: &params.name,
        role: params.role.as_deref(),
        focus: &params.focus,
        target_repos: params.target_repos.as_deref(),
        target_paths: params.target_paths.as_deref(),
    };
    let mut messages = vec![
        ChatMessage::system(subagent_system_prompt(
            opts.mode,
            &opts.requirement,
            opts.ai_locale,
        )),
        ChatMessage::user(subagent_first_user_message(
            &assignment,
            &opts.first_turn_json,
            opts.ai_locale,
        )),
    ];
    let agent_seen_calls = Arc::new(Mutex::new(HashSet::<String>::new()));
    let soft_max_rounds = opts
        .max_soft_rounds
        .unwrap_or(MAX_SUBAGENT_SOFT_ROUNDS)
        .max(2);
    let hard_max_rounds = match max_sub_calls {
        Some(limit) => (limit + 6).max(12),
        None => soft_max_rounds + 6,
    };

    let mut rounds: usize = 0;
    let mut sub_calls: usize = 0;
    let mut consecutive_invalid_rounds: usize = 0;
    let mut consecutive_duplicate_rounds: usize = 0;
    let mut budget_notice_rounds: usize = 0;
    let mut wrap_up_prompted = false;
    let mut leaked_markup_retried = false;
    let mut loop_guard_triggered = false;
    let mut soft_round_limit_reached = false;
    let mut context_soft_limit_reached = false;

    let inner: Result<ToolExecutionOutcome, AppError> = async {
        loop {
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
            // 上下文接近输入预算时提前收尾：再取证只会让整轮请求被硬上限拒绝。
            if opts.profile_config.max_tool_calls > 0
                && !context_soft_limit_reached
                && estimate_request_bytes(&messages, &opts.readonly_tools, &opts.profile_config)
                    >= context_soft_limit_bytes(&opts.profile_config)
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
            let result = complete(
                &opts.profile_config,
                &opts.api_key,
                &messages,
                round_tools,
                &cancel,
                |_| {},
                CompleteOptions::default(),
            )
            .await?;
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
            // 单轮取证增量上限：避免一次并行读取把 80% 软水位直接顶过硬上限。
            let round_tool_budget = (opts.profile_config.max_input_bytes / 5).max(8 * 1024);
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
        Ok(outcome) => Ok(outcome),
        Err(err) => {
            if is_fatal_provider_error(&err, &cancel) {
                return Err(err);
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
            Ok(ToolExecutionOutcome {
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
    fn rate_limit_and_budget_errors_fail_one_lane_only() {
        let cancel = CancellationToken::new();
        let rate = collate_error("RATE_LIMITED", "provider.rateLimited", &[]);
        let budget = collate_error("CONTENT_LIMIT", "provider.inputBudgetExceeded", &[]);
        let auth = collate_error("AUTH_REQUIRED", "provider.authFailed", &[]);
        assert!(!is_fatal_provider_error(&rate, &cancel));
        assert!(!is_fatal_provider_error(&budget, &cancel));
        assert!(is_fatal_provider_error(&auth, &cancel));
        cancel.cancel();
        assert!(is_fatal_provider_error(&rate, &cancel));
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
                preset_id: None,
                provider: "compatible".to_string(),
                auth_mode: None,
                env_var: None,
                max_input_bytes: 200_000,
                max_output_tokens: 1024,
                max_tool_calls: 10,
                timeout_seconds: 10,
                exclusions: Vec::new(),
                thinking: "default".to_string(),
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
}
