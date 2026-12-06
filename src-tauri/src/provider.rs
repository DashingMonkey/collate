use crate::i18n::{collate_error, error_t};
use collate_core::error::AppError;
use rand::Rng;
use regex::Regex;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::OnceLock,
    time::Duration,
};
use tokio::time::{Instant, sleep, sleep_until};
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
/// 与主流 SDK 一致：1 次首发 + 2 次重试，只覆盖首字节到达前的失败。
const MAX_COMPLETION_ATTEMPTS: u32 = 3;
const RETRY_BASE_MS: u64 = 400;
const RETRY_MAX_MS: u64 = 8_000;
const RETRY_AFTER_MAX_MS: u64 = 30_000;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub models: Option<Vec<String>>,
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
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub exclusions: Vec<String>,
    #[serde(default = "default_thinking")]
    pub thinking: String,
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

#[derive(Debug, Clone, Default)]
pub struct CompleteOptions {
    pub max_content_bytes: Option<usize>,
    pub max_reasoning_bytes: Option<usize>,
    pub max_wire_bytes: Option<usize>,
    pub idle_timeout_ms: Option<u64>,
    pub total_timeout_ms: Option<u64>,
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

/// OpenAI 新一代与 o 系列推理模型在 Chat Completions 接口中已废弃 `max_tokens`，
/// 传 `max_tokens` 会直接返回 HTTP 400，需改传 `max_completion_tokens`。
pub fn uses_max_completion_tokens(provider: &str, model: &str) -> bool {
    if provider != "compatible" {
        return false;
    }
    let normalized = model.trim().to_ascii_lowercase();
    let without_vendor = normalized
        .rsplit_once('/')
        .map_or(normalized.as_str(), |(_, tail)| tail);
    let bare = without_vendor
        .split_once(':')
        .map_or(without_vendor, |(head, _)| head);
    let matches_prefix = |prefix: &str| {
        bare == prefix
            || bare
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
    };
    matches_prefix("gpt-5")
        || matches_prefix("gpt-6")
        || matches_prefix("o1")
        || matches_prefix("o3")
        || matches_prefix("o4")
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
        if config.provider != "compatible" && config.thinking != "default" {
            obj.insert("thinking".to_string(), json!({ "type": config.thinking }));
        }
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

/// 上下文软水位：达到输入预算的 80% 时停止取证，要求模型收尾。
/// 留出的 20% 用于收尾轮本身与工具结果的最后增量，硬上限仍由 `complete` 把关。
pub fn context_soft_limit_bytes(config: &ProfileConfig) -> usize {
    config.max_input_bytes.saturating_mul(4) / 5
}

fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|secs| secs.saturating_mul(1000).min(RETRY_AFTER_MAX_MS))
}

/// 指数退避 + 抖动；服务端给出 `Retry-After` 时优先遵循。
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
    let total_deadline = Instant::now() + Duration::from_millis(total_timeout_ms);

    // 只在首字节到达前重试：连接失败、首字节超时、429 与 5xx。
    // 一旦开始接收 SSE，就不再重试，避免把半份输出拼接成错误结果。
    let mut attempt: u32 = 0;
    let response = loop {
        if cancel.is_cancelled() {
            return Err(collate_error("CANCELLED", "core.cancelled", &[]));
        }
        let remaining = total_deadline.saturating_duration_since(Instant::now());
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
                if retryable_status(status) && attempt + 1 < MAX_COMPLETION_ATTEMPTS {
                    let delay = retry_backoff_ms(attempt + 1, parse_retry_after_ms(resp.headers()));
                    if retry_delay_fits(delay, total_deadline) {
                        attempt += 1;
                        drop(resp);
                        wait_retry(delay, cancel).await?;
                        continue;
                    }
                }
                break resp;
            }
            Some(Err(_)) => {
                if attempt + 1 < MAX_COMPLETION_ATTEMPTS {
                    let delay = retry_backoff_ms(attempt + 1, None);
                    if retry_delay_fits(delay, total_deadline) {
                        attempt += 1;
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
            preset_id: None,
            provider: "compatible".to_string(),
            auth_mode: Some("none".to_string()),
            env_var: None,
            max_output_tokens: 4096,
            max_input_bytes: 200_000,
            max_tool_calls: 10,
            timeout_seconds: 10,
            exclusions: vec![],
            thinking: "default".to_string(),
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
}
