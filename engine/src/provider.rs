use crate::i18n::{collate_error, error_t};
use chrono::{DateTime, Utc};
use collate_core::error::AppError;
use rand::Rng;
use regex::Regex;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    sync::{Notify, oneshot},
    time::{Instant, sleep, sleep_until},
};
use tokio_util::sync::CancellationToken;
use url::Url;

pub const DEFAULT_MAX_CONTENT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_REASONING_BYTES: usize = 8 * 1024 * 1024;
pub const MIN_STREAM_WIRE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_STREAM_WIRE_BYTES: usize = 256 * 1024 * 1024;
pub const MIN_TOTAL_STREAM_TIMEOUT_MS: u64 = 600_000;
const SSE_PENDING_LIMIT_BYTES: usize = 1024 * 1024;
const MODELS_RESPONSE_LIMIT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_ARGS_BYTES: usize = 65_536;
const MAX_EXTRA_CONTENT_BYTES: usize = 512 * 1024;
/// 普通瞬断与 5xx：1 次首发 + 2 次短重试，只覆盖首字节到达前的失败。
const MAX_COMPLETION_ATTEMPTS: u32 = 3;
const RETRY_BASE_MS: u64 = 400;
const RETRY_MAX_MS: u64 = 8_000;
const RETRY_AFTER_MAX_MS: u64 = 30_000;
/// HTTP 429 专用退避：1 次首发 + 3 次重试（无头时 3s -> 6s -> 12s + 0~30% 抖动）；
/// 若服务端明确要求等待超过 60s 或属于硬配额耗尽，直接失败交给用户稍后「继续」。
const RATE_LIMIT_MAX_RETRIES: u32 = 3;
const RATE_LIMIT_BACKOFF_MS: [u64; 3] = [3_000, 6_000, 12_000];
const RATE_LIMIT_MAX_WAIT_MS: u64 = 60_000;
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
const ERROR_BODY_READ_TIMEOUT_MS: u64 = 2_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolCallFunction,
    /// 保留厂商扩展字段（如 Gemini OpenAI 兼容层在 tool_calls 上返回的
    /// `extra_content.google.thought_signature`），多轮工具调用时原样回传。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_content: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    /// 保留消息级厂商扩展字段（如 Gemini 的 `extra_content`），多轮对话时原样回传。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_content: Option<Value>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            extra_content: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            extra_content: None,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            reasoning_content: None,
            extra_content: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinitionFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolDefinitionFunction,
}

#[derive(Debug, Clone)]
pub struct Completion {
    pub message: ChatMessage,
    pub usage: Map<String, Value>,
    #[allow(dead_code)]
    pub finish_reason: String,
}

pub const DEFAULT_MAX_TOOL_CALLS: u32 = 48;
pub const DEFAULT_MAX_CONCURRENCY: u32 = 4;
pub const MAX_CONCURRENCY_LIMIT: u32 = 8;

const ADAPTIVE_SUCCESS_THRESHOLD: usize = 4;
const ADAPTIVE_IDLE_RESET_DURATION: Duration = Duration::from_secs(300);
const PROTECTIVE_COOLDOWN_MAX_MS: u64 = 15_000;
const EXHAUSTED_COOLDOWN_MS: u64 = 5_000;

/// 请求调度优先级：主代理高优先级，避免被同服务商下其他模型的子代理队列饿死。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RequestPriority {
    Lead,
    #[default]
    Subagent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitNotice {
    ConcurrencySlot,
    RateLimitCooldown { remaining_ms: u64 },
    Resumed,
}

#[derive(Clone)]
pub struct WaitNoticeCallback(Arc<dyn Fn(WaitNotice) + Send + Sync>);

impl WaitNoticeCallback {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(WaitNotice) + Send + Sync + 'static,
    {
        Self(Arc::new(f))
    }

    pub fn notify(&self, notice: WaitNotice) {
        (self.0)(notice);
    }
}

impl std::fmt::Debug for WaitNoticeCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WaitNoticeCallback(..)")
    }
}

struct BucketWaiter {
    id: u64,
    tx: oneshot::Sender<BucketPermit>,
}

struct BucketState {
    configured_cap: usize,
    cap: usize,
    last_good: Option<usize>,
    in_flight: usize,
    consecutive_successes: usize,
    epoch: u64,
    cooldown_until: Option<Instant>,
    cooldown_timer_target: Option<Instant>,
    last_activity: Instant,
    next_waiter_id: u64,
    lead_waiters: VecDeque<BucketWaiter>,
    sub_waiters: VecDeque<BucketWaiter>,
}

/// 单个服务商或模型维度的 AIMD 自适应并发桶：
/// - 遇 429 按 epoch 去重降档（有 `last_good` 回落到 `last_good`，否则折半至至少 1），并设置桶级共享冷却；
/// - 饱和状态下连续 4 次成功记录 `last_good` 并试探 `cap + 1`（不超过用户配置的上限）；
/// - 非 429 瞬时错误/取消只归还槽位，不降档；空闲 5 分钟后复位回用户配置上限；
/// - 队列按优先级（Lead > Subagent）+ 严格 FIFO 发票。
struct AdaptiveBucket {
    state: Mutex<BucketState>,
    cap_notify: Notify,
}

impl std::fmt::Debug for AdaptiveBucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("AdaptiveBucket")
            .field("configured_cap", &guard.configured_cap)
            .field("cap", &guard.cap)
            .field("last_good", &guard.last_good)
            .field("in_flight", &guard.in_flight)
            .field("epoch", &guard.epoch)
            .finish()
    }
}

struct BucketPermit {
    bucket: Arc<AdaptiveBucket>,
    acquired_epoch: u64,
    settled: bool,
}

impl std::fmt::Debug for BucketPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BucketPermit")
            .field("acquired_epoch", &self.acquired_epoch)
            .field("settled", &self.settled)
            .finish()
    }
}

impl BucketPermit {
    fn mark_succeeded(mut self) {
        self.settled = true;
        self.bucket.release_succeeded(self.acquired_epoch);
    }

    fn mark_throttled(mut self, cooldown_ms: u64) {
        self.settled = true;
        self.bucket
            .release_throttled(self.acquired_epoch, cooldown_ms);
    }
}

impl Drop for BucketPermit {
    fn drop(&mut self) {
        if !self.settled {
            self.settled = true;
            self.bucket.release_transient();
        }
    }
}

impl AdaptiveBucket {
    fn new(configured_cap: usize) -> Arc<Self> {
        let cap = configured_cap.clamp(1, MAX_CONCURRENCY_LIMIT as usize);
        Arc::new(Self {
            state: Mutex::new(BucketState {
                configured_cap: cap,
                cap,
                last_good: None,
                in_flight: 0,
                consecutive_successes: 0,
                epoch: 0,
                cooldown_until: None,
                cooldown_timer_target: None,
                last_activity: Instant::now(),
                next_waiter_id: 0,
                lead_waiters: VecDeque::new(),
                sub_waiters: VecDeque::new(),
            }),
            cap_notify: Notify::new(),
        })
    }

    fn maybe_idle_reset_locked(state: &mut BucketState, now: Instant) {
        if state.in_flight == 0
            && state.lead_waiters.is_empty()
            && state.sub_waiters.is_empty()
            && now.saturating_duration_since(state.last_activity) >= ADAPTIVE_IDLE_RESET_DURATION
            && state.cap < state.configured_cap
        {
            state.cap = state.configured_cap;
            state.last_good = None;
            state.consecutive_successes = 0;
        }
    }

    fn update_configured_cap(self: &Arc<Self>, new_cap: usize) {
        let clamped = new_cap.clamp(1, MAX_CONCURRENCY_LIMIT as usize);
        let changed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.configured_cap == clamped {
                false
            } else {
                let increased = clamped > state.cap;
                state.configured_cap = clamped;
                state.cap = clamped;
                state.last_good = state.last_good.filter(|&lg| lg < clamped);
                state.consecutive_successes = 0;
                increased
            }
        };
        if changed {
            self.cap_notify.notify_waiters();
        }
        self.dispatch_waiters();
    }

    fn current_cap(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Self::maybe_idle_reset_locked(&mut state, now);
        state.cap.max(1)
    }

    fn try_acquire(self: &Arc<Self>, priority: RequestPriority) -> Option<BucketPermit> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Self::maybe_idle_reset_locked(&mut state, now);
        if state.cooldown_until.is_some_and(|until| now < until) {
            return None;
        }
        state.cooldown_until = None;
        state.cooldown_timer_target = None;
        let queue_blocks = match priority {
            RequestPriority::Lead => !state.lead_waiters.is_empty(),
            RequestPriority::Subagent => {
                !state.lead_waiters.is_empty() || !state.sub_waiters.is_empty()
            }
        };
        if queue_blocks || state.in_flight >= state.cap {
            return None;
        }
        state.in_flight += 1;
        state.last_activity = now;
        Some(BucketPermit {
            bucket: Arc::clone(self),
            acquired_epoch: state.epoch,
            settled: false,
        })
    }

    async fn acquire<F>(
        self: &Arc<Self>,
        priority: RequestPriority,
        cancel: &CancellationToken,
        mut on_wait: F,
    ) -> Result<BucketPermit, AppError>
    where
        F: FnMut(WaitNotice),
    {
        if cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }

        let (rx, waiter_id, wait_notice, arm_timer) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            Self::maybe_idle_reset_locked(&mut state, now);
            let cooldown_rem = state
                .cooldown_until
                .and_then(|until| until.checked_duration_since(now));
            if cooldown_rem.is_none() {
                state.cooldown_until = None;
                state.cooldown_timer_target = None;
            }
            let queue_blocks = match priority {
                RequestPriority::Lead => !state.lead_waiters.is_empty(),
                RequestPriority::Subagent => {
                    !state.lead_waiters.is_empty() || !state.sub_waiters.is_empty()
                }
            };
            if cooldown_rem.is_none() && !queue_blocks && state.in_flight < state.cap {
                state.in_flight += 1;
                state.last_activity = now;
                return Ok(BucketPermit {
                    bucket: Arc::clone(self),
                    acquired_epoch: state.epoch,
                    settled: false,
                });
            }

            let (tx, rx) = oneshot::channel();
            let waiter_id = state.next_waiter_id;
            state.next_waiter_id = state.next_waiter_id.wrapping_add(1);
            let waiter = BucketWaiter { id: waiter_id, tx };
            match priority {
                RequestPriority::Lead => state.lead_waiters.push_back(waiter),
                RequestPriority::Subagent => state.sub_waiters.push_back(waiter),
            }
            let notice = match cooldown_rem {
                Some(rem) => WaitNotice::RateLimitCooldown {
                    remaining_ms: rem.as_millis() as u64,
                },
                None => WaitNotice::ConcurrencySlot,
            };
            let arm_timer = state.cooldown_until.and_then(|until| {
                if now < until && state.cooldown_timer_target != Some(until) {
                    state.cooldown_timer_target = Some(until);
                    Some(until)
                } else {
                    None
                }
            });
            (rx, waiter_id, notice, arm_timer)
        };

        if let Some(until) = arm_timer {
            self.spawn_cooldown_wakeup(until);
        }
        on_wait(wait_notice);

        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.remove_waiter(priority, waiter_id);
                // 若 dispatch 抢先将 BucketPermit 写入 oneshot，此处丢弃 rx 会自动触发
                // BucketPermit::drop 归还 in_flight，绝不泄漏槽位。
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            res = rx => match res {
                Ok(permit) => permit,
                Err(_) => return Err(collate_error("CANCELLED", "core.cancelled", &[])),
            }
        };
        if cancel.is_cancelled() {
            drop(permit);
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        Ok(permit)
    }

    fn remove_waiter(&self, priority: RequestPriority, waiter_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let queue = match priority {
            RequestPriority::Lead => &mut state.lead_waiters,
            RequestPriority::Subagent => &mut state.sub_waiters,
        };
        if let Some(pos) = queue.iter().position(|w| w.id == waiter_id) {
            queue.remove(pos);
        }
    }

    fn pop_grants_locked(
        self: &Arc<Self>,
        state: &mut BucketState,
        now: Instant,
    ) -> Vec<(oneshot::Sender<BucketPermit>, BucketPermit)> {
        let mut grants = Vec::new();
        while state.in_flight < state.cap {
            let next = state
                .lead_waiters
                .pop_front()
                .or_else(|| state.sub_waiters.pop_front());
            let Some(waiter) = next else {
                break;
            };
            state.in_flight += 1;
            state.last_activity = now;
            let permit = BucketPermit {
                bucket: Arc::clone(self),
                acquired_epoch: state.epoch,
                settled: false,
            };
            grants.push((waiter.tx, permit));
        }
        grants
    }

    fn spawn_cooldown_wakeup(self: &Arc<Self>, target: Instant) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(self);
            handle.spawn(async move {
                sleep_until(target).await;
                if let Some(bucket) = weak.upgrade() {
                    bucket.dispatch_waiters();
                }
            });
        }
    }

    fn dispatch_waiters(self: &Arc<Self>) {
        loop {
            let (grants, arm_timer) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                if let Some(until) = state.cooldown_until {
                    if now < until {
                        let has_waiters =
                            !state.lead_waiters.is_empty() || !state.sub_waiters.is_empty();
                        let arm = has_waiters && state.cooldown_timer_target != Some(until);
                        if arm {
                            state.cooldown_timer_target = Some(until);
                        }
                        (Vec::new(), arm.then_some(until))
                    } else {
                        state.cooldown_until = None;
                        state.cooldown_timer_target = None;
                        (self.pop_grants_locked(&mut state, now), None)
                    }
                } else {
                    (self.pop_grants_locked(&mut state, now), None)
                }
            };

            if let Some(until) = arm_timer {
                self.spawn_cooldown_wakeup(until);
            }

            if grants.is_empty() {
                break;
            }

            let mut any_rejected = false;
            for (tx, permit) in grants {
                if let Err(mut rejected) = tx.send(permit) {
                    rejected.settled = true;
                    {
                        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.in_flight = state.in_flight.saturating_sub(1);
                    }
                    any_rejected = true;
                }
            }
            if !any_rejected {
                break;
            }
        }
    }

    fn release_transient(self: &Arc<Self>) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.in_flight = state.in_flight.saturating_sub(1);
            state.last_activity = Instant::now();
        }
        self.dispatch_waiters();
    }

    fn release_succeeded(self: &Arc<Self>, acquired_epoch: u64) {
        let cap_increased = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let was_saturated = state.in_flight >= state.cap
                || !state.lead_waiters.is_empty()
                || !state.sub_waiters.is_empty();
            state.in_flight = state.in_flight.saturating_sub(1);
            state.last_activity = now;
            if acquired_epoch == state.epoch && state.cap < state.configured_cap && was_saturated {
                state.consecutive_successes += 1;
                if state.consecutive_successes >= ADAPTIVE_SUCCESS_THRESHOLD {
                    state.last_good = Some(state.cap);
                    state.cap = (state.cap + 1).min(state.configured_cap);
                    state.consecutive_successes = 0;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if cap_increased {
            self.cap_notify.notify_waiters();
        }
        self.dispatch_waiters();
    }

    fn release_throttled(self: &Arc<Self>, acquired_epoch: u64, cooldown_ms: u64) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            state.in_flight = state.in_flight.saturating_sub(1);
            state.last_activity = now;
            state.consecutive_successes = 0;

            // 同一并发波次（相同 epoch）只降档一次，避免并行 429 瞬间把 cap 砸穿到 1。
            if acquired_epoch == state.epoch {
                let next_cap = match state.last_good {
                    Some(lg) if state.cap > lg => lg.clamp(1, state.configured_cap),
                    _ => (state.cap / 2).max(1),
                };
                if state
                    .last_good
                    .is_some_and(|lg| lg >= next_cap && next_cap < state.cap)
                {
                    state.last_good = None;
                }
                state.cap = next_cap;
                state.epoch = state.epoch.wrapping_add(1);
            }

            if cooldown_ms > 0 {
                let candidate = now + Duration::from_millis(cooldown_ms);
                let extended = match state.cooldown_until {
                    Some(existing) if existing >= candidate => existing,
                    _ => candidate,
                };
                state.cooldown_until = Some(extended);
            }
        }
        self.dispatch_waiters();
    }
}

type BucketLimitMap<K> = Mutex<HashMap<K, Arc<AdaptiveBucket>>>;

/// 跨审查任务与子代理共享的自适应并发池：按服务商（profileId）与模型覆盖维度维护 AIMD 桶，
/// 自动把并发收敛到上游真实承受水位并共享 429 冷却期，避免同 API Key 下惊群撞限流。
#[derive(Debug, Default)]
pub struct ConcurrencyPool {
    profile_limits: BucketLimitMap<String>,
    model_limits: BucketLimitMap<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct RequestGate {
    primary: Arc<AdaptiveBucket>,
    secondary: Option<Arc<AdaptiveBucket>>,
}

#[derive(Debug)]
pub struct RequestPermit {
    primary: Option<BucketPermit>,
    secondary: Option<BucketPermit>,
}

impl RequestPermit {
    pub fn mark_succeeded(mut self) {
        if let Some(p) = self.primary.take() {
            p.mark_succeeded();
        }
        if let Some(s) = self.secondary.take() {
            s.mark_succeeded();
        }
    }

    pub fn mark_throttled(mut self, cooldown_ms: u64) {
        if let Some(p) = self.primary.take() {
            p.mark_throttled(cooldown_ms);
        }
        if let Some(s) = self.secondary.take() {
            s.mark_throttled(cooldown_ms);
        }
    }
}

impl ConcurrencyPool {
    fn get_or_update<K>(map: &BucketLimitMap<K>, key: K, limit: usize) -> Arc<AdaptiveBucket>
    where
        K: Eq + std::hash::Hash,
    {
        let bucket = {
            let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get(&key) {
                Arc::clone(existing)
            } else {
                let created = AdaptiveBucket::new(limit);
                guard.insert(key, Arc::clone(&created));
                created
            }
        };
        bucket.update_configured_cap(limit);
        bucket
    }

    /// 为单次模型调用生成自适应请求门控：
    /// - 无模型覆盖：走服务商级共享桶（同服务商下所有未覆盖模型共用槽位与冷却期）；
    /// - 模型覆盖 <= 服务商默认：同时受模型桶与服务商桶约束（不持票互等，绝不死锁）；
    /// - 模型覆盖 > 服务商默认：显式放宽该模型上限，独立走模型桶。
    ///
    /// 注：配置为 0 表示禁用子代理，但主代理自身仍需发请求，因此请求槽位下限为 1。
    pub fn gate(
        &self,
        profile_id: &str,
        model: &str,
        profile_limit: usize,
        model_override: Option<usize>,
    ) -> RequestGate {
        let profile_cap = profile_limit.clamp(1, MAX_CONCURRENCY_LIMIT as usize);
        match model_override.map(|v| v.clamp(1, MAX_CONCURRENCY_LIMIT as usize)) {
            None => RequestGate {
                primary: Self::get_or_update(
                    &self.profile_limits,
                    profile_id.to_string(),
                    profile_cap,
                ),
                secondary: None,
            },
            Some(model_cap) => {
                let model_bucket = Self::get_or_update(
                    &self.model_limits,
                    (profile_id.to_string(), model.to_string()),
                    model_cap,
                );
                if model_cap <= profile_cap {
                    let profile_bucket = Self::get_or_update(
                        &self.profile_limits,
                        profile_id.to_string(),
                        profile_cap,
                    );
                    RequestGate {
                        primary: model_bucket,
                        secondary: Some(profile_bucket),
                    }
                } else {
                    RequestGate {
                        primary: model_bucket,
                        secondary: None,
                    }
                }
            }
        }
    }
}

impl RequestGate {
    /// 当前自适应有效并发上限（供子代理调度器同步控制活跃车道数）。
    pub fn current_cap(&self) -> usize {
        let p = self.primary.current_cap();
        match &self.secondary {
            Some(sec) => p.min(sec.current_cap()),
            None => p,
        }
    }

    /// 等待自适应并发上限抬升（高于 `observed_cap`）；使用 `enable()` 避免检查与等待间丢通知。
    pub async fn wait_cap_increased(&self, observed_cap: usize) {
        let p_fut = self.primary.cap_notify.notified();
        tokio::pin!(p_fut);
        p_fut.as_mut().enable();
        match &self.secondary {
            Some(sec) => {
                let s_fut = sec.cap_notify.notified();
                tokio::pin!(s_fut);
                s_fut.as_mut().enable();
                if self.current_cap() > observed_cap {
                    return;
                }
                tokio::select! {
                    _ = p_fut => {}
                    _ = s_fut => {}
                }
            }
            None => {
                if self.current_cap() > observed_cap {
                    return;
                }
                p_fut.await;
            }
        }
    }

    #[cfg(test)]
    pub fn try_acquire(&self) -> Option<RequestPermit> {
        self.try_acquire_with_priority(RequestPriority::Subagent)
    }

    #[cfg(test)]
    pub fn try_acquire_with_priority(&self, priority: RequestPriority) -> Option<RequestPermit> {
        let primary = self.primary.try_acquire(priority)?;
        let secondary = match &self.secondary {
            Some(sec) => match sec.try_acquire(priority) {
                Some(s) => Some(s),
                None => {
                    drop(primary);
                    return None;
                }
            },
            None => None,
        };
        Some(RequestPermit {
            primary: Some(primary),
            secondary,
        })
    }

    pub async fn acquire(
        &self,
        priority: RequestPriority,
        cancel: &CancellationToken,
        on_wait: Option<&WaitNoticeCallback>,
    ) -> Result<RequestPermit, AppError> {
        let mut notified_wait = false;
        let notify = |reason: WaitNotice| {
            if let Some(cb) = on_wait {
                cb.notify(reason);
            }
        };
        loop {
            if cancel.is_cancelled() {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            let primary = self
                .primary
                .acquire(priority, cancel, |reason| {
                    notified_wait = true;
                    notify(reason);
                })
                .await?;
            let Some(sec) = self.secondary.as_ref() else {
                if notified_wait {
                    notify(WaitNotice::Resumed);
                }
                return Ok(RequestPermit {
                    primary: Some(primary),
                    secondary: None,
                });
            };
            if let Some(secondary) = sec.try_acquire(priority) {
                if notified_wait {
                    notify(WaitNotice::Resumed);
                }
                return Ok(RequestPermit {
                    primary: Some(primary),
                    secondary: Some(secondary),
                });
            }
            // 二级桶繁忙或冷却中：先释放一级槽位再等二级，绝不持票占坑。
            drop(primary);
            let secondary = sec
                .acquire(priority, cancel, |reason| {
                    notified_wait = true;
                    notify(reason);
                })
                .await?;
            if let Some(primary) = self.primary.try_acquire(priority) {
                if notified_wait {
                    notify(WaitNotice::Resumed);
                }
                return Ok(RequestPermit {
                    primary: Some(primary),
                    secondary: Some(secondary),
                });
            }
            drop(secondary);
            tokio::task::yield_now().await;
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_settings: BTreeMap<String, ModelSettings>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default)]
    pub auth_mode: Option<String>,
    #[serde(default)]
    pub env_var: Option<String>,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u64,
    #[serde(default)]
    pub max_input_bytes: usize,
    #[serde(default)]
    pub max_tool_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub exclusions: Vec<String>,
    #[serde(default = "default_thinking")]
    pub thinking: String,
    /// 运行时解析出的当前模型上下文窗口（tokens）；仅在内存生效，不落盘。
    #[serde(skip)]
    pub effective_context_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinModelSpec {
    pub context_tokens: u64,
    pub max_output_tokens: u64,
}

fn model_regexes() -> &'static [(Regex, BuiltinModelSpec)] {
    static RULES: OnceLock<Vec<(Regex, BuiltinModelSpec)>> = OnceLock::new();
    RULES.get_or_init(|| {
        let defs: &[(&str, u64, u64)] = &[
            (
                r"(?i)(?:deepseek[-_.]?(?:v4(?:\.\d+)?[-_.]?)?flash|deepseek[-_.]?v4[-_.]?pro)",
                1_000_000,
                32_768,
            ),
            (r"(?i)deepseek[-_.]?(?:r1|reasoner)", 128_000, 16_384),
            (r"(?i)deepseek[-_.]?(?:v3|chat)", 128_000, 8_192),
            (r"(?i)^glm-5(?:\.\d+)?", 1_000_000, 32_768),
            (r"(?i)^glm-4\.7", 200_000, 16_384),
            (r"(?i)^gpt-6(?:\.\d+)?", 1_000_000, 32_768),
            (r"(?i)^gpt-5", 400_000, 32_768),
            (r"(?i)^o[134](?:[-_.]|$)", 200_000, 32_768),
            (r"(?i)^gpt-4\.1", 1_000_000, 32_768),
            (r"(?i)^gpt-4o", 128_000, 16_384),
            (
                r"(?i)claude[-_.]?(?:sonnet|opus|haiku|fable|3\.7|4|5)",
                200_000,
                16_384,
            ),
            (r"(?i)gemini[-_.]?(?:2\.5|3|4)", 1_000_000, 32_768),
            (r"(?i)^qwen(?:3\.[7-9]|4)(?:[-_.]|$)", 1_000_000, 32_768),
            (r"(?i)qwen3[-_.]?coder[-_.]?plus", 1_000_000, 32_768),
            (r"(?i)qwen3[-_.]?coder", 256_000, 16_384),
            (r"(?i)^qwq(?:[-_.]|$)", 128_000, 16_384),
            (r"(?i)^qwen[-_.]?max(?:[-_.]|$)", 128_000, 8_192),
            (
                r"(?i)^doubao[-_.]?seed[-_.]?(?:2|evolving)",
                1_000_000,
                32_768,
            ),
            (r"(?i)^doubao[-_.]?seed[-_.]?1", 256_000, 16_384),
        ];
        defs.iter()
            .filter_map(|&(pat, ctx, out)| {
                Regex::new(pat).ok().map(|re| {
                    (
                        re,
                        BuiltinModelSpec {
                            context_tokens: ctx,
                            max_output_tokens: out,
                        },
                    )
                })
            })
            .collect()
    })
}

/// 与前端 `shared/models.ts` 保持一致的内置模型规格匹配，供运行时按实际模型解析上下文与输出上限。
pub fn lookup_builtin_model_spec(model_id: &str) -> Option<BuiltinModelSpec> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_slash = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let bare = after_slash.strip_suffix(":free").unwrap_or(after_slash);
    model_regexes()
        .iter()
        .find(|(re, _)| re.is_match(bare))
        .map(|(_, spec)| *spec)
}

impl ProfileConfig {
    /// 按最终执行的模型 ID 合并「模型级覆盖 → 内置规格 → 服务商默认」，避免同服务商多模型互相串参数。
    pub fn apply_model_settings(&mut self, model_override: Option<&str>) {
        if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.model = m.to_string();
        }
        let model_cfg = self.model_settings.get(&self.model).cloned();
        let builtin = lookup_builtin_model_spec(&self.model);

        let context_tokens = model_cfg
            .as_ref()
            .and_then(|s| s.context_tokens)
            .filter(|&v| v > 0)
            .or_else(|| builtin.map(|b| b.context_tokens));
        self.effective_context_tokens = context_tokens;

        let mut output_tokens = model_cfg
            .as_ref()
            .and_then(|s| s.max_output_tokens)
            .filter(|&v| v > 0)
            .or_else(|| builtin.map(|b| b.max_output_tokens))
            .unwrap_or_else(|| {
                if self.max_output_tokens > 0 {
                    self.max_output_tokens
                } else {
                    default_max_output_tokens()
                }
            });
        if let Some(ctx) = context_tokens
            && output_tokens >= ctx
        {
            output_tokens = (ctx / 2).max(256);
        }
        self.max_output_tokens = output_tokens;

        if let Some(thinking) = model_cfg
            .as_ref()
            .and_then(|s| s.thinking.as_deref())
            .filter(|t| is_valid_thinking_mode(t))
        {
            self.thinking = thinking.to_string();
        }

        if let Some(tools_enabled) = model_cfg.as_ref().and_then(|s| s.tools_enabled) {
            if !tools_enabled {
                self.max_tool_calls = 0;
            } else if self.max_tool_calls == 0 {
                self.max_tool_calls = DEFAULT_MAX_TOOL_CALLS;
            }
        }
    }

    pub fn provider_max_concurrency(&self) -> u32 {
        self.max_concurrency
            .unwrap_or(DEFAULT_MAX_CONCURRENCY)
            .min(MAX_CONCURRENCY_LIMIT)
    }

    pub fn model_max_concurrency_override(&self) -> Option<u32> {
        self.model_settings
            .get(&self.model)
            .and_then(|s| s.max_concurrency)
            .map(|v| v.min(MAX_CONCURRENCY_LIMIT))
    }

    pub fn effective_max_concurrency(&self) -> u32 {
        self.model_max_concurrency_override()
            .unwrap_or_else(|| self.provider_max_concurrency())
    }
}

fn default_provider() -> String {
    "compatible".to_string()
}

fn default_max_output_tokens() -> u64 {
    16_384
}

fn default_timeout_seconds() -> u64 {
    240
}

fn is_valid_thinking_mode(mode: &str) -> bool {
    matches!(
        mode,
        "default" | "enabled" | "disabled" | "low" | "medium" | "high" | "xhigh" | "max"
    )
}

fn default_thinking() -> String {
    "default".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteModelInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryNotice {
    pub status: u16,
    pub attempt: u32,
    pub max_retries: u32,
    pub delay_ms: u64,
}

#[derive(Clone)]
pub struct RetryNoticeCallback(Arc<dyn Fn(RetryNotice) + Send + Sync>);

impl RetryNoticeCallback {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(RetryNotice) + Send + Sync + 'static,
    {
        Self(Arc::new(f))
    }

    pub fn notify(&self, notice: RetryNotice) {
        (self.0)(notice);
    }
}

impl std::fmt::Debug for RetryNoticeCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RetryNoticeCallback(..)")
    }
}

#[derive(Debug, Clone, Default)]
pub struct CompleteOptions {
    pub max_content_bytes: Option<usize>,
    pub max_reasoning_bytes: Option<usize>,
    pub max_wire_bytes: Option<usize>,
    pub idle_timeout_ms: Option<u64>,
    pub total_timeout_ms: Option<u64>,
    pub rate_limit_max_retries: Option<u32>,
    pub rate_limit_max_wait_ms: Option<u64>,
    pub on_retry: Option<RetryNoticeCallback>,
    pub request_gate: Option<RequestGate>,
    pub request_priority: RequestPriority,
    pub on_wait: Option<WaitNoticeCallback>,
}

fn http_client() -> Result<&'static reqwest::Client, AppError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    match CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(Policy::none())
            .build()
            .map_err(|e| e.to_string())
    }) {
        Ok(client) => Ok(client),
        Err(err) => Err(AppError::i18n(
            "NETWORK_ERROR",
            "provider.connectFailed",
            err.clone(),
        )),
    }
}

pub fn endpoint(base: &str) -> Result<Url, AppError> {
    let mut url = Url::parse(base)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "provider.invalidUrl", &[]))?;
    let local_http = url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.scheme() != "https" && !local_http)
    {
        return Err(collate_error("INVALID_ARGUMENT", "provider.unsafeUrl", &[]));
    }
    let trimmed = url.path().trim_end_matches('/');
    let next_path = format!("{trimmed}/chat/completions");
    url.set_path(&next_path);
    Ok(url)
}

pub fn models_endpoint(base: &str) -> Result<Url, AppError> {
    let mut url = endpoint(base)?;
    let path = url.path().to_string();
    if let Some(prefix) = path.strip_suffix("/chat/completions") {
        url.set_path(&format!("{prefix}/models"));
    }
    Ok(url)
}

pub async fn fetch_models(
    base_url: &str,
    key: &str,
    cancel: &CancellationToken,
) -> Result<Vec<RemoteModelInfo>, AppError> {
    if cancel.is_cancelled() {
        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
    }
    let url = models_endpoint(base_url)?;
    let client = http_client()?;
    let mut req = client.get(url).header("Accept", "application/json");
    if !key.is_empty() {
        req = req.header("Authorization", format!("Bearer {key}"));
    }

    let timeout = Duration::from_secs(15);
    let response = tokio::select! {
        _ = cancel.cancelled() => {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        res = tokio::time::timeout(timeout, req.send()) => {
            match res {
                Ok(Ok(resp)) => resp,
                Ok(Err(_)) => {
                    return Err(collate_error("NETWORK_ERROR", "provider.connectFailed", &[]));
                }
                Err(_) => {
                    return Err(collate_error("NETWORK_ERROR", "provider.fetchModelsTimeout", &[]));
                }
            }
        }
    };

    let status = response.status().as_u16();
    if !response.status().is_success() {
        let code = if status == 401 || status == 403 {
            "AUTH_REQUIRED"
        } else if status == 404 {
            "UNSUPPORTED_CAPABILITY"
        } else {
            "PROVIDER_ERROR"
        };
        let key_name = if status == 404 {
            "provider.modelsUnsupported"
        } else if status == 401 || status == 403 {
            "provider.modelsAuthFailed"
        } else {
            "provider.modelsHttpError"
        };
        if status == 404 {
            return Err(collate_error(code, key_name, &[]));
        }
        let status_str = status.to_string();
        return Err(collate_error(code, key_name, &[("status", &status_str)]));
    }

    // 边读边控字节上限，防止恶意大响应撑爆内存。
    let mut response = response;
    let mut body = Vec::new();
    let deadline = Instant::now() + timeout;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            _ = sleep_until(deadline) => {
                return Err(collate_error("NETWORK_ERROR", "provider.fetchModelsTimeout", &[]));
            }
            chunk = response.chunk() => {
                match chunk {
                    Ok(Some(bytes)) => {
                        if body.len() + bytes.len() > MODELS_RESPONSE_LIMIT_BYTES {
                            return Err(collate_error("CONTENT_LIMIT", "provider.modelsResponseTooLarge", &[]));
                        }
                        body.extend_from_slice(&bytes);
                    }
                    Ok(None) => break,
                    Err(_) => {
                        return Err(collate_error("NETWORK_ERROR", "provider.connectFailed", &[]));
                    }
                }
            }
        }
    }

    let payload: Value = serde_json::from_slice(&body).map_err(|_| {
        collate_error(
            "PROVIDER_PROTOCOL_ERROR",
            "provider.modelsInvalidFormat",
            &[],
        )
    })?;
    let raw_list: &[Value] = if let Some(arr) = payload.as_array() {
        arr
    } else if let Some(arr) = payload.get("data").and_then(Value::as_array) {
        arr
    } else if let Some(arr) = payload.get("models").and_then(Value::as_array) {
        arr
    } else {
        &[]
    };

    let mut seen: BTreeMap<String, RemoteModelInfo> = BTreeMap::new();
    for item in raw_list {
        let Some(rec) = item.as_object() else {
            continue;
        };
        let raw_id = rec
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| rec.get("name").and_then(Value::as_str))
            .unwrap_or("");
        let model_id = raw_id.trim();
        if model_id.is_empty() || model_id.len() > 200 {
            continue;
        }
        let ctx = [
            rec.get("context_length"),
            rec.get("max_context_length"),
            rec.get("context_window"),
            rec.get("input_token_limit"),
        ]
        .into_iter()
        .flatten()
        .find_map(|v| {
            v.as_u64().filter(|n| *n > 0).or_else(|| {
                v.as_f64()
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .map(|n| n as u64)
            })
        });
        seen.entry(model_id.to_string()).or_insert(RemoteModelInfo {
            id: model_id.to_string(),
            context_tokens: ctx,
        });
    }
    Ok(seen.into_values().collect())
}

pub fn is_excluded(path: &str, patterns: &[String]) -> bool {
    collate_core::util::excluded_by_patterns(patterns, path.as_bytes())
}

/// 增量 UTF-8 与 SSE 分帧解码器：正确处理跨网络包截断的多字节 UTF-8 与 CRLF/LF 分隔。
#[derive(Default)]
pub struct SseDecoder {
    utf8_buf: Vec<u8>,
    pending: String,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self {
            utf8_buf: Vec::new(),
            pending: String::new(),
        }
    }

    fn push_utf8(&mut self, chunk: &[u8], final_chunk: bool) -> Result<(), AppError> {
        if !chunk.is_empty() {
            self.utf8_buf.extend_from_slice(chunk);
        }
        if self.utf8_buf.is_empty() {
            return Ok(());
        }
        match std::str::from_utf8(&self.utf8_buf) {
            Ok(s) => {
                self.pending.push_str(s);
                self.utf8_buf.clear();
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0 {
                    // SAFETY: `from_utf8` verified `..valid` is valid UTF-8.
                    let prefix =
                        std::str::from_utf8(&self.utf8_buf[..valid]).expect("valid UTF-8 prefix");
                    self.pending.push_str(prefix);
                    self.utf8_buf.drain(..valid);
                }
                if err.error_len().is_some() || final_chunk {
                    return Err(collate_error(
                        "PROVIDER_PROTOCOL_ERROR",
                        "provider.invalidStreamJson",
                        &[],
                    ));
                }
                // 末尾为不完整的多字节 UTF-8 序列，等待下一个 chunk 拼齐。
            }
        }
        Ok(())
    }

    pub fn feed(&mut self, chunk: &[u8], final_chunk: bool) -> Result<Vec<String>, AppError> {
        self.push_utf8(chunk, final_chunk)?;
        if self.pending.len() > SSE_PENDING_LIMIT_BYTES {
            return Err(collate_error(
                "CONTENT_LIMIT",
                "provider.sseEventLimit",
                &[],
            ));
        }
        let mut events = Vec::new();
        while let Some((start, end)) = find_sse_delimiter(&self.pending) {
            let block = self.pending[..start].to_string();
            self.pending.drain(..end);
            let mut data_lines = Vec::new();
            for raw_line in block.split('\n') {
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
                }
            }
            if !data_lines.is_empty() {
                events.push(data_lines.join("\n"));
            }
        }
        if final_chunk && !self.pending.trim().is_empty() {
            return Err(collate_error(
                "INCOMPLETE_OUTPUT",
                "provider.sseTruncated",
                &[],
            ));
        }
        Ok(events)
    }
}

fn find_sse_delimiter(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        // 匹配 \r?\n\r?\n
        let after_first = if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
            i + 2
        } else if bytes[i] == b'\n' {
            i + 1
        } else {
            i += 1;
            continue;
        };
        if after_first < len {
            if bytes[after_first] == b'\r'
                && after_first + 1 < len
                && bytes[after_first + 1] == b'\n'
            {
                return Some((i, after_first + 2));
            }
            if bytes[after_first] == b'\n' {
                return Some((i, after_first + 1));
            }
        }
        i = after_first;
    }
    None
}

/// 按 maxOutputTokens 动态计算 SSE 原始流字节兜底上限，避免思考模型的 JSON 信封膨胀误杀。
pub fn compute_max_wire_bytes(max_output_tokens: u64) -> usize {
    let tokens = if max_output_tokens > 0 {
        max_output_tokens
    } else {
        16_384
    };
    let scaled = (tokens as usize).saturating_mul(1024);
    scaled.clamp(MIN_STREAM_WIRE_BYTES, MAX_STREAM_WIRE_BYTES)
}

/// 配置为 0 时禁用工具（返回 Some(0)），配置 > 0 时返回 None（不设人工次数上限，靠去重循环护栏兜底）。
pub fn compute_effective_tool_budget(configured_max: u32) -> Option<usize> {
    if configured_max == 0 { Some(0) } else { None }
}

fn strip_code_fences_re() -> (&'static Regex, &'static Regex, &'static Regex) {
    static BACKTICK_FENCE: OnceLock<Regex> = OnceLock::new();
    static TILDE_FENCE: OnceLock<Regex> = OnceLock::new();
    static INLINE_CODE: OnceLock<Regex> = OnceLock::new();
    (
        BACKTICK_FENCE.get_or_init(|| Regex::new(r"(?s)```.*?```").expect("valid regex")),
        TILDE_FENCE.get_or_init(|| Regex::new(r"(?s)~~~.*?~~~").expect("valid regex")),
        INLINE_CODE.get_or_init(|| Regex::new(r"`[^`\n]+`").expect("valid regex")),
    )
}

fn leaked_markup_res() -> (&'static Regex, &'static Regex, &'static Regex) {
    static DSML_LINE: OnceLock<Regex> = OnceLock::new();
    static DSML_INVOKE: OnceLock<Regex> = OnceLock::new();
    static RAW_TAG: OnceLock<Regex> = OnceLock::new();
    (
        DSML_LINE.get_or_init(|| {
            Regex::new(r"(?im)^\s*<[|｜]{1,2}\s*DSML\s*[|｜]{1,2}\s*(?:function_calls|calls|invoke|parameter)\b")
                .expect("valid regex")
        }),
        DSML_INVOKE.get_or_init(|| {
            Regex::new(r"(?i)<[|｜]{1,2}\s*DSML\s*[|｜]{1,2}\s*invoke\s+name\s*=").expect("valid regex")
        }),
        RAW_TAG.get_or_init(|| {
            Regex::new(r"(?im)^\s*<\|(?:tool_calls_section_begin|tool_call_begin|function_call)\|>")
                .expect("valid regex")
        }),
    )
}

fn has_leaked_xml_tool_call(stripped: &str) -> bool {
    let lower = stripped.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find("<tool_call>") {
        let abs = offset + pos + "<tool_call>".len();
        let rest = &stripped[abs..];
        let trimmed = rest.trim_start();
        if let Some(after_brace) = trimmed.strip_prefix('{') {
            // 仅在 1000 字节窗口且不跨空行段落的范围内检查 `"name" :`
            let limit = after_brace.floor_char_boundary(after_brace.len().min(1000));
            let window = &after_brace[..limit];
            let paragraph_end = window
                .find("\n\n")
                .into_iter()
                .chain(window.find("\r\n\r\n"))
                .min()
                .unwrap_or(window.len());
            let slice = &window[..paragraph_end];
            if let Some(name_idx) = slice.find("\"name\"") {
                let after_name = slice[name_idx + "\"name\"".len()..].trim_start();
                if after_name.starts_with(':') {
                    return true;
                }
            }
        }
        offset = abs;
    }
    false
}

/// 检测模型正文是否泄漏未执行的原始工具调用协议标记（排除围栏代码块与行内代码）。
pub fn contains_leaked_tool_markup(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let (bt_fence, tilde_fence, inline_code) = strip_code_fences_re();
    let s1 = bt_fence.replace_all(text, "");
    let s2 = tilde_fence.replace_all(&s1, "");
    let stripped = inline_code.replace_all(&s2, "");
    let (dsml_line, dsml_invoke, raw_tag) = leaked_markup_res();
    dsml_line.is_match(&stripped)
        || dsml_invoke.is_match(&stripped)
        || raw_tag.is_match(&stripped)
        || has_leaked_xml_tool_call(&stripped)
}

fn bare_model_id(model: &str) -> String {
    let normalized = model.trim().to_ascii_lowercase();
    let without_vendor = normalized
        .rsplit_once('/')
        .map_or(normalized.as_str(), |(_, tail)| tail);
    without_vendor
        .split_once(':')
        .map_or(without_vendor, |(head, _)| head)
        .to_string()
}

fn model_has_prefix(bare: &str, prefix: &str) -> bool {
    bare == prefix
        || bare
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
}

fn is_legacy_o_series(bare: &str) -> bool {
    model_has_prefix(bare, "o1") || model_has_prefix(bare, "o3") || model_has_prefix(bare, "o4")
}

fn openai_supports_max(model: &str) -> bool {
    let bare = bare_model_id(model);
    model_has_prefix(&bare, "gpt-6")
}

fn openai_supports_xhigh(model: &str) -> bool {
    let bare = bare_model_id(model);
    if model_has_prefix(&bare, "gpt-6") {
        return true;
    }
    if let Some(rest) = bare.strip_prefix("gpt-5.") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(minor) = digits.parse::<u32>() {
            return minor >= 2;
        }
    }
    false
}

fn openai_disabled_effort(model: &str) -> Option<&'static str> {
    let bare = bare_model_id(model);
    if model_has_prefix(&bare, "gpt-4")
        || model_has_prefix(&bare, "gpt-4o")
        || model_has_prefix(&bare, "gpt-3")
    {
        return None;
    }
    if is_legacy_o_series(&bare) || (model_has_prefix(&bare, "gpt-6") && bare.contains("astra")) {
        return Some("low");
    }
    if bare == "gpt-5" || bare.starts_with("gpt-5-") {
        return Some("minimal");
    }
    Some("none")
}

fn gemini_supports_xhigh(model: &str) -> bool {
    let bare = bare_model_id(model);
    model_has_prefix(&bare, "gemini-4") && (bare.contains("neon") || bare.contains("hydrogen"))
}

fn gemini_disabled_effort(model: &str) -> &'static str {
    let bare = bare_model_id(model);
    if model_has_prefix(&bare, "gemini-2.5") || model_has_prefix(&bare, "gemini-2") {
        "none"
    } else {
        "minimal"
    }
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// OpenAI 新一代与 o 系列推理模型在 Chat Completions 接口中已废弃 `max_tokens`，
/// 传 `max_tokens` 会直接返回 HTTP 400，需改传 `max_completion_tokens`。
pub fn uses_max_completion_tokens(provider: &str, model: &str) -> bool {
    if provider != "compatible" {
        return false;
    }
    let bare = bare_model_id(model);
    model_has_prefix(&bare, "gpt-5")
        || model_has_prefix(&bare, "gpt-6")
        || model_has_prefix(&bare, "o1")
        || model_has_prefix(&bare, "o3")
        || model_has_prefix(&bare, "o4")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThinkingDialect {
    DeepSeek,
    Glm,
    Volcengine,
    DashScope,
    SiliconFlow,
    Gemini,
    OpenAi,
    Compatible,
}

fn detect_thinking_dialect(config: &ProfileConfig) -> ThinkingDialect {
    let preset = config.preset_id.as_deref();
    let host = Url::parse(&config.base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let host = host.as_deref().unwrap_or("");

    if config.provider == "deepseek"
        || preset == Some("deepseek")
        || host_matches_domain(host, "deepseek.com")
    {
        return ThinkingDialect::DeepSeek;
    }
    if config.provider == "glm"
        || preset == Some("glm")
        || host_matches_domain(host, "bigmodel.cn")
        || host_matches_domain(host, "z.ai")
    {
        return ThinkingDialect::Glm;
    }
    if preset == Some("volcengine") || host_matches_domain(host, "volces.com") {
        return ThinkingDialect::Volcengine;
    }
    if preset == Some("dashscope")
        || matches!(
            host,
            "dashscope.aliyuncs.com" | "dashscope-intl.aliyuncs.com" | "dashscope-us.aliyuncs.com"
        )
    {
        return ThinkingDialect::DashScope;
    }
    if preset == Some("siliconflow")
        || host_matches_domain(host, "siliconflow.cn")
        || host_matches_domain(host, "siliconflow.com")
    {
        return ThinkingDialect::SiliconFlow;
    }
    if preset == Some("gemini") || host == "generativelanguage.googleapis.com" {
        return ThinkingDialect::Gemini;
    }
    if preset == Some("openai") || host == "api.openai.com" {
        return ThinkingDialect::OpenAi;
    }
    ThinkingDialect::Compatible
}

fn fixed_thinking_budget(mode: &str) -> Option<u64> {
    match mode {
        "low" => Some(2_048),
        "medium" => Some(8_192),
        "high" => Some(16_384),
        "xhigh" => Some(24_576),
        "max" => Some(32_768),
        _ => None,
    }
}

/// 按目标服务商协议将统一的 `thinking` 配置（开关与思考强度）映射为上游请求字段。
fn apply_thinking_params(obj: &mut Map<String, Value>, config: &ProfileConfig) {
    let mode = config.thinking.trim();
    if mode.is_empty() || mode == "default" {
        return;
    }
    let dialect = detect_thinking_dialect(config);
    match dialect {
        ThinkingDialect::DeepSeek => match mode {
            "disabled" => {
                obj.insert("thinking".to_string(), json!({ "type": "disabled" }));
            }
            "enabled" => {
                obj.insert("thinking".to_string(), json!({ "type": "enabled" }));
            }
            "low" | "medium" | "high" | "xhigh" | "max" => {
                obj.insert("thinking".to_string(), json!({ "type": "enabled" }));
                let effort = if mode == "xhigh" { "high" } else { mode };
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
            _ => {}
        },
        ThinkingDialect::Glm => match mode {
            "disabled" => {
                obj.insert("thinking".to_string(), json!({ "type": "disabled" }));
            }
            "enabled" => {
                obj.insert("thinking".to_string(), json!({ "type": "enabled" }));
            }
            "low" | "medium" | "high" | "xhigh" | "max" => {
                obj.insert("thinking".to_string(), json!({ "type": "enabled" }));
                let effort = match mode {
                    "low" => "low",
                    "max" => "max",
                    _ => "high",
                };
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
            _ => {}
        },
        ThinkingDialect::Volcengine => match mode {
            "disabled" => {
                obj.insert("thinking".to_string(), json!({ "type": "disabled" }));
            }
            "enabled" => {
                obj.insert("thinking".to_string(), json!({ "type": "enabled" }));
            }
            "low" | "medium" | "high" | "xhigh" | "max" => {
                obj.insert("thinking".to_string(), json!({ "type": "enabled" }));
                let effort = match mode {
                    "low" | "medium" => mode,
                    _ => "high",
                };
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
            _ => {}
        },
        ThinkingDialect::DashScope => match mode {
            "disabled" => {
                obj.insert("enable_thinking".to_string(), json!(false));
            }
            "enabled" => {
                obj.insert("enable_thinking".to_string(), json!(true));
            }
            "low" | "medium" | "high" | "xhigh" | "max" => {
                obj.insert("enable_thinking".to_string(), json!(true));
                if let Some(budget) = fixed_thinking_budget(mode) {
                    obj.insert("thinking_budget".to_string(), json!(budget));
                }
            }
            _ => {}
        },
        ThinkingDialect::SiliconFlow => match mode {
            "disabled" => {
                obj.insert("enable_thinking".to_string(), json!(false));
            }
            "enabled" => {
                obj.insert("enable_thinking".to_string(), json!(true));
            }
            "low" | "medium" | "high" | "xhigh" | "max" => {
                obj.insert("enable_thinking".to_string(), json!(true));
                if let Some(budget) = fixed_thinking_budget(mode) {
                    obj.insert("thinking_budget".to_string(), json!(budget));
                }
                if mode == "max" {
                    obj.insert("reasoning_effort".to_string(), json!("max"));
                }
            }
            _ => {}
        },
        ThinkingDialect::Gemini => {
            let effort = match mode {
                "disabled" => Some(gemini_disabled_effort(&config.model)),
                "enabled" => Some("medium"),
                "low" | "medium" | "high" => Some(mode),
                "xhigh" | "max" => Some(if gemini_supports_xhigh(&config.model) {
                    "xhigh"
                } else {
                    "high"
                }),
                _ => None,
            };
            if let Some(effort) = effort {
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
        }
        ThinkingDialect::OpenAi => {
            let effort = match mode {
                "disabled" => openai_disabled_effort(&config.model),
                "enabled" => Some("medium"),
                "low" | "medium" | "high" => Some(mode),
                "xhigh" => Some(if openai_supports_xhigh(&config.model) {
                    "xhigh"
                } else {
                    "high"
                }),
                "max" => Some(if openai_supports_max(&config.model) {
                    "max"
                } else if openai_supports_xhigh(&config.model) {
                    "xhigh"
                } else {
                    "high"
                }),
                _ => None,
            };
            if let Some(effort) = effort {
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
        }
        ThinkingDialect::Compatible => {
            let effort = match mode {
                "disabled" => Some("none"),
                "enabled" => Some("medium"),
                "low" | "medium" | "high" | "xhigh" | "max" => Some(mode),
                _ => None,
            };
            if let Some(effort) = effort {
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
        }
    }
}

/// 构造 Chat Completions 请求体；`complete` 与上下文水位估算共用同一口径。
fn build_request(
    config: &ProfileConfig,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
) -> Value {
    let max_tokens_key = if uses_max_completion_tokens(&config.provider, &config.model) {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let mut request = json!({
        "model": config.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if let Some(obj) = request.as_object_mut() {
        obj.insert(max_tokens_key.to_string(), json!(config.max_output_tokens));
        if !tools.is_empty() {
            obj.insert(
                "tools".to_string(),
                serde_json::to_value(tools).unwrap_or(Value::Null),
            );
            obj.insert("tool_choice".to_string(), json!("auto"));
        }
        apply_thinking_params(obj, config);
    }
    request
}

/// 请求体的近似字节数，用于调用前的上下文水位判断；硬上限仍由 `complete` 把关。
pub fn estimate_request_bytes(
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    config: &ProfileConfig,
) -> usize {
    serde_json::to_string(&build_request(config, messages, tools))
        .map(|body| body.len())
        .unwrap_or(usize::MAX)
}

/// 按模型真实上下文窗口计算 80% 提前收尾的 token 软水位（未知模型返回 `None`，回退纯字节水位）。
pub fn context_soft_limit_tokens(config: &ProfileConfig) -> Option<u64> {
    let ctx = config.effective_context_tokens?;
    let available = ctx.saturating_sub(config.max_output_tokens).max(4096);
    Some(available.saturating_mul(4) / 5)
}

/// 从模型返回的 `usage` 中提取单轮实际输入 token 数（兼容 OpenAI `prompt_tokens` 与 `input_tokens`）。
pub fn extract_prompt_tokens(usage: &Map<String, Value>) -> Option<u64> {
    usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
}

/// 上下文软水位（字节）：
/// - 已知模型上下文窗口时，按可用输入 token 的 80%（约 3.5 bytes/token）与本地请求体护栏的 80% 取较小值，
///   确保 32K/128K 小窗口模型也能及时收尾，不被 4MB 全局请求体护栏掩盖；
/// - 未知模型沿用 `max_input_bytes * 80%`。
pub fn context_soft_limit_bytes(config: &ProfileConfig) -> usize {
    let wire_soft = config.max_input_bytes.saturating_mul(4) / 5;
    let Some(soft_tokens) = context_soft_limit_tokens(config) else {
        return wire_soft;
    };
    let token_soft_bytes = usize::try_from(soft_tokens.saturating_mul(7) / 2)
        .unwrap_or(usize::MAX)
        .max(16 * 1024);
    wire_soft.min(token_soft_bytes)
}

fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504 | 529)
}

fn parse_non_negative_ms(val: f64, multiplier: f64) -> Option<u64> {
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let ms = (val * multiplier).ceil();
    if !ms.is_finite() || ms < 0.0 {
        return None;
    }
    if ms >= u64::MAX as f64 {
        Some(u64::MAX)
    } else {
        Some(ms as u64)
    }
}

/// 解析 `12s`、`450ms`、`1m30s`、`2.5s`、`24h` 等持续时间字符串为毫秒。
fn parse_duration_hint_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut total_ms: f64 = 0.0;
    let mut matched = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let num_start = i;
        let mut seen_digit = false;
        let mut seen_dot = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_digit() {
                seen_digit = true;
                i += 1;
            } else if b == b'.' && !seen_dot {
                seen_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if !seen_digit {
            return None;
        }
        let num: f64 = s[num_start..i].parse().ok()?;
        let rest = &s[i..];
        let (unit_len, factor_ms) = if rest.starts_with("ms") {
            (2, 1.0)
        } else if rest.starts_with('s') {
            (1, 1_000.0)
        } else if rest.starts_with('m') {
            (1, 60_000.0)
        } else if rest.starts_with('h') {
            (1, 3_600_000.0)
        } else if rest.starts_with('d') {
            (1, 86_400_000.0)
        } else {
            return None;
        };
        total_ms += num * factor_ms;
        i += unit_len;
        matched = true;
    }
    if !matched {
        return None;
    }
    parse_non_negative_ms(total_ms, 1.0)
}

fn parse_retry_after_header_ms(raw: &str, now: DateTime<Utc>) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<f64>() {
        return parse_non_negative_ms(secs, 1_000.0);
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let diff = (dt.with_timezone(&Utc) - now).num_milliseconds();
        return Some(diff.max(0) as u64);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        let diff = (dt.with_timezone(&Utc) - now).num_milliseconds();
        return Some(diff.max(0) as u64);
    }
    None
}

fn parse_reset_header_ms(raw: &str, now: DateTime<Utc>) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(ms) = parse_duration_hint_ms(trimmed) {
        return Some(ms);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        let diff = (dt.with_timezone(&Utc) - now).num_milliseconds();
        return Some(diff.max(0) as u64);
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let diff = (dt.with_timezone(&Utc) - now).num_milliseconds();
        return Some(diff.max(0) as u64);
    }
    if let Ok(val) = trimmed.parse::<f64>() {
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        if val >= 1_000_000_000.0 {
            let diff_secs = (val - now.timestamp() as f64).max(0.0);
            return parse_non_negative_ms(diff_secs, 1_000.0);
        }
        return parse_non_negative_ms(val, 1_000.0);
    }
    None
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let now = Utc::now();
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .and_then(|v| parse_non_negative_ms(v, 1.0))
    {
        return Some(ms.min(RETRY_AFTER_MAX_MS));
    }
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_retry_after_header_ms(value, now))
        .map(|ms| ms.min(RETRY_AFTER_MAX_MS))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RateLimitHeaderDelay {
    /// 服务端明确要求的强制等待时间（`retry-after-ms`、`Retry-After` 或 `remaining <= 0` 的耗尽桶）。
    authoritative_ms: Option<u64>,
    /// 缺少对应 `remaining` 头的裸 reset 提示（仅供参考，不抢占响应体重试时间，也不直接触发长等待终态失败）。
    hint_ms: Option<u64>,
}

/// 解析 429 响应头中的等待建议：区分强制等待（Retry-After / 耗尽桶）与无 remaining 佐证的参考提示；
/// 明确带有 `remaining > 0` 的未耗尽桶一律忽略，避免按小时/按天窗口的未耗尽配额误杀可恢复限流。
fn parse_rate_limit_header_delay(
    headers: &reqwest::header::HeaderMap,
    now: DateTime<Utc>,
) -> RateLimitHeaderDelay {
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .and_then(|v| parse_non_negative_ms(v, 1.0))
    {
        return RateLimitHeaderDelay {
            authoritative_ms: Some(ms),
            hint_ms: None,
        };
    }
    if let Some(ms) = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after_header_ms(v, now))
    {
        return RateLimitHeaderDelay {
            authoritative_ms: Some(ms),
            hint_ms: None,
        };
    }

    const RESET_PAIRS: [(&str, &str); 7] = [
        (
            "x-ratelimit-remaining-requests",
            "x-ratelimit-reset-requests",
        ),
        ("x-ratelimit-remaining-tokens", "x-ratelimit-reset-tokens"),
        (
            "anthropic-ratelimit-requests-remaining",
            "anthropic-ratelimit-requests-reset",
        ),
        (
            "anthropic-ratelimit-tokens-remaining",
            "anthropic-ratelimit-tokens-reset",
        ),
        (
            "anthropic-ratelimit-input-tokens-remaining",
            "anthropic-ratelimit-input-tokens-reset",
        ),
        (
            "anthropic-ratelimit-output-tokens-remaining",
            "anthropic-ratelimit-output-tokens-reset",
        ),
        ("x-ratelimit-remaining", "x-ratelimit-reset"),
    ];

    let mut exhausted_max: Option<u64> = None;
    let mut unpaired_min: Option<u64> = None;
    for (rem_name, reset_name) in RESET_PAIRS {
        let Some(reset_ms) = headers
            .get(reset_name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| parse_reset_header_ms(v, now))
        else {
            continue;
        };
        match headers
            .get(rem_name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<i64>().ok())
        {
            Some(rem) if rem <= 0 => {
                exhausted_max = Some(exhausted_max.map_or(reset_ms, |prev| prev.max(reset_ms)));
            }
            Some(_) => {
                // 配额桶明确未耗尽（remaining > 0），绝不作为本次 429 的等待依据。
            }
            None => {
                unpaired_min = Some(unpaired_min.map_or(reset_ms, |prev| prev.min(reset_ms)));
            }
        }
    }
    RateLimitHeaderDelay {
        authoritative_ms: exhausted_max,
        hint_ms: if exhausted_max.is_some() {
            None
        } else {
            unpaired_min
        },
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct RateLimitBodyInfo {
    is_hard_quota: bool,
    retry_delay_ms: Option<u64>,
    detail: Option<String>,
}

fn sanitize_error_detail(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower_prefix: String = trimmed.chars().take(32).collect::<String>().to_lowercase();
    if lower_prefix.starts_with("<!doctype") || lower_prefix.starts_with("<html") {
        return None;
    }
    let mut out = String::new();
    let mut last_space = false;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        let normalized = if ch.is_whitespace() { ' ' } else { ch };
        if normalized.is_control() {
            continue;
        }
        if normalized == ' ' {
            if last_space || out.is_empty() {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if count >= 180 {
            out.push('…');
            break;
        }
        out.push(normalized);
        count += 1;
    }
    let cleaned = out.trim().to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn extract_json_retry_delay_ms(obj: &Map<String, Value>) -> Option<u64> {
    if let Some(details) = obj.get("details").and_then(Value::as_array) {
        for item in details {
            if let Some(delay_str) = item.get("retryDelay").and_then(Value::as_str)
                && let Some(ms) = parse_duration_hint_ms(delay_str)
            {
                return Some(ms);
            }
        }
    }
    for key in ["retry_after_ms", "retryAfterMs"] {
        if let Some(v) = obj.get(key) {
            if let Some(n) = v.as_f64()
                && let Some(ms) = parse_non_negative_ms(n, 1.0)
            {
                return Some(ms);
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<f64>()
                && let Some(ms) = parse_non_negative_ms(n, 1.0)
            {
                return Some(ms);
            }
        }
    }
    for key in ["retry_after", "retryAfter", "retryDelay", "retry_delay"] {
        if let Some(v) = obj.get(key) {
            if let Some(n) = v.as_f64()
                && let Some(ms) = parse_non_negative_ms(n, 1_000.0)
            {
                return Some(ms);
            }
            if let Some(s) = v.as_str() {
                if let Some(ms) = parse_duration_hint_ms(s) {
                    return Some(ms);
                }
                if let Ok(n) = s.trim().parse::<f64>()
                    && let Some(ms) = parse_non_negative_ms(n, 1_000.0)
                {
                    return Some(ms);
                }
            }
        }
    }
    None
}

fn inspect_rate_limit_body(body: &str) -> RateLimitBodyInfo {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return RateLimitBodyInfo::default();
    }
    let mut code = String::new();
    let mut err_type = String::new();
    let mut message = String::new();
    let mut retry_delay_ms: Option<u64> = None;

    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        let root_obj = parsed.as_object().or_else(|| {
            parsed
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(Value::as_object)
        });
        if let Some(root) = root_obj {
            retry_delay_ms = extract_json_retry_delay_ms(root);
            let err_obj = root.get("error").and_then(Value::as_object).unwrap_or(root);
            if retry_delay_ms.is_none() {
                retry_delay_ms = extract_json_retry_delay_ms(err_obj);
            }
            if let Some(c) = err_obj.get("code").and_then(Value::as_str) {
                code = c.trim().to_lowercase();
            }
            if let Some(t) = err_obj.get("type").and_then(Value::as_str) {
                err_type = t.trim().to_lowercase();
            }
            if let Some(m) = err_obj.get("message").and_then(Value::as_str) {
                message = m.trim().to_string();
            } else if let Some(m) = root.get("message").and_then(Value::as_str) {
                message = m.trim().to_string();
            }
            // 提取 Google QuotaFailure.violations 中的 quotaId / quotaMetric，便于分辨 TPM/RPM/日配额。
            let quota_hint = err_obj
                .get("details")
                .or_else(|| root.get("details"))
                .and_then(Value::as_array)
                .and_then(|details| {
                    details.iter().find_map(|item| {
                        item.get("violations")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(|v| {
                                v.get("quotaId")
                                    .or_else(|| v.get("quotaMetric"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            })
                    })
                });
            if let Some(hint) = quota_hint {
                if message.is_empty() {
                    message = hint.to_string();
                } else if !message.to_lowercase().contains(&hint.to_lowercase()) {
                    message = format!("{message} ({hint})");
                }
            }
            if message.is_empty()
                && let Some(status_str) = err_obj
                    .get("status")
                    .or_else(|| root.get("status"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                message = status_str.to_string();
            }
        }
    } else if let Some(plain) = sanitize_error_detail(trimmed) {
        message = plain;
    }

    let msg_lower = message.to_lowercase();
    let body_lower = trimmed.to_lowercase();
    const HARD_QUOTA_CODES: &[&str] = &[
        "insufficient_quota",
        "billing_hard_limit_reached",
        "enforced_spend_limit_reached",
        "billing_not_active",
        "account_deactivated",
        "credit_balance_too_low",
        "monthly_limit_exceeded",
        "daily_limit_exceeded",
    ];
    const DEFINITE_HARD_PHRASES: &[&str] = &[
        "insufficient_quota",
        "credit balance is too low",
        "spend limit",
        "billing hard limit",
        "account balance",
        "余额不足",
        "账户欠费",
        "已欠费",
        "额度已用尽",
    ];
    const TRANSIENT_WINDOW_HINTS: &[&str] = &[
        "per minute",
        "per-minute",
        "per second",
        "per-second",
        "rpm",
        "tpm",
        "itpm",
        "otpm",
        "qps",
    ];

    let definite_hard = HARD_QUOTA_CODES.contains(&code.as_str())
        || HARD_QUOTA_CODES.contains(&err_type.as_str())
        || DEFINITE_HARD_PHRASES
            .iter()
            .any(|phrase| msg_lower.contains(phrase));
    let generic_quota_phrase = msg_lower.contains("exceeded your current quota")
        || msg_lower.contains("check your plan and billing");
    let looks_short_window = TRANSIENT_WINDOW_HINTS
        .iter()
        .any(|hint| body_lower.contains(hint))
        || retry_delay_ms.is_some_and(|ms| ms <= RATE_LIMIT_MAX_WAIT_MS);
    let is_hard_quota = definite_hard || (generic_quota_phrase && !looks_short_window);

    RateLimitBodyInfo {
        is_hard_quota,
        retry_delay_ms,
        detail: sanitize_error_detail(&message),
    }
}

async fn read_bounded_error_body(
    mut resp: reqwest::Response,
    cancel: &CancellationToken,
) -> Result<String, AppError> {
    let deadline = Instant::now() + Duration::from_millis(ERROR_BODY_READ_TIMEOUT_MS);
    let mut bytes = Vec::new();
    while bytes.len() < MAX_ERROR_BODY_BYTES {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            _ = sleep_until(deadline) => break,
            next = resp.chunk() => match next {
                Ok(Some(c)) => c,
                Ok(None) | Err(_) => break,
            }
        };
        let remaining = MAX_ERROR_BODY_BYTES - bytes.len();
        let take = chunk.len().min(remaining);
        bytes.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 普通瞬断/5xx 的指数退避 + 抖动；服务端给出 `Retry-After` 时优先遵循。
fn retry_backoff_ms(attempt: u32, retry_after_ms: Option<u64>) -> u64 {
    if let Some(ms) = retry_after_ms {
        return ms;
    }
    let base = RETRY_BASE_MS
        .saturating_mul(1u64 << attempt.min(5))
        .min(RETRY_MAX_MS);
    let jitter = rand::thread_rng().gen_range(0..=(base / 4).max(1));
    base + jitter
}

/// HTTP 429 专用退避：3s -> 6s -> 12s，叠加 0~30% 随机抖动防并发雪崩。
fn rate_limit_backoff_ms(retry_index: u32) -> u64 {
    let idx = (retry_index as usize).min(RATE_LIMIT_BACKOFF_MS.len() - 1);
    let base = RATE_LIMIT_BACKOFF_MS[idx];
    let jitter = rand::thread_rng().gen_range(0..=(base * 3 / 10).max(1));
    base + jitter
}

fn retry_delay_fits(delay_ms: u64, deadline: Instant) -> bool {
    Instant::now() + Duration::from_millis(delay_ms) < deadline
}

async fn wait_retry(delay_ms: u64, cancel: &CancellationToken) -> Result<(), AppError> {
    tokio::select! {
        _ = cancel.cancelled() => {
            Err(collate_error("CANCELLED", "core.cancelled", &[]))
        }
        _ = sleep(Duration::from_millis(delay_ms)) => Ok(()),
    }
}

const MAX_EXTRA_CONTENT_MERGE_DEPTH: usize = 16;

struct BoundedByteCounter {
    count: usize,
    limit: usize,
}

impl std::io::Write for BoundedByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.count = self.count.saturating_add(buf.len());
        if self.count > self.limit {
            return Err(std::io::Error::other("extra_content limit exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 零堆分配测算 JSON 序列化字节长度；超过 `limit` 时提前短路返回 `None`。
fn json_encoded_len_within(val: &Value, limit: usize) -> Option<usize> {
    let mut counter = BoundedByteCounter { count: 0, limit };
    serde_json::to_writer(&mut counter, val).ok()?;
    Some(counter.count)
}

/// 合并流式 chunk 中的 `extra_content`（如 Gemini 的 `google.thought_signature`），
/// 并在合并前后强制执行单次响应总字节上限，避免异常响应无限放大后续请求体。
fn merge_extra_content_bounded(
    dst: &mut Option<Value>,
    incoming: &Value,
    slot_bytes: &mut usize,
    total_bytes: &mut usize,
) -> Result<(), AppError> {
    if incoming.is_null() {
        return Ok(());
    }
    if json_encoded_len_within(incoming, MAX_EXTRA_CONTENT_BYTES).is_none() {
        return Err(collate_error(
            "CONTENT_LIMIT",
            "provider.responseLimit",
            &[],
        ));
    }
    merge_extra_content(dst, incoming, 0);
    let base_bytes = total_bytes.saturating_sub(*slot_bytes);
    let remaining = MAX_EXTRA_CONTENT_BYTES.saturating_sub(base_bytes);
    let Some(new_slot_bytes) = dst
        .as_ref()
        .map_or(Some(0), |v| json_encoded_len_within(v, remaining))
    else {
        return Err(collate_error(
            "CONTENT_LIMIT",
            "provider.responseLimit",
            &[],
        ));
    };
    *slot_bytes = new_slot_bytes;
    *total_bytes = base_bytes.saturating_add(new_slot_bytes);
    Ok(())
}

/// 合并流式 chunk 中的 `extra_content`（如 Gemini 的 `google.thought_signature`）。
fn merge_extra_content(dst: &mut Option<Value>, incoming: &Value, depth: usize) {
    if incoming.is_null() {
        return;
    }
    if depth >= MAX_EXTRA_CONTENT_MERGE_DEPTH {
        *dst = Some(incoming.clone());
        return;
    }
    match (dst.as_mut(), incoming) {
        (Some(Value::Object(dst_map)), Value::Object(inc_map)) => {
            for (k, v) in inc_map {
                if v.is_null() {
                    continue;
                }
                if let Some(existing) = dst_map.get_mut(k) {
                    if matches!((&*existing, v), (Value::Object(_), Value::Object(_))) {
                        let mut slot = Some(existing.take());
                        merge_extra_content(&mut slot, v, depth + 1);
                        if let Some(merged) = slot {
                            *existing = merged;
                        }
                    } else {
                        *existing = v.clone();
                    }
                } else {
                    dst_map.insert(k.clone(), v.clone());
                }
            }
        }
        _ => {
            *dst = Some(incoming.clone());
        }
    }
}

/// 解析流式 `delta.tool_calls` 元素的槽位序号：
/// - 若显式提供非空 `index`，严格校验为 `0..=63`；若同一 `index` 撞上了不同非空 `id`（部分兼容层对并行调用都写 `index: 0`），按 `id` 归并或分配新槽位并持久化映射，确保后续无 `id` 参数续片落入对应槽位；
/// - 若省略 `index` 或为 `null`（Gemini OpenAI 兼容层常见行为），优先按 `id` 归并，否则结合数组位置、`type` 字段及参数完整度判定新调用或续片，仍受 `<= 63` 上限约束。
fn resolve_tool_call_index(
    part: &Value,
    part_pos: usize,
    calls: &BTreeMap<usize, ToolCall>,
    remapped_indices: &mut BTreeMap<usize, usize>,
) -> Result<usize, AppError> {
    let part_id = part
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    let resolved = if let Some(val) = part.get("index").filter(|v| !v.is_null()) {
        let Some(idx_u64) = val.as_u64() else {
            return Err(collate_error(
                "PROVIDER_PROTOCOL_ERROR",
                "provider.invalidToolCallIndex",
                &[],
            ));
        };
        if idx_u64 > 63 {
            return Err(collate_error(
                "PROVIDER_PROTOCOL_ERROR",
                "provider.invalidToolCallIndex",
                &[],
            ));
        }
        let idx = idx_u64 as usize;
        if let Some(id_str) = part_id {
            let slot = if calls
                .get(&idx)
                .is_some_and(|existing| !existing.id.is_empty() && existing.id != id_str)
            {
                if let Some((&existing_idx, _)) = calls.iter().find(|(_, tc)| tc.id == id_str) {
                    existing_idx
                } else {
                    calls.keys().next_back().map_or(0, |k| k + 1)
                }
            } else {
                idx
            };
            if slot <= 63 {
                remapped_indices.insert(idx, slot);
            }
            slot
        } else {
            remapped_indices.get(&idx).copied().unwrap_or(idx)
        }
    } else if let Some(id_str) = part_id {
        if let Some((&existing_idx, _)) = calls.iter().find(|(_, tc)| tc.id == id_str) {
            existing_idx
        } else {
            calls.keys().next_back().map_or(0, |k| k + 1)
        }
    } else if let Some((&last_idx, last_tc)) = calls.iter().next_back() {
        let has_name = part
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .is_some_and(|n| !n.is_empty());
        let has_type = part
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty());
        let last_has_name = !last_tc.function.name.is_empty();
        let last_args_complete = !last_tc.function.arguments.is_empty()
            && serde_json::from_str::<Value>(&last_tc.function.arguments).is_ok();
        let starts_new_call = has_name
            && last_has_name
            && (part_pos > 0
                || last_args_complete
                || (last_tc.function.arguments.is_empty() && has_type));
        if starts_new_call {
            last_idx + 1
        } else {
            last_idx
        }
    } else {
        0
    };

    if resolved > 63 {
        return Err(collate_error(
            "PROVIDER_PROTOCOL_ERROR",
            "provider.invalidToolCallIndex",
            &[],
        ));
    }
    Ok(resolved)
}

pub async fn complete<F>(
    config: &ProfileConfig,
    key: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    cancel: &CancellationToken,
    mut delta: F,
    options: CompleteOptions,
) -> Result<Completion, AppError>
where
    F: FnMut(&str),
{
    if cancel.is_cancelled() {
        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
    }

    let max_content_bytes = options
        .max_content_bytes
        .unwrap_or(DEFAULT_MAX_CONTENT_BYTES);
    let max_reasoning_bytes = options
        .max_reasoning_bytes
        .unwrap_or(DEFAULT_MAX_REASONING_BYTES);
    let max_wire_bytes = options
        .max_wire_bytes
        .unwrap_or_else(|| compute_max_wire_bytes(config.max_output_tokens));
    let idle_timeout_ms = options
        .idle_timeout_ms
        .unwrap_or_else(|| (config.timeout_seconds.saturating_mul(1000)).max(1000));
    let total_timeout_ms = options
        .total_timeout_ms
        .unwrap_or_else(|| (idle_timeout_ms.saturating_mul(3)).max(MIN_TOTAL_STREAM_TIMEOUT_MS));

    let request = build_request(config, messages, tools);
    let body = serde_json::to_string(&request)
        .map_err(|e| AppError::i18n("INTERNAL_ERROR", "generic.operationFailed", e.to_string()))?;
    if body.len() > config.max_input_bytes {
        return Err(collate_error(
            "CONTENT_LIMIT",
            "provider.inputBudgetExceeded",
            &[],
        ));
    }

    let url = endpoint(&config.base_url)?;
    let client = http_client()?;

    let idle_dur = Duration::from_millis(idle_timeout_ms);
    // 总超时从首次拿到并发槽位开始计时，避免在长队列排队期间被误判为请求超时。
    let mut total_deadline: Option<Instant> = None;

    // 只在首字节到达前重试：连接失败与 5xx 走短重试；429 走独立长退避（最多 3 次，3s/6s/12s）。
    // 每次尝试向自适应并发池申请槽位，遇 429 立即释放槽位、通知桶降档并开启共享冷却。
    let mut transient_retries: u32 = 0;
    let mut rate_limit_retries: u32 = 0;
    let mut last_rate_limit_detail: Option<String> = None;
    let (response, mut active_permit) = loop {
        if cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        let mut permit = if let Some(gate) = options.request_gate.as_ref() {
            Some(
                gate.acquire(options.request_priority, cancel, options.on_wait.as_ref())
                    .await?,
            )
        } else {
            None
        };
        let deadline = *total_deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_millis(total_timeout_ms));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(collate_error(
                "NETWORK_ERROR",
                "provider.requestTimeout",
                &[],
            ));
        }
        let mut req = client
            .post(url.clone())
            .header("Content-Type", "application/json")
            .body(body.clone());
        if !key.is_empty() {
            req = req.header("Authorization", format!("Bearer {key}"));
        }
        let wait = idle_dur.min(remaining);
        let sent = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            _ = sleep(wait) => None,
            res = req.send() => Some(res),
        };
        match sent {
            Some(Ok(resp)) => {
                let status = resp.status().as_u16();
                if status == 429 {
                    let header_delay = parse_rate_limit_header_delay(resp.headers(), Utc::now());
                    let body_text = read_bounded_error_body(resp, cancel).await?;
                    let body_info = inspect_rate_limit_body(&body_text);
                    if let Some(detail) = body_info.detail.clone() {
                        last_rate_limit_detail = Some(detail);
                    }
                    if body_info.is_hard_quota {
                        if let Some(p) = permit.take() {
                            p.mark_throttled(PROTECTIVE_COOLDOWN_MAX_MS);
                        }
                        return Err(if let Some(detail) = body_info.detail.as_deref() {
                            collate_error(
                                "RATE_LIMITED",
                                "provider.quotaExhausted",
                                &[("detail", detail)],
                            )
                        } else {
                            collate_error("RATE_LIMITED", "provider.quotaExhaustedGeneric", &[])
                        });
                    }
                    let effective_rl_max_retries = options
                        .rate_limit_max_retries
                        .unwrap_or(RATE_LIMIT_MAX_RETRIES);
                    let effective_rl_max_wait_ms = options
                        .rate_limit_max_wait_ms
                        .unwrap_or(RATE_LIMIT_MAX_WAIT_MS);
                    let authoritative_delay_ms =
                        header_delay.authoritative_ms.or(body_info.retry_delay_ms);
                    if let Some(wait_ms) = authoritative_delay_ms
                        && wait_ms > effective_rl_max_wait_ms
                    {
                        if let Some(p) = permit.take() {
                            p.mark_throttled(wait_ms.min(PROTECTIVE_COOLDOWN_MAX_MS));
                        }
                        let secs = wait_ms.div_ceil(1000).to_string();
                        return Err(if let Some(detail) = last_rate_limit_detail.as_deref() {
                            collate_error(
                                "RATE_LIMITED",
                                "provider.rateLimitedLongWaitWithDetail",
                                &[("seconds", &secs), ("detail", detail)],
                            )
                        } else {
                            collate_error(
                                "RATE_LIMITED",
                                "provider.rateLimitedLongWait",
                                &[("seconds", &secs)],
                            )
                        });
                    }
                    if rate_limit_retries < effective_rl_max_retries {
                        let hint_delay_ms = header_delay
                            .hint_ms
                            .filter(|&ms| ms <= effective_rl_max_wait_ms);
                        let delay = authoritative_delay_ms
                            .or(hint_delay_ms)
                            .unwrap_or_else(|| rate_limit_backoff_ms(rate_limit_retries))
                            .min(effective_rl_max_wait_ms);
                        if retry_delay_fits(delay, deadline) {
                            // 退避前立即释放槽位、通知桶降档并开启共享冷却，避免同桶惊群撞限流。
                            if let Some(p) = permit.take() {
                                p.mark_throttled(delay);
                            }
                            rate_limit_retries += 1;
                            if let Some(cb) = options.on_retry.as_ref() {
                                cb.notify(RetryNotice {
                                    status: 429,
                                    attempt: rate_limit_retries,
                                    max_retries: effective_rl_max_retries,
                                    delay_ms: delay,
                                });
                            }
                            wait_retry(delay, cancel).await?;
                            continue;
                        }
                    }
                    if let Some(p) = permit.take() {
                        p.mark_throttled(EXHAUSTED_COOLDOWN_MS);
                    }
                    return Err(if rate_limit_retries > 0 {
                        let retries_s = rate_limit_retries.to_string();
                        if let Some(detail) = last_rate_limit_detail.as_deref() {
                            collate_error(
                                "RATE_LIMITED",
                                "provider.rateLimitedAfterRetriesWithDetail",
                                &[("retries", &retries_s), ("detail", detail)],
                            )
                        } else {
                            collate_error(
                                "RATE_LIMITED",
                                "provider.rateLimitedAfterRetries",
                                &[("retries", &retries_s)],
                            )
                        }
                    } else if let Some(detail) = last_rate_limit_detail.as_deref() {
                        collate_error(
                            "RATE_LIMITED",
                            "provider.rateLimitedWithDetail",
                            &[("detail", detail)],
                        )
                    } else {
                        collate_error("RATE_LIMITED", "provider.rateLimited", &[])
                    });
                }
                if retryable_status(status) && transient_retries + 1 < MAX_COMPLETION_ATTEMPTS {
                    let delay = retry_backoff_ms(
                        transient_retries + 1,
                        parse_retry_after_ms(resp.headers()),
                    );
                    if retry_delay_fits(delay, deadline) {
                        transient_retries += 1;
                        drop(permit.take());
                        drop(resp);
                        if let Some(cb) = options.on_retry.as_ref() {
                            cb.notify(RetryNotice {
                                status,
                                attempt: transient_retries,
                                max_retries: MAX_COMPLETION_ATTEMPTS - 1,
                                delay_ms: delay,
                            });
                        }
                        wait_retry(delay, cancel).await?;
                        continue;
                    }
                }
                break (resp, permit);
            }
            Some(Err(_)) => {
                if transient_retries + 1 < MAX_COMPLETION_ATTEMPTS {
                    let delay = retry_backoff_ms(transient_retries + 1, None);
                    if retry_delay_fits(delay, deadline) {
                        transient_retries += 1;
                        drop(permit.take());
                        wait_retry(delay, cancel).await?;
                        continue;
                    }
                }
                return Err(collate_error(
                    "NETWORK_ERROR",
                    "provider.requestConnectFailed",
                    &[],
                ));
            }
            None => {
                // 已连上但首字节迟迟不来，通常是地址/代理/服务端挂起；重试只会把
                // 等待放大到 3 倍，直接失败让用户尽快改配置或取消。
                return Err(collate_error(
                    "NETWORK_ERROR",
                    "provider.requestTimeout",
                    &[],
                ));
            }
        }
    };
    let total_deadline =
        total_deadline.unwrap_or_else(|| Instant::now() + Duration::from_millis(total_timeout_ms));

    let status = response.status().as_u16();
    if !response.status().is_success() {
        let code = if status == 401 || status == 403 {
            "AUTH_REQUIRED"
        } else if status == 429 {
            "RATE_LIMITED"
        } else {
            "PROVIDER_ERROR"
        };
        let key_name = if status == 401 || status == 403 {
            "provider.authFailed"
        } else if status == 429 {
            "provider.rateLimited"
        } else {
            "provider.httpError"
        };
        if status == 429 {
            return Err(collate_error(code, key_name, &[]));
        }
        let status_str = status.to_string();
        return Err(collate_error(code, key_name, &[("status", &status_str)]));
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !content_type.contains("text/event-stream") {
        return Err(collate_error(
            "UNSUPPORTED_CAPABILITY",
            "provider.sseUnsupported",
            &[],
        ));
    }

    let mut response = response;
    let mut parser = SseDecoder::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut finish = String::new();
    let mut done = false;
    let mut wire_bytes: usize = 0;
    let mut content_bytes: usize = 0;
    let mut reasoning_bytes: usize = 0;
    let mut usage: Map<String, Value> = Map::new();
    let mut calls: BTreeMap<usize, ToolCall> = BTreeMap::new();
    let mut remapped_indices: BTreeMap<usize, usize> = BTreeMap::new();
    let mut message_extra_content: Option<Value> = None;
    let mut message_extra_content_bytes: usize = 0;
    let mut tool_extra_content_bytes: BTreeMap<usize, usize> = BTreeMap::new();
    let mut total_extra_content_bytes: usize = 0;

    let mut accept = |data: &str| -> Result<bool, AppError> {
        if data == "[DONE]" {
            return Ok(true);
        }
        let event: Value = serde_json::from_str(data).map_err(|_| {
            collate_error("PROVIDER_PROTOCOL_ERROR", "provider.invalidStreamJson", &[])
        })?;
        if let Some(err_val) = event.get("error")
            && !err_val.is_null()
            && *err_val != Value::Bool(false)
        {
            return Err(collate_error("PROVIDER_ERROR", "provider.streamError", &[]));
        }
        if let Some(u) = event.get("usage").and_then(Value::as_object) {
            usage = u.clone();
        }
        let Some(choices_val) = event.get("choices") else {
            return Ok(false);
        };
        let Some(choices) = choices_val.as_array() else {
            return Err(collate_error(
                "PROVIDER_PROTOCOL_ERROR",
                "provider.invalidChoices",
                &[],
            ));
        };
        for choice in choices {
            let idx = choice.get("index").and_then(Value::as_u64).unwrap_or(0);
            if idx != 0 {
                continue;
            }
            if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str)
                && !fr.is_empty()
            {
                finish = fr.to_string();
            }
            let Some(d) = choice.get("delta") else {
                continue;
            };
            if let Some(text) = d.get("content").and_then(Value::as_str) {
                content_bytes = content_bytes.saturating_add(text.len());
                if content_bytes > max_content_bytes {
                    return Err(collate_error(
                        "CONTENT_LIMIT",
                        "provider.responseLimit",
                        &[],
                    ));
                }
                content.push_str(text);
                delta(text);
            }
            if let Some(reason_text) = d.get("reasoning_content").and_then(Value::as_str) {
                reasoning_bytes = reasoning_bytes.saturating_add(reason_text.len());
                if reasoning_bytes > max_reasoning_bytes {
                    return Err(collate_error(
                        "CONTENT_LIMIT",
                        "provider.responseLimit",
                        &[],
                    ));
                }
                reasoning.push_str(reason_text);
            }
            if let Some(extra) = d.get("extra_content") {
                merge_extra_content_bounded(
                    &mut message_extra_content,
                    extra,
                    &mut message_extra_content_bytes,
                    &mut total_extra_content_bytes,
                )?;
            }
            if let Some(tc_val) = d.get("tool_calls")
                && !tc_val.is_null()
            {
                let Some(parts) = tc_val.as_array() else {
                    return Err(collate_error(
                        "PROVIDER_PROTOCOL_ERROR",
                        "provider.invalidToolCalls",
                        &[],
                    ));
                };
                for (part_pos, part) in parts.iter().enumerate() {
                    let part_idx =
                        resolve_tool_call_index(part, part_pos, &calls, &mut remapped_indices)?;
                    let entry = calls.entry(part_idx).or_insert_with(|| ToolCall {
                        id: String::new(),
                        kind: "function".to_string(),
                        function: ToolCallFunction {
                            name: String::new(),
                            arguments: String::new(),
                        },
                        extra_content: None,
                    });
                    if let Some(id_str) = part.get("id").and_then(Value::as_str)
                        && !id_str.is_empty()
                    {
                        entry.id = id_str.to_string();
                    }
                    if let Some(func) = part.get("function") {
                        if let Some(name) = func.get("name").and_then(Value::as_str) {
                            entry.function.name.push_str(name);
                        }
                        if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                            entry.function.arguments.push_str(args);
                        }
                    }
                    if let Some(extra) = part.get("extra_content") {
                        let slot_bytes = tool_extra_content_bytes.entry(part_idx).or_insert(0);
                        merge_extra_content_bounded(
                            &mut entry.extra_content,
                            extra,
                            slot_bytes,
                            &mut total_extra_content_bytes,
                        )?;
                    }
                    if entry.function.arguments.len() > MAX_TOOL_ARGS_BYTES {
                        return Err(collate_error(
                            "CONTENT_LIMIT",
                            "provider.toolArgsLimit",
                            &[],
                        ));
                    }
                }
            }
        }
        Ok(false)
    };

    // 收到响应头后开始流式读取；每收到非空 chunk 自动刷新空闲看门狗。
    while !done {
        let idle_deadline = Instant::now() + idle_dur;
        let next_chunk = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(collate_error("CANCELLED", "core.cancelled", &[]));
            }
            _ = sleep_until(idle_deadline) => {
                return Err(collate_error("NETWORK_ERROR", "provider.streamIdleTimeout", &[]));
            }
            _ = sleep_until(total_deadline) => {
                return Err(collate_error("NETWORK_ERROR", "provider.streamTotalTimeout", &[]));
            }
            chunk = response.chunk() => {
                match chunk {
                    Ok(opt) => opt,
                    Err(_) => {
                        if cancel.is_cancelled() {
                            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
                        }
                        return Err(collate_error("NETWORK_ERROR", "provider.requestConnectFailed", &[]));
                    }
                }
            }
        };

        let Some(bytes) = next_chunk else {
            for ev in parser.feed(&[], true)? {
                if accept(&ev)? {
                    done = true;
                    break;
                }
            }
            break;
        };
        wire_bytes = wire_bytes.saturating_add(bytes.len());
        if wire_bytes > max_wire_bytes {
            return Err(collate_error(
                "CONTENT_LIMIT",
                "provider.responseLimit",
                &[],
            ));
        }
        for ev in parser.feed(&bytes, false)? {
            if accept(&ev)? {
                done = true;
                break;
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(collate_error("CANCELLED", "core.cancelled", &[]));
    }
    if !done || !matches!(finish.as_str(), "stop" | "tool_calls") {
        let reason = if finish.is_empty() {
            error_t("provider.streamCutReason", &[])
        } else {
            finish.clone()
        };
        return Err(collate_error(
            "INCOMPLETE_OUTPUT",
            "provider.incompleteOutput",
            &[("reason", &reason)],
        ));
    }

    let mut tool_calls: Vec<ToolCall> = calls.into_values().collect();
    // Gemini OpenAI 兼容层在流式返回 tool_calls 时偶发将 finish_reason 映射为 "stop"，
    // 参照主流 SDK/网关做法归一化为 "tool_calls"；若宣称 "tool_calls" 却无任何调用仍按协议错误拦截。
    if finish == "stop" && !tool_calls.is_empty() {
        finish = "tool_calls".to_string();
    }
    if (finish == "tool_calls") != !tool_calls.is_empty() {
        return Err(collate_error(
            "PROVIDER_PROTOCOL_ERROR",
            "provider.finishReasonMismatch",
            &[],
        ));
    }
    let mut existing_ids: HashSet<String> = tool_calls
        .iter()
        .filter(|tc| !tc.id.is_empty())
        .map(|tc| tc.id.clone())
        .collect();
    for msg in messages {
        if let Some(id) = msg.tool_call_id.as_deref().filter(|s| !s.is_empty()) {
            existing_ids.insert(id.to_string());
        }
        if let Some(tcs) = &msg.tool_calls {
            for tc in tcs {
                if !tc.id.is_empty() {
                    existing_ids.insert(tc.id.clone());
                }
            }
        }
    }
    let mut seen_ids = HashSet::with_capacity(tool_calls.len());
    let mut fallback_seq: usize = 0;
    for tc in &mut tool_calls {
        if tc.function.name.is_empty() {
            return Err(collate_error(
                "PROVIDER_PROTOCOL_ERROR",
                "provider.toolCallMissingFields",
                &[],
            ));
        }
        if tc.function.arguments.is_empty() {
            tc.function.arguments = "{}".to_string();
        }
        if tc.id.is_empty() {
            tc.id = loop {
                let candidate = format!("call_{fallback_seq}");
                fallback_seq += 1;
                if !existing_ids.contains(&candidate) && !seen_ids.contains(&candidate) {
                    break candidate;
                }
            };
        }
        if !seen_ids.insert(tc.id.clone()) {
            return Err(collate_error(
                "PROVIDER_PROTOCOL_ERROR",
                "provider.toolCallMissingFields",
                &[],
            ));
        }
    }

    if let Some(p) = active_permit.take() {
        p.mark_succeeded();
    }

    Ok(Completion {
        message: ChatMessage {
            role: "assistant".to_string(),
            content: if content.is_empty() {
                None
            } else {
                Some(content)
            },
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
            reasoning_content: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            extra_content: message_extra_content,
        },
        usage,
        finish_reason: finish,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn test_config(base_url: String) -> ProfileConfig {
        ProfileConfig {
            base_url,
            model: "test-model".to_string(),
            models: None,
            model_settings: BTreeMap::new(),
            preset_id: None,
            provider: "compatible".to_string(),
            auth_mode: Some("none".to_string()),
            env_var: None,
            max_output_tokens: 4096,
            max_input_bytes: 200_000,
            max_tool_calls: 10,
            max_concurrency: None,
            timeout_seconds: 10,
            exclusions: vec![],
            thinking: "default".to_string(),
            effective_context_tokens: None,
        }
    }

    #[test]
    fn sse_decoder_handles_split_utf8_and_crlf() {
        let mut dec = SseDecoder::new();
        let full = "data: {\"a\":\"你好\"}\r\n\r\ndata: [DONE]\n\n".as_bytes();
        // 按每 3 字节切分，强制打断中文 UTF-8 与 CRLF
        let mut out = Vec::new();
        for chunk in full.chunks(3) {
            out.extend(dec.feed(chunk, false).unwrap());
        }
        out.extend(dec.feed(&[], true).unwrap());
        assert_eq!(out, vec!["{\"a\":\"你好\"}", "[DONE]"]);
    }

    #[test]
    fn exclusion_glob_and_leaked_markup_detection() {
        let patterns = vec![
            ".env*".to_string(),
            "*.pem".to_string(),
            "secrets/prod/*".to_string(),
        ];
        assert!(is_excluded("sub/.env.local", &patterns));
        assert!(is_excluded("certs/server.PEM", &patterns));
        assert!(is_excluded("secrets/prod/key.txt", &patterns));
        assert!(!is_excluded("src/env.ts", &patterns));

        let shared_cases: Vec<(String, String, bool)> =
            serde_json::from_str(include_str!("../../tests/fixtures/exclusions.json")).unwrap();
        for (path, pattern, expected) in shared_cases {
            assert_eq!(
                is_excluded(&path, std::slice::from_ref(&pattern)),
                expected,
                "exclusion mismatch for path={path:?} pattern={pattern:?}"
            );
        }

        assert!(contains_leaked_tool_markup(
            "<|DSML|invoke name=\"read_file\">"
        ));
        assert!(contains_leaked_tool_markup(
            "<tool_call>{\"name\": \"read_file\"}</tool_call>"
        ));
        assert!(!contains_leaked_tool_markup(
            "```xml\n<|DSML|invoke name=\"x\">\n```"
        ));
        assert!(!contains_leaked_tool_markup(
            "Avoid emitting `<tool_call>` tags."
        ));
    }

    #[tokio::test]
    async fn streams_content_tool_calls_and_fetch_models_against_fake_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = vec![0u8; 8192];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                if req_str.starts_with("GET /v1/models") {
                    let body = r#"{"data":[{"id":"z-model","context_length":64000},{"id":"a-model","context_length":128000}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else if req_str.contains("\"tools\"") {
                    let body = concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"pi\",\"arguments\":\"{\"}}]}}]}\n\n",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"ng\",\"arguments\":\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let body = concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"feat(ui): \"}}]}\n\n",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"支持流式生成\"},\"finish_reason\":\"stop\"}],\"usage\":{\"total_tokens\":42}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let base = format!("http://{addr}/v1");
        let cancel = CancellationToken::new();

        // 1. fetch_models
        let models = fetch_models(&base, "", &cancel).await.unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "a-model");
        assert_eq!(models[0].context_tokens, Some(128_000));

        // 2. streaming content + delta callback
        let cfg = test_config(base.clone());
        let mut streamed = String::new();
        let comp = complete(
            &cfg,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &cancel,
            |chunk| streamed.push_str(chunk),
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(streamed, "feat(ui): 支持流式生成");
        assert_eq!(
            comp.message.content.as_deref(),
            Some("feat(ui): 支持流式生成")
        );
        assert_eq!(
            comp.usage.get("total_tokens").and_then(Value::as_u64),
            Some(42)
        );

        // 3. streaming tool_calls assembly
        let tool = ToolDefinition {
            kind: "function".to_string(),
            function: ToolDefinitionFunction {
                name: "ping".to_string(),
                description: "ping".to_string(),
                parameters: json!({"type":"object","properties":{}}),
            },
        };
        let tool_comp = complete(
            &cfg,
            "",
            &[ChatMessage::user("call ping")],
            &[tool],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls = tool_comp.message.tool_calls.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].function.name, "ping");
        assert_eq!(calls[0].function.arguments, "{}");

        server.await.unwrap();
    }

    #[test]
    fn openai_newer_models_use_max_completion_tokens() {
        for model in [
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6-luna",
            "gpt-5",
            "gpt-5-mini",
            "o1",
            "o3-mini",
            "o4-mini",
            "openai/gpt-6.2-sol",
            "openai/o4-mini:high",
        ] {
            assert!(
                uses_max_completion_tokens("compatible", model),
                "expected max_completion_tokens for {model}"
            );
        }
        for (provider, model) in [
            ("compatible", "gpt-4.1"),
            ("compatible", "gpt-4o"),
            ("compatible", "deepseek-flash"),
            ("compatible", "qwen4-max"),
            ("compatible", "ollama"),
            ("compatible", "o365-custom"),
            ("deepseek", "gpt-6.2-sol"),
            ("glm", "gpt-6.2-sol"),
        ] {
            assert!(
                !uses_max_completion_tokens(provider, model),
                "expected max_tokens for ({provider}, {model})"
            );
        }
    }

    #[test]
    fn estimate_request_bytes_tracks_context_growth() {
        let cfg = test_config("http://127.0.0.1:1".into());
        let base = estimate_request_bytes(&[ChatMessage::user("hi")], &[], &cfg);
        let grown = estimate_request_bytes(
            &[ChatMessage::user("hi"), ChatMessage::user("x".repeat(4000))],
            &[],
            &cfg,
        );
        assert!(grown >= base + 4000);
        assert!(context_soft_limit_bytes(&cfg) < cfg.max_input_bytes);
    }

    #[tokio::test]
    async fn complete_retries_rate_limit_before_first_byte() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await.unwrap();
            sock.write_all(
                b"HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n",
            )
            .await
            .unwrap();
            drop(sock);
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = sock.read(&mut buf).await.unwrap();
            let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let cfg = test_config(format!("http://{addr}"));
        let cancel = CancellationToken::new();
        let comp = complete(
            &cfg,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(comp.message.content.as_deref(), Some("ok"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn complete_switches_max_tokens_field_for_openai_gpt6() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = vec![0u8; 8192];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]).to_string();
                let body_part = req_str.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                bodies.push(body_part);
                let resp_body = concat!(
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pong\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            bodies
        });

        let base = format!("http://{addr}/v1");
        let cancel = CancellationToken::new();

        let legacy_cfg = test_config(base.clone());
        complete(
            &legacy_cfg,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();

        let mut gpt6_cfg = test_config(base);
        gpt6_cfg.model = "gpt-6.2-sol".to_string();
        complete(
            &gpt6_cfg,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();

        let bodies = server.await.unwrap();
        let first: Value = serde_json::from_str(&bodies[0]).unwrap();
        assert_eq!(first.get("max_tokens").and_then(Value::as_u64), Some(4096));
        assert!(first.get("max_completion_tokens").is_none());

        let second: Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(
            second.get("max_completion_tokens").and_then(Value::as_u64),
            Some(4096)
        );
        assert!(second.get("max_tokens").is_none());
    }

    #[tokio::test]
    async fn gemini_compat_tool_calls_without_index_and_thought_signature_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // Turn 1: Gemini OpenAI 兼容层典型流：无 index、带 extra_content.google.thought_signature、
            // 并行第二个调用空参数、且 finish_reason 返回 "stop"。
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = vec![0u8; 16_384];
            let _ = sock.read(&mut req_buf).await.unwrap();
            let turn1_body = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
                "{\"id\":\"fc_1\",\"type\":\"function\",\"function\":{\"name\":\"read_diff\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\"},\"extra_content\":{\"google\":{\"thought_signature\":\"sig-turn-1\"}}},",
                "{\"id\":\"fc_2\",\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"\"}}",
                "]},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                turn1_body.len(),
                turn1_body
            );
            sock.write_all(resp1.as_bytes()).await.unwrap();
            drop(sock);

            // Turn 2: 捕获客户端回传的消息体，校验 thought_signature 原样透传。
            let (mut sock, _) = listener.accept().await.unwrap();
            let n = sock.read(&mut req_buf).await.unwrap();
            let req_str = String::from_utf8_lossy(&req_buf[..n]).to_string();
            let turn2_req_body = req_str.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
            let turn2_body = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                turn2_body.len(),
                turn2_body
            );
            sock.write_all(resp2.as_bytes()).await.unwrap();
            turn2_req_body
        });

        let cfg = test_config(format!("http://{addr}/v1beta/openai"));
        let cancel = CancellationToken::new();
        let tool = ToolDefinition {
            kind: "function".to_string(),
            function: ToolDefinitionFunction {
                name: "read_diff".to_string(),
                description: "read diff".to_string(),
                parameters: json!({"type":"object","properties":{}}),
            },
        };

        let first = complete(
            &cfg,
            "",
            &[ChatMessage::user("inspect")],
            &[tool],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(first.finish_reason, "tool_calls");
        let calls = first.message.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "fc_1");
        assert_eq!(calls[0].function.name, "read_diff");
        assert_eq!(
            calls[0]
                .extra_content
                .as_ref()
                .and_then(|v| v.pointer("/google/thought_signature"))
                .and_then(Value::as_str),
            Some("sig-turn-1")
        );
        assert_eq!(calls[1].id, "fc_2");
        assert_eq!(calls[1].function.name, "ping");
        assert_eq!(calls[1].function.arguments, "{}");
        assert!(calls[1].extra_content.is_none());

        let turn2_messages = vec![
            ChatMessage::user("inspect"),
            first.message.clone(),
            ChatMessage::tool("fc_1", "{\"ok\":true}"),
            ChatMessage::tool("fc_2", "{\"ok\":true}"),
        ];
        let second = complete(
            &cfg,
            "",
            &turn2_messages,
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(second.message.content.as_deref(), Some("done"));

        let turn2_req_raw = server.await.unwrap();
        let turn2_req: Value = serde_json::from_str(&turn2_req_raw).unwrap();
        assert_eq!(
            turn2_req
                .pointer("/messages/1/tool_calls/0/extra_content/google/thought_signature")
                .and_then(Value::as_str),
            Some("sig-turn-1")
        );
        assert!(
            turn2_req
                .pointer("/messages/1/tool_calls/1/extra_content")
                .is_none()
        );
    }

    #[tokio::test]
    async fn tool_calls_fallback_index_handles_chunked_missing_ids_and_hardcoded_zero_index() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let responses = [
                // 1. 无 index 的分片参数（首片带 id，续片无 id）
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"chunk_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"\\\"src/lib.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                // 2. 既无 index 又无 id 的并行调用 -> 自动分配槽位并补齐唯一 call_N id
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"a\",\"arguments\":\"{}\"}},{\"type\":\"function\",\"function\":{\"name\":\"b\",\"arguments\":\"{\\\"x\\\":1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                // 3. 兼容层对并行调用硬编码相同 index: 0 但 id 不同 -> 按 id 拆槽不覆盖
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"dup_1\",\"type\":\"function\",\"function\":{\"name\":\"first\",\"arguments\":\"{}\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"dup_2\",\"type\":\"function\",\"function\":{\"name\":\"second\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
            ];
            for body in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = test_config(format!("http://{addr}/v1"));
        let cancel = CancellationToken::new();

        let c1 = complete(
            &cfg,
            "",
            &[ChatMessage::user("1")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls1 = c1.message.tool_calls.unwrap();
        assert_eq!(calls1.len(), 1);
        assert_eq!(calls1[0].id, "chunk_1");
        assert_eq!(calls1[0].function.name, "read_file");
        assert_eq!(calls1[0].function.arguments, "{\"path\":\"src/lib.rs\"}");

        let c2 = complete(
            &cfg,
            "",
            &[ChatMessage::user("2")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls2 = c2.message.tool_calls.unwrap();
        assert_eq!(calls2.len(), 2);
        assert_eq!(calls2[0].id, "call_0");
        assert_eq!(calls2[0].function.name, "a");
        assert_eq!(calls2[1].id, "call_1");
        assert_eq!(calls2[1].function.name, "b");

        let c3 = complete(
            &cfg,
            "",
            &[ChatMessage::user("3")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls3 = c3.message.tool_calls.unwrap();
        assert_eq!(calls3.len(), 2);
        assert_eq!(calls3[0].id, "dup_1");
        assert_eq!(calls3[0].function.name, "first");
        assert_eq!(calls3[1].id, "dup_2");
        assert_eq!(calls3[1].function.name, "second");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_invalid_explicit_tool_call_index_and_empty_tool_calls_finish() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let responses = [
                // 显式非法 index (-1)
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":-1,\"id\":\"c1\",\"function\":{\"name\":\"a\",\"arguments\":\"{}\"}}]}}]}\n\ndata: [DONE]\n\n",
                // 显式越界 index (64)
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":64,\"id\":\"c1\",\"function\":{\"name\":\"a\",\"arguments\":\"{}\"}}]}}]}\n\ndata: [DONE]\n\n",
                // finish_reason 为 tool_calls 但未返回任何工具调用
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
            ];
            for body in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = test_config(format!("http://{addr}/v1"));
        let cancel = CancellationToken::new();

        let err1 = complete(
            &cfg,
            "",
            &[ChatMessage::user("neg")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err1.code, "PROVIDER_PROTOCOL_ERROR");
        assert_eq!(
            err1.i18n_key.as_deref(),
            Some("provider.invalidToolCallIndex")
        );

        let err2 = complete(
            &cfg,
            "",
            &[ChatMessage::user("oob")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err2.code, "PROVIDER_PROTOCOL_ERROR");
        assert_eq!(
            err2.i18n_key.as_deref(),
            Some("provider.invalidToolCallIndex")
        );

        let err3 = complete(
            &cfg,
            "",
            &[ChatMessage::user("empty-tc")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err3.code, "PROVIDER_PROTOCOL_ERROR");
        assert_eq!(
            err3.i18n_key.as_deref(),
            Some("provider.finishReasonMismatch")
        );

        server.await.unwrap();
    }

    #[tokio::test]
    async fn hardcoded_zero_index_chunked_args_and_empty_arg_parallel_calls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let responses = [
                // 1. 硬编码 index: 0 的并行调用 + 无 id 参数续片 -> 续片按持久重映射落入正确槽位
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"dup_1\",\"type\":\"function\",\"function\":{\"name\":\"first\",\"arguments\":\"{\\\"a\\\":\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"dup_2\",\"type\":\"function\",\"function\":{\"name\":\"second\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"src/lib.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                // 2. 无 index 且无 id：同数组内空参调用紧跟第二个并行调用，不得拼接工具名
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"\"}},",
                    "{\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}",
                    "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                // 3. 无 index 且无 id：跨 chunk 空参调用紧跟第二个带 type 的并行调用
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"read_diff\",\"arguments\":\"{\\\"path\\\":\\\"b.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                // 4. 无 index 且无 id：跨 chunk 拆分 function.name（续片无 type），仍归并到同一槽位
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"read_\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"name\":\"file\",\"arguments\":\"{\\\"path\\\":\\\"c.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
            ];
            for body in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = test_config(format!("http://{addr}/v1"));
        let cancel = CancellationToken::new();

        let c1 = complete(
            &cfg,
            "",
            &[ChatMessage::user("remapped-chunks")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls1 = c1.message.tool_calls.unwrap();
        assert_eq!(calls1.len(), 2);
        assert_eq!(calls1[0].id, "dup_1");
        assert_eq!(calls1[0].function.name, "first");
        assert_eq!(calls1[0].function.arguments, "{\"a\":1}");
        assert_eq!(calls1[1].id, "dup_2");
        assert_eq!(calls1[1].function.name, "second");
        assert_eq!(calls1[1].function.arguments, "{\"path\":\"src/lib.rs\"}");

        let c2 = complete(
            &cfg,
            "",
            &[ChatMessage::user("same-array-empty-args")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls2 = c2.message.tool_calls.unwrap();
        assert_eq!(calls2.len(), 2);
        assert_eq!(calls2[0].function.name, "ping");
        assert_eq!(calls2[0].function.arguments, "{}");
        assert_eq!(calls2[1].function.name, "read_file");
        assert_eq!(calls2[1].function.arguments, "{\"path\":\"a.rs\"}");

        let c3 = complete(
            &cfg,
            "",
            &[ChatMessage::user("cross-chunk-empty-args")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls3 = c3.message.tool_calls.unwrap();
        assert_eq!(calls3.len(), 2);
        assert_eq!(calls3[0].function.name, "ping");
        assert_eq!(calls3[0].function.arguments, "{}");
        assert_eq!(calls3[1].function.name, "read_diff");
        assert_eq!(calls3[1].function.arguments, "{\"path\":\"b.rs\"}");

        let c4 = complete(
            &cfg,
            "",
            &[ChatMessage::user("split-name")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls4 = c4.message.tool_calls.unwrap();
        assert_eq!(calls4.len(), 1);
        assert_eq!(calls4[0].function.name, "read_file");
        assert_eq!(calls4[0].function.arguments, "{\"path\":\"c.rs\"}");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn fallback_tool_call_ids_avoid_history_collisions_across_turns() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let responses = [
                // 第 1 轮省略 id -> 生成 call_0
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"read_diff\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                // 第 2 轮再次省略 id（历史中已含 call_0 与 call_1）-> 生成 call_2、call_3
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}},",
                    "{\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"\"}}",
                    "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                ),
            ];
            for body in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = test_config(format!("http://{addr}/v1"));
        let cancel = CancellationToken::new();

        let turn1 = complete(
            &cfg,
            "",
            &[ChatMessage::user("turn1")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls1 = turn1.message.tool_calls.as_ref().unwrap();
        assert_eq!(calls1[0].id, "call_0");

        let history = vec![
            ChatMessage::user("turn1"),
            turn1.message.clone(),
            ChatMessage::tool("call_0", "{\"ok\":true}"),
            ChatMessage::tool("call_1", "{\"ok\":true}"),
        ];
        let turn2 = complete(
            &cfg,
            "",
            &history,
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap();
        let calls2 = turn2.message.tool_calls.unwrap();
        assert_eq!(calls2.len(), 2);
        assert_eq!(calls2[0].id, "call_2");
        assert_eq!(calls2[1].id, "call_3");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_oversized_extra_content_single_and_cumulative() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let single_big = "x".repeat(MAX_EXTRA_CONTENT_BYTES + 64);
            let half_big = "y".repeat(MAX_EXTRA_CONTENT_BYTES / 2 + 64);
            let resp_single = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"extra_content\":{{\"google\":{{\"thought_signature\":\"{single_big}\"}}}}}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
            );
            let resp_cumulative = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{{\"name\":\"a\",\"arguments\":\"{{}}\"}},\"extra_content\":{{\"sig\":\"{half_big}\"}}}}]}}}}]}}\n\n\
                 data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":1,\"id\":\"c2\",\"type\":\"function\",\"function\":{{\"name\":\"b\",\"arguments\":\"{{}}\"}},\"extra_content\":{{\"sig\":\"{half_big}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
            );

            for body in [resp_single, resp_cumulative] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let cfg = test_config(format!("http://{addr}/v1"));
        let cancel = CancellationToken::new();

        let err1 = complete(
            &cfg,
            "",
            &[ChatMessage::user("single")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err1.code, "CONTENT_LIMIT");
        assert_eq!(err1.i18n_key.as_deref(), Some("provider.responseLimit"));

        let err2 = complete(
            &cfg,
            "",
            &[ChatMessage::user("cumulative")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err2.code, "CONTENT_LIMIT");
        assert_eq!(err2.i18n_key.as_deref(), Some("provider.responseLimit"));

        server.await.unwrap();
    }

    #[test]
    fn apply_model_settings_isolates_models_and_scales_soft_limits() {
        let mut base = test_config("https://openrouter.ai/api/v1".to_string());
        base.model = "google/gemini-4-neon".to_string();
        base.max_input_bytes = 4_000_000;
        base.max_output_tokens = 32_768;
        base.max_tool_calls = 48;
        base.thinking = "default".to_string();
        base.model_settings.insert(
            "local/small-32k".to_string(),
            ModelSettings {
                context_tokens: Some(32_768),
                context_source: Some("custom".to_string()),
                max_output_tokens: Some(4_096),
                thinking: Some("enabled".to_string()),
                tools_enabled: Some(false),
                max_concurrency: None,
            },
        );

        // 1. 同服务商切到内置 128K/8K 模型：不再沿用 32K 输出和 3.2MB 软水位
        let mut ds = base.clone();
        ds.apply_model_settings(Some("deepseek/deepseek-chat"));
        assert_eq!(ds.effective_context_tokens, Some(128_000));
        assert_eq!(ds.max_output_tokens, 8_192);
        assert_eq!(ds.max_tool_calls, 48);
        assert_eq!(context_soft_limit_tokens(&ds), Some(95_846));
        assert!(context_soft_limit_bytes(&ds) < 400_000);

        // 2. 同服务商切到自定义 32K 模型：独立生效上下文、输出、思考与禁用工具
        let mut small = base.clone();
        small.apply_model_settings(Some("local/small-32k"));
        assert_eq!(small.effective_context_tokens, Some(32_768));
        assert_eq!(small.max_output_tokens, 4_096);
        assert_eq!(small.thinking, "enabled");
        assert_eq!(small.max_tool_calls, 0);
        assert_eq!(context_soft_limit_tokens(&small), Some(22_937));
        assert!(context_soft_limit_bytes(&small) < 100_000);

        // 3. 服务商默认禁用工具时，单模型显式启用可覆盖恢复工具预算
        let mut tools_off_provider = base.clone();
        tools_off_provider.max_tool_calls = 0;
        tools_off_provider.model_settings.insert(
            "custom-with-tools".to_string(),
            ModelSettings {
                tools_enabled: Some(true),
                ..ModelSettings::default()
            },
        );
        tools_off_provider.apply_model_settings(Some("custom-with-tools"));
        assert_eq!(tools_off_provider.max_tool_calls, DEFAULT_MAX_TOOL_CALLS);

        // 4. prompt_tokens 提取兼容 OpenAI 与 Anthropic 字段名
        let mut u1 = Map::new();
        u1.insert("prompt_tokens".to_string(), json!(12_345));
        assert_eq!(extract_prompt_tokens(&u1), Some(12_345));
        let mut u2 = Map::new();
        u2.insert("input_tokens".to_string(), json!(9_876));
        assert_eq!(extract_prompt_tokens(&u2), Some(9_876));
    }

    #[test]
    fn build_request_maps_thinking_effort_per_provider_dialect() {
        let msgs = [ChatMessage::user("hi")];

        // 1. default: 不下发任何思考参数
        let mut cfg = test_config("https://api.openai.com/v1".to_string());
        cfg.preset_id = Some("openai".to_string());
        cfg.model = "gpt-6.2-sol".to_string();
        cfg.thinking = "default".to_string();
        let req = build_request(&cfg, &msgs, &[]);
        assert!(req.get("thinking").is_none());
        assert!(req.get("reasoning_effort").is_none());
        assert!(req.get("enable_thinking").is_none());

        // 2. OpenAI: gpt-6 支持 xhigh 与 max；gpt-5.2+ 支持 xhigh（max 收敛为 xhigh）；
        //    gpt-5/5.1/o3 收敛为 high；disabled 按模型分代收敛，gpt-4o 省略
        cfg.thinking = "xhigh".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("xhigh")
        );
        cfg.thinking = "max".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("max")
        );
        cfg.model = "gpt-5.4".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("xhigh")
        );
        cfg.model = "gpt-5.1".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("high")
        );
        cfg.model = "o3".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("high")
        );
        cfg.thinking = "disabled".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("low")
        );
        cfg.model = "gpt-5-mini".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("minimal")
        );
        cfg.model = "gpt-6.2-sol".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("none")
        );
        cfg.model = "gpt-6.2-astra".to_string();
        assert_eq!(
            build_request(&cfg, &msgs, &[])["reasoning_effort"],
            json!("low")
        );
        cfg.model = "gpt-4o".to_string();
        assert!(
            build_request(&cfg, &msgs, &[])
                .get("reasoning_effort")
                .is_none()
        );

        // 3. Gemini: 4 Neon/Hydrogen 支持 xhigh（max 亦映射为 xhigh）；4 Carbon/2.5 收敛为 high；
        //    disabled 在 Gemini 3/4 映射为 minimal，在 Gemini 2.5 映射为 none
        let mut gemini =
            test_config("https://generativelanguage.googleapis.com/v1beta/openai".to_string());
        gemini.preset_id = Some("gemini".to_string());
        gemini.model = "gemini-4-neon".to_string();
        gemini.thinking = "medium".to_string();
        assert_eq!(
            build_request(&gemini, &msgs, &[])["reasoning_effort"],
            json!("medium")
        );
        gemini.thinking = "xhigh".to_string();
        assert_eq!(
            build_request(&gemini, &msgs, &[])["reasoning_effort"],
            json!("xhigh")
        );
        gemini.thinking = "max".to_string();
        assert_eq!(
            build_request(&gemini, &msgs, &[])["reasoning_effort"],
            json!("xhigh")
        );
        gemini.thinking = "disabled".to_string();
        assert_eq!(
            build_request(&gemini, &msgs, &[])["reasoning_effort"],
            json!("minimal")
        );
        gemini.model = "gemini-4-carbon".to_string();
        gemini.thinking = "xhigh".to_string();
        assert_eq!(
            build_request(&gemini, &msgs, &[])["reasoning_effort"],
            json!("high")
        );
        gemini.model = "gemini-2.5-flash".to_string();
        gemini.thinking = "disabled".to_string();
        assert_eq!(
            build_request(&gemini, &msgs, &[])["reasoning_effort"],
            json!("none")
        );

        // 4. DeepSeek: 同时携带 thinking.type=enabled 与 reasoning_effort（xhigh 收敛为 high）
        let mut ds = test_config("https://api.deepseek.com".to_string());
        ds.provider = "deepseek".to_string();
        ds.preset_id = Some("deepseek".to_string());
        ds.model = "deepseek-v4-pro".to_string();
        ds.thinking = "xhigh".to_string();
        let ds_req = build_request(&ds, &msgs, &[]);
        assert_eq!(ds_req["thinking"], json!({ "type": "enabled" }));
        assert_eq!(ds_req["reasoning_effort"], json!("high"));

        // 5. 智谱 GLM: medium/xhigh 映射为 high，max 透传
        let mut glm = test_config("https://open.bigmodel.cn/api/paas/v4".to_string());
        glm.provider = "glm".to_string();
        glm.preset_id = Some("glm".to_string());
        glm.model = "glm-5.4".to_string();
        glm.thinking = "medium".to_string();
        let glm_req = build_request(&glm, &msgs, &[]);
        assert_eq!(glm_req["thinking"], json!({ "type": "enabled" }));
        assert_eq!(glm_req["reasoning_effort"], json!("high"));

        // 6. 阿里云百炼 DashScope: enable_thinking + 独立固定梯度 thinking_budget
        let mut dash = test_config("https://dashscope.aliyuncs.com/compatible-mode/v1".to_string());
        dash.preset_id = Some("dashscope".to_string());
        dash.model = "qwen4-max".to_string();
        dash.max_output_tokens = 4_096;
        dash.thinking = "low".to_string();
        let dash_low = build_request(&dash, &msgs, &[]);
        assert_eq!(dash_low["enable_thinking"], json!(true));
        assert_eq!(dash_low["thinking_budget"], json!(2_048));
        dash.thinking = "xhigh".to_string();
        assert_eq!(
            build_request(&dash, &msgs, &[])["thinking_budget"],
            json!(24_576)
        );
        dash.thinking = "max".to_string();
        assert_eq!(
            build_request(&dash, &msgs, &[])["thinking_budget"],
            json!(32_768)
        );
        dash.thinking = "disabled".to_string();
        let dash_off = build_request(&dash, &msgs, &[]);
        assert_eq!(dash_off["enable_thinking"], json!(false));
        assert!(dash_off.get("thinking_budget").is_none());

        // 7. 硅基流动 SiliconFlow: enable_thinking + thinking_budget，max 同步携带 reasoning_effort=max
        let mut sf = test_config("https://api.siliconflow.cn/v1".to_string());
        sf.preset_id = Some("siliconflow".to_string());
        sf.model = "deepseek-ai/DeepSeek-V4.1-Flash".to_string();
        sf.thinking = "disabled".to_string();
        let sf_off = build_request(&sf, &msgs, &[]);
        assert_eq!(sf_off["enable_thinking"], json!(false));
        assert!(sf_off.get("reasoning_effort").is_none());
        sf.thinking = "low".to_string();
        let sf_low = build_request(&sf, &msgs, &[]);
        assert_eq!(sf_low["enable_thinking"], json!(true));
        assert_eq!(sf_low["thinking_budget"], json!(2_048));
        assert!(sf_low.get("reasoning_effort").is_none());
        sf.thinking = "max".to_string();
        let sf_max = build_request(&sf, &msgs, &[]);
        assert_eq!(sf_max["enable_thinking"], json!(true));
        assert_eq!(sf_max["thinking_budget"], json!(32_768));
        assert_eq!(sf_max["reasoning_effort"], json!("max"));

        // 8. 火山方舟 Volcengine: thinking.type + reasoning_effort (xhigh/max -> high)
        let mut ark = test_config("https://ark.cn-beijing.volces.com/api/v3".to_string());
        ark.preset_id = Some("volcengine".to_string());
        ark.model = "doubao-seed-evolving".to_string();
        ark.thinking = "xhigh".to_string();
        let ark_req = build_request(&ark, &msgs, &[]);
        assert_eq!(ark_req["thinking"], json!({ "type": "enabled" }));
        assert_eq!(ark_req["reasoning_effort"], json!("high"));

        // 9. 域名边界检查：仿冒后缀/含关键字的自建代理不误判为特定厂商方言
        let mut proxy = test_config("https://dashscope.myproxy.local/v1".to_string());
        proxy.thinking = "disabled".to_string();
        let proxy_req = build_request(&proxy, &msgs, &[]);
        assert_eq!(proxy_req["reasoning_effort"], json!("none"));
        assert!(proxy_req.get("enable_thinking").is_none());
        let mut fake_glm = test_config("https://notbigmodel.cn/v1".to_string());
        fake_glm.thinking = "disabled".to_string();
        let fake_glm_req = build_request(&fake_glm, &msgs, &[]);
        assert_eq!(fake_glm_req["reasoning_effort"], json!("none"));
        assert!(fake_glm_req.get("thinking").is_none());

        // 10. 模型级 thinking 覆盖支持 xhigh 与 max 档位
        let mut per_model = test_config("https://openrouter.ai/api/v1".to_string());
        per_model.model = "openai/gpt-6.2-sol".to_string();
        per_model.model_settings.insert(
            "openai/gpt-6.2-sol".to_string(),
            ModelSettings {
                thinking: Some("xhigh".to_string()),
                ..ModelSettings::default()
            },
        );
        per_model.apply_model_settings(None);
        assert_eq!(per_model.thinking, "xhigh");
        assert_eq!(
            build_request(&per_model, &msgs, &[])["reasoning_effort"],
            json!("xhigh")
        );
    }

    #[test]
    fn parses_rate_limit_headers_durations_and_bodies() {
        use chrono::TimeZone;
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

        let now = Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();

        // 1. duration parser
        assert_eq!(parse_duration_hint_ms("450ms"), Some(450));
        assert_eq!(parse_duration_hint_ms("12.5s"), Some(12_500));
        assert_eq!(parse_duration_hint_ms("1m30s"), Some(90_000));
        assert_eq!(parse_duration_hint_ms("24h"), Some(86_400_000));
        assert_eq!(parse_duration_hint_ms("invalid"), None);

        // 2. retry-after-ms takes precedence over Retry-After
        let mut h = HeaderMap::new();
        h.insert(
            HeaderName::from_static("retry-after-ms"),
            HeaderValue::from_static("1750"),
        );
        h.insert(reqwest::header::RETRY_AFTER, HeaderValue::from_static("10"));
        assert_eq!(
            parse_rate_limit_header_delay(&h, now),
            RateLimitHeaderDelay {
                authoritative_ms: Some(1750),
                hint_ms: None,
            }
        );

        // 3. Retry-After HTTP-Date
        let mut h_date = HeaderMap::new();
        h_date.insert(
            reqwest::header::RETRY_AFTER,
            HeaderValue::from_static("Sun, 06 Dec 2026 12:00:15 GMT"),
        );
        assert_eq!(
            parse_rate_limit_header_delay(&h_date, now),
            RateLimitHeaderDelay {
                authoritative_ms: Some(15_000),
                hint_ms: None,
            }
        );

        // 4. Exhausted remaining==0 pair wins over non-exhausted daily reset
        let mut h_pairs = HeaderMap::new();
        h_pairs.insert(
            HeaderName::from_static("x-ratelimit-remaining-requests"),
            HeaderValue::from_static("100"),
        );
        h_pairs.insert(
            HeaderName::from_static("x-ratelimit-reset-requests"),
            HeaderValue::from_static("24h"),
        );
        h_pairs.insert(
            HeaderName::from_static("x-ratelimit-remaining-tokens"),
            HeaderValue::from_static("0"),
        );
        h_pairs.insert(
            HeaderName::from_static("x-ratelimit-reset-tokens"),
            HeaderValue::from_static("18s"),
        );
        assert_eq!(
            parse_rate_limit_header_delay(&h_pairs, now),
            RateLimitHeaderDelay {
                authoritative_ms: Some(18_000),
                hint_ms: None,
            }
        );

        // 4b. Non-exhausted buckets (remaining > 0) are ignored even with long daily resets
        let mut h_non_exhausted = HeaderMap::new();
        h_non_exhausted.insert(
            HeaderName::from_static("x-ratelimit-remaining-requests"),
            HeaderValue::from_static("100"),
        );
        h_non_exhausted.insert(
            HeaderName::from_static("x-ratelimit-reset-requests"),
            HeaderValue::from_static("24h"),
        );
        h_non_exhausted.insert(
            HeaderName::from_static("x-ratelimit-remaining-tokens"),
            HeaderValue::from_static("50000"),
        );
        h_non_exhausted.insert(
            HeaderName::from_static("x-ratelimit-reset-tokens"),
            HeaderValue::from_static("120s"),
        );
        assert_eq!(
            parse_rate_limit_header_delay(&h_non_exhausted, now),
            RateLimitHeaderDelay::default()
        );

        // 4c. Generic x-ratelimit-reset without remaining is advisory only (never authoritative)
        let mut h_unpaired = HeaderMap::new();
        h_unpaired.insert(
            HeaderName::from_static("x-ratelimit-reset"),
            HeaderValue::from_static("24h"),
        );
        assert_eq!(
            parse_rate_limit_header_delay(&h_unpaired, now),
            RateLimitHeaderDelay {
                authoritative_ms: None,
                hint_ms: Some(86_400_000),
            }
        );

        // 4d. Generic x-ratelimit-remaining==0 paired with x-ratelimit-reset is authoritative
        let mut h_generic_exhausted = HeaderMap::new();
        h_generic_exhausted.insert(
            HeaderName::from_static("x-ratelimit-remaining"),
            HeaderValue::from_static("0"),
        );
        h_generic_exhausted.insert(
            HeaderName::from_static("x-ratelimit-reset"),
            HeaderValue::from_static("120s"),
        );
        assert_eq!(
            parse_rate_limit_header_delay(&h_generic_exhausted, now),
            RateLimitHeaderDelay {
                authoritative_ms: Some(120_000),
                hint_ms: None,
            }
        );

        // 5. Anthropic RFC 3339 reset header
        let mut h_anth = HeaderMap::new();
        h_anth.insert(
            HeaderName::from_static("anthropic-ratelimit-tokens-remaining"),
            HeaderValue::from_static("0"),
        );
        h_anth.insert(
            HeaderName::from_static("anthropic-ratelimit-tokens-reset"),
            HeaderValue::from_static("2026-12-06T12:00:22Z"),
        );
        assert_eq!(
            parse_rate_limit_header_delay(&h_anth, now),
            RateLimitHeaderDelay {
                authoritative_ms: Some(22_000),
                hint_ms: None,
            }
        );

        // 6. Gemini RetryInfo in array JSON is transient when retryDelay <= 60s
        let gemini_transient = r#"[{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details. PerMinute limit reached.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"14s"}]}}]"#;
        let g_info = inspect_rate_limit_body(gemini_transient);
        assert!(!g_info.is_hard_quota);
        assert_eq!(g_info.retry_delay_ms, Some(14_000));

        // 7. OpenAI insufficient_quota / Chinese balance exhausted -> hard quota
        let openai_quota = r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","code":"insufficient_quota"}}"#;
        let o_info = inspect_rate_limit_body(openai_quota);
        assert!(o_info.is_hard_quota);
        assert!(
            o_info
                .detail
                .as_deref()
                .unwrap()
                .contains("exceeded your current quota")
        );

        let cn_quota = r#"{"error":{"message":"当前账户余额不足，请充值后重试"}}"#;
        assert!(inspect_rate_limit_body(cn_quota).is_hard_quota);

        // 8. Backoff schedule is 3s / 6s / 12s (+ 0..30% jitter), no 24s tier
        assert_eq!(RATE_LIMIT_MAX_RETRIES, 3);
        assert_eq!(RATE_LIMIT_BACKOFF_MS, [3_000, 6_000, 12_000]);
        for _ in 0..20 {
            let d0 = rate_limit_backoff_ms(0);
            let d1 = rate_limit_backoff_ms(1);
            let d2 = rate_limit_backoff_ms(2);
            assert!((3_000..=3_900).contains(&d0));
            assert!((6_000..=7_800).contains(&d1));
            assert!((12_000..=15_600).contains(&d2));
        }
    }

    #[tokio::test]
    async fn complete_retries_429_up_to_three_times_and_reports_notices() {
        use std::sync::{
            Mutex as StdMutex,
            atomic::{AtomicUsize, Ordering},
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen_srv = Arc::clone(&seen);
        let server = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            for i in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = sock.read(&mut buf).await.unwrap();
                seen_srv.fetch_add(1, Ordering::SeqCst);
                if i < 3 {
                    sock.write_all(
                        b"HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: 36\r\n\r\n{\"error\":{\"message\":\"rpm exceeded\"}}",
                    )
                    .await
                    .unwrap();
                } else {
                    let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"recovered\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let notices = Arc::new(StdMutex::new(Vec::<RetryNotice>::new()));
        let notices_cb = Arc::clone(&notices);
        let cfg = test_config(format!("http://{addr}"));
        let cancel = CancellationToken::new();
        let comp = complete(
            &cfg,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &cancel,
            |_| {},
            CompleteOptions {
                on_retry: Some(RetryNoticeCallback::new(move |n| {
                    notices_cb.lock().unwrap().push(n);
                })),
                ..CompleteOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(comp.message.content.as_deref(), Some("recovered"));
        server.await.unwrap();
        assert_eq!(seen.load(Ordering::SeqCst), 4);
        let recorded = notices.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(
            recorded
                .iter()
                .map(|n| (n.status, n.attempt, n.max_retries))
                .collect::<Vec<_>>(),
            vec![(429, 1, 3), (429, 2, 3), (429, 3, 3)]
        );
    }

    #[tokio::test]
    async fn complete_fast_fails_hard_quota_and_over_60s_wait_without_retrying() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Case 1: insufficient_quota fails immediately after 1 request
        let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let hits1 = Arc::new(AtomicUsize::new(0));
        let hits1_srv = Arc::clone(&hits1);
        let srv1 = tokio::spawn(async move {
            let (mut sock, _) = listener1.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await.unwrap();
            hits1_srv.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#;
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let cfg1 = test_config(format!("http://{addr1}"));
        let err1 = complete(
            &cfg1,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &CancellationToken::new(),
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err1.code, "RATE_LIMITED");
        assert_eq!(err1.i18n_key.as_deref(), Some("provider.quotaExhausted"));
        assert_eq!(hits1.load(Ordering::SeqCst), 1);
        srv1.await.unwrap();

        // Case 2: Retry-After: 120 (> 60s) fails immediately without sleeping or retrying
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let hits2 = Arc::new(AtomicUsize::new(0));
        let hits2_srv = Arc::clone(&hits2);
        let srv2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await.unwrap();
            hits2_srv.fetch_add(1, Ordering::SeqCst);
            let resp = "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 120\r\nContent-Length: 0\r\n\r\n";
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let cfg2 = test_config(format!("http://{addr2}"));
        let err2 = complete(
            &cfg2,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &CancellationToken::new(),
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err2.code, "RATE_LIMITED");
        assert_eq!(
            err2.i18n_key.as_deref(),
            Some("provider.rateLimitedLongWait")
        );
        assert_eq!(
            err2.params
                .as_ref()
                .and_then(|m| m.get("seconds"))
                .map(String::as_str),
            Some("120")
        );
        assert_eq!(hits2.load(Ordering::SeqCst), 1);
        srv2.await.unwrap();

        // Case 3: Persistent transient 429 stops after 3 retries (4 requests total)
        let listener3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr3 = listener3.local_addr().unwrap();
        let hits3 = Arc::new(AtomicUsize::new(0));
        let hits3_srv = Arc::clone(&hits3);
        let srv3 = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            for _ in 0..4 {
                let (mut sock, _) = listener3.accept().await.unwrap();
                let _ = sock.read(&mut buf).await.unwrap();
                hits3_srv.fetch_add(1, Ordering::SeqCst);
                let resp = "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n";
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let cfg3 = test_config(format!("http://{addr3}"));
        let err3 = complete(
            &cfg3,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &CancellationToken::new(),
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err3.code, "RATE_LIMITED");
        assert_eq!(
            err3.i18n_key.as_deref(),
            Some("provider.rateLimitedAfterRetries")
        );
        assert_eq!(hits3.load(Ordering::SeqCst), 4);
        srv3.await.unwrap();

        // Case 4: Non-exhausted daily reset header does NOT abort recovery or override short body retryDelay
        let listener4 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr4 = listener4.local_addr().unwrap();
        let hits4 = Arc::new(AtomicUsize::new(0));
        let hits4_srv = Arc::clone(&hits4);
        let srv4 = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            for attempt in 0..2 {
                let (mut sock, _) = listener4.accept().await.unwrap();
                let _ = sock.read(&mut buf).await.unwrap();
                hits4_srv.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    let body = r#"[{"error":{"code":429,"message":"Concurrent burst limit, please retry.","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"0.05s"}]}}]"#;
                    let resp = format!(
                        "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nx-ratelimit-remaining-requests: 100\r\nx-ratelimit-reset-requests: 24h\r\nx-ratelimit-reset: 24h\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"recovered-429\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });
        let cfg4 = test_config(format!("http://{addr4}"));
        let notices4 = Arc::new(Mutex::new(Vec::<RetryNotice>::new()));
        let notices4_cb = Arc::clone(&notices4);
        let res4 = complete(
            &cfg4,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &CancellationToken::new(),
            |_| {},
            CompleteOptions {
                on_retry: Some(RetryNoticeCallback::new(move |n| {
                    notices4_cb.lock().unwrap().push(n);
                })),
                ..CompleteOptions::default()
            },
        )
        .await
        .expect("non-exhausted daily header should allow short body retry to recover");
        srv4.await.unwrap();
        assert_eq!(res4.message.content.as_deref(), Some("recovered-429"));
        assert_eq!(hits4.load(Ordering::SeqCst), 2);
        let recorded4 = notices4.lock().unwrap();
        assert_eq!(recorded4.len(), 1);
        assert_eq!(recorded4[0].delay_ms, 50);
    }

    #[tokio::test]
    async fn rate_limit_surfaces_upstream_detail_and_google_quota_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            let body = r#"[{"error":{"code":429,"message":"Resource has been exhausted (e.g. check quota).","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateContentInputTokensPerModelPerMinute-PaidTier"}]}]}}]"#;
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let cfg = test_config(format!("http://{addr}"));
        let err = complete(
            &cfg,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &CancellationToken::new(),
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        srv.await.unwrap();
        assert_eq!(err.code, "RATE_LIMITED");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("provider.rateLimitedAfterRetriesWithDetail")
        );
        let detail = err
            .params
            .as_ref()
            .and_then(|m| m.get("detail"))
            .map(String::as_str)
            .unwrap_or("");
        assert!(detail.contains("Resource has been exhausted"));
        assert!(detail.contains("GenerateContentInputTokensPerModelPerMinute-PaidTier"));

        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await.unwrap();
            let body = r#"{"error":{"message":"TPM window exceeded, retry in 90s"}}"#;
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nRetry-After: 90\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let cfg2 = test_config(format!("http://{addr2}"));
        let err2 = complete(
            &cfg2,
            "",
            &[ChatMessage::user("hi")],
            &[],
            &CancellationToken::new(),
            |_| {},
            CompleteOptions::default(),
        )
        .await
        .unwrap_err();
        srv2.await.unwrap();
        assert_eq!(
            err2.i18n_key.as_deref(),
            Some("provider.rateLimitedLongWaitWithDetail")
        );
        assert_eq!(
            err2.params
                .as_ref()
                .and_then(|m| m.get("seconds"))
                .map(String::as_str),
            Some("90")
        );
        assert!(
            err2.params
                .as_ref()
                .and_then(|m| m.get("detail"))
                .is_some_and(|d| d.contains("TPM window exceeded"))
        );
    }

    #[tokio::test]
    async fn concurrency_pool_enforces_profile_and_model_limits_and_cancel() {
        let pool = ConcurrencyPool::default();
        // Same profile limit=2 shared across two models without override
        let gate_a = pool.gate("prof-1", "model-a", 2, None);
        let gate_b = pool.gate("prof-1", "model-b", 2, None);
        let p1 = gate_a.try_acquire().expect("slot 1");
        let p2 = gate_b.try_acquire().expect("slot 2");
        assert!(gate_a.try_acquire().is_none());
        assert!(gate_b.try_acquire().is_none());

        // Waiting on a contended gate cancels cleanly
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = gate_a
            .acquire(RequestPriority::Subagent, &cancel, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, "CANCELLED");

        drop(p1);
        let p3 = gate_b.try_acquire().expect("slot freed");
        drop((p2, p3));

        // Stricter model override (1 under profile 4) caps model at 1 and counts against profile
        let strict = pool.gate("prof-2", "free-model", 4, Some(1));
        let sibling = pool.gate("prof-2", "paid-model", 4, None);
        let ps1 = strict.try_acquire().expect("strict 1");
        assert!(strict.try_acquire().is_none());
        let pp1 = sibling.try_acquire().expect("paid 1");
        let pp2 = sibling.try_acquire().expect("paid 2");
        let pp3 = sibling.try_acquire().expect("paid 3");
        assert!(sibling.try_acquire().is_none(), "profile cap 4 reached");
        drop((ps1, pp1, pp2, pp3));

        // Looser model override (4 under profile 2) runs independently up to 4
        let loose = pool.gate("prof-3", "high-tier", 2, Some(4));
        let pl = [
            loose.try_acquire().unwrap(),
            loose.try_acquire().unwrap(),
            loose.try_acquire().unwrap(),
            loose.try_acquire().unwrap(),
        ];
        assert!(loose.try_acquire().is_none());
        drop(pl);

        // Zero (subagents disabled) still allows 1 serial request slot
        let serial = pool.gate("prof-4", "local", 0, None);
        let p_zero = serial.try_acquire().expect("serial slot");
        assert!(serial.try_acquire().is_none());
        drop(p_zero);

        // Effective concurrency resolution helper
        let mut cfg = test_config("https://api.example.com/v1".to_string());
        assert_eq!(cfg.provider_max_concurrency(), 4);
        assert_eq!(cfg.effective_max_concurrency(), 4);
        cfg.max_concurrency = Some(2);
        assert_eq!(cfg.effective_max_concurrency(), 2);
        cfg.model_settings.insert(
            "test-model".to_string(),
            ModelSettings {
                max_concurrency: Some(0),
                ..ModelSettings::default()
            },
        );
        assert_eq!(cfg.model_max_concurrency_override(), Some(0));
        assert_eq!(cfg.effective_max_concurrency(), 0);
    }

    #[tokio::test]
    async fn adaptive_concurrency_aimd_epoch_dedup_last_good_cooldown_and_priority() {
        let pool = ConcurrencyPool::default();
        let gate = pool.gate("prof-aimd", "model-x", 4, None);
        assert_eq!(gate.current_cap(), 4);

        // Wave 1 (epoch 0): 4 requests in flight; 2 hit 429 in the same wave -> epoch dedup drops 4 -> 2 once.
        let p1 = gate.try_acquire().expect("slot 1");
        let p2 = gate.try_acquire().expect("slot 2");
        let p3 = gate.try_acquire().expect("slot 3");
        let p4 = gate.try_acquire().expect("slot 4");
        assert!(gate.try_acquire().is_none());

        p3.mark_throttled(90);
        assert_eq!(gate.current_cap(), 2, "AIMD halves 4 -> 2 on first 429");
        p4.mark_throttled(90);
        assert_eq!(
            gate.current_cap(),
            2,
            "same-epoch 429 must not slash cap twice"
        );
        // Old-epoch successes must not advance recovery counter prematurely.
        p1.mark_succeeded();
        p2.mark_succeeded();
        assert_eq!(gate.current_cap(), 2);

        // During shared cooldown, try_acquire must be blocked.
        assert!(
            gate.try_acquire().is_none(),
            "bucket cooldown blocks immediate dispatch"
        );

        // Queue a Subagent waiter first, then a Lead waiter during cooldown; Lead must wake first!
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let cancel = CancellationToken::new();

        let gate_sub = gate.clone();
        let cancel_sub = cancel.clone();
        let order_sub = Arc::clone(&order);
        let h_sub = tokio::spawn(async move {
            let p = gate_sub
                .acquire(RequestPriority::Subagent, &cancel_sub, None)
                .await
                .unwrap();
            order_sub.lock().unwrap().push("sub");
            tokio::time::sleep(Duration::from_millis(25)).await;
            drop(p);
        });
        tokio::time::sleep(Duration::from_millis(10)).await;

        let gate_lead = gate.clone();
        let cancel_lead = cancel.clone();
        let order_lead = Arc::clone(&order);
        let h_lead = tokio::spawn(async move {
            let p = gate_lead
                .acquire(RequestPriority::Lead, &cancel_lead, None)
                .await
                .unwrap();
            order_lead.lock().unwrap().push("lead");
            tokio::time::sleep(Duration::from_millis(25)).await;
            drop(p);
        });

        let (r1, r2) = tokio::join!(h_sub, h_lead);
        r1.unwrap();
        r2.unwrap();
        assert_eq!(
            order.lock().unwrap().first().copied(),
            Some("lead"),
            "Lead priority must be admitted ahead of queued Subagents"
        );

        // 4 consecutive saturated successes at cap=2 -> records last_good=2 and probes cap=3.
        for _ in 0..ADAPTIVE_SUCCESS_THRESHOLD {
            let a = gate.try_acquire().expect("cap=2 slot A");
            let b = gate.try_acquire().expect("cap=2 slot B");
            a.mark_succeeded();
            drop(b);
        }
        assert_eq!(
            gate.current_cap(),
            3,
            "4 saturated successes must probe cap 2 -> 3"
        );

        // Hitting 429 at probed cap=3 snaps back to last_good=2 (NOT 3/2 = 1).
        let q1 = gate.try_acquire().unwrap();
        let q2 = gate.try_acquire().unwrap();
        let q3 = gate.try_acquire().unwrap();
        q3.mark_throttled(0);
        drop((q1, q2));
        assert_eq!(
            gate.current_cap(),
            2,
            "429 above last_good must snap back to last_good=2"
        );

        // Cancelling a queued waiter must never leak in_flight slots.
        let hold1 = gate.try_acquire().unwrap();
        let hold2 = gate.try_acquire().unwrap();
        let cancel_q = CancellationToken::new();
        let gate_q = gate.clone();
        let cancel_q_task = cancel_q.clone();
        let h_cancel = tokio::spawn(async move {
            gate_q
                .acquire(RequestPriority::Subagent, &cancel_q_task, None)
                .await
        });
        tokio::time::sleep(Duration::from_millis(15)).await;
        cancel_q.cancel();
        assert_eq!(h_cancel.await.unwrap().unwrap_err().code, "CANCELLED");
        drop((hold1, hold2));
        let check1 = gate.try_acquire().expect("no leaked slot 1");
        let check2 = gate.try_acquire().expect("no leaked slot 2");
        drop((check1, check2));
    }

    #[tokio::test]
    async fn complete_releases_permit_on_429_and_converges_under_two_slot_server() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let total_429 = Arc::new(AtomicUsize::new(0));
        let stop = CancellationToken::new();

        let active_srv = Arc::clone(&active);
        let total_429_srv = Arc::clone(&total_429);
        let stop_srv = stop.clone();
        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = stop_srv.cancelled() => break,
                    res = listener.accept() => res,
                };
                let Ok((mut sock, _)) = accepted else {
                    break;
                };
                let active_conn = Arc::clone(&active_srv);
                let total_429_conn = Arc::clone(&total_429_srv);
                tokio::spawn(async move {
                    let cur = active_conn.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    // Hold connection briefly so concurrent arrivals overlap reliably.
                    tokio::time::sleep(Duration::from_millis(70)).await;
                    let resp = if cur > 2 {
                        total_429_conn.fetch_add(1, Ordering::SeqCst);
                        let body =
                            r#"{"error":{"message":"concurrency limit 2","retry_after_ms":80}}"#;
                        format!(
                            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        let body = concat!(
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                    active_conn.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        let pool = ConcurrencyPool::default();
        let gate = pool.gate("prof-conv", "glm", 4, None);
        let cfg = test_config(format!("http://{addr}/v1"));
        let cancel = CancellationToken::new();

        let mut handles = Vec::new();
        for _ in 0..4 {
            let cfg_c = cfg.clone();
            let gate_c = gate.clone();
            let cancel_c = cancel.clone();
            handles.push(tokio::spawn(async move {
                complete(
                    &cfg_c,
                    "",
                    &[ChatMessage::user("hi")],
                    &[],
                    &cancel_c,
                    |_| {},
                    CompleteOptions {
                        request_gate: Some(gate_c),
                        request_priority: RequestPriority::Subagent,
                        ..CompleteOptions::default()
                    },
                )
                .await
            }));
        }

        for h in handles {
            let res = h
                .await
                .unwrap()
                .expect("all 4 requests should converge and succeed");
            assert_eq!(res.message.content.as_deref(), Some("ok"));
        }
        stop.cancel();
        let _ = server.await;
        assert!(
            total_429.load(Ordering::SeqCst) >= 1,
            "initial wave of 4 should have hit the 2-concurrency limit"
        );
        assert_eq!(
            gate.current_cap(),
            2,
            "AIMD should converge cap from 4 down to 2"
        );
    }
}
