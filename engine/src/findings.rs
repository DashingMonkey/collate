use crate::{
    i18n::Locale,
    provider::{ToolDefinition, ToolDefinitionFunction},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

pub const MAX_STRUCTURED_FINDINGS: usize = 50;
pub const MAX_SUMMARY_CHARS: usize = 1000;
pub const MAX_TITLE_CHARS: usize = 160;
pub const MAX_EVIDENCE_CHARS: usize = 600;
pub const MAX_IMPACT_CHARS: usize = 400;
pub const MAX_FIX_CHARS: usize = 600;
pub const DEFAULT_HOOK_MIN_CONFIDENCE: u8 = 80;
pub const FINDINGS_COMMENT_PREFIX: &str = "<!-- collate-findings-v1";
pub const FINDINGS_COMMENT_SUFFIX: &str = "-->";

/// 统一 4 级严重度，兼容既有 3 级模板及常见别名归一化。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

impl Severity {
    pub fn weight(self) -> u8 {
        match self {
            Self::Critical => 4,
            Self::High => 3,
            Self::Medium => 2,
            Self::Low => 1,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    pub fn display_label(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Critical, Locale::ZhCn) => "严重",
            (Self::High, Locale::ZhCn) => "高危",
            (Self::Medium, Locale::ZhCn) => "中危",
            (Self::Low, Locale::ZhCn) => "低危",
            (Self::Critical, Locale::En) => "Critical",
            (Self::High, Locale::En) => "High",
            (Self::Medium, Locale::En) => "Medium",
            (Self::Low, Locale::En) => "Low",
        }
    }

    pub fn parse_alias(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" | "blocker" | "p0" | "sev0" | "严重" | "必须修复" | "阻塞" => {
                Some(Self::Critical)
            }
            "high" | "major" | "error" | "p1" | "sev1" | "高危" | "高" => Some(Self::High),
            "medium" | "moderate" | "warning" | "warn" | "p2" | "sev2" | "警告" | "建议修复"
            | "中危" | "中" => Some(Self::Medium),
            "low" | "minor" | "info" | "suggestion" | "nit" | "p3" | "sev3" | "建议"
            | "可选优化" | "低危" | "低" => Some(Self::Low),
            _ => None,
        }
    }
}

impl Ord for Severity {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.weight().cmp(&other.weight())
    }
}

impl PartialOrd for Severity {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 门禁失败阈值；数值越大表示门禁越严格（`Low` 最严，`None` 最宽松）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailOnThreshold {
    Critical,
    High,
    Medium,
    Low,
    #[default]
    None,
}

impl FailOnThreshold {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" => Some(Self::Critical),
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            "none" | "off" | "disabled" => Some(Self::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::None => "none",
        }
    }

    /// 门禁严格度排序：None(0) < Critical(1) < High(2) < Medium(3) < Low(4)。
    pub fn strictness(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Critical => 1,
            Self::High => 2,
            Self::Medium => 3,
            Self::Low => 4,
        }
    }

    /// 仅在候选阈值严格高于当前阈值时才收紧（防止不可信仓库 `.collate.toml` 放宽门禁）。
    pub fn tighten(self, candidate: Self) -> Self {
        if candidate.strictness() > self.strictness() {
            candidate
        } else {
            self
        }
    }

    pub fn matches(self, severity: Severity) -> bool {
        match self {
            Self::None => false,
            Self::Critical => severity >= Severity::Critical,
            Self::High => severity >= Severity::High,
            Self::Medium => severity >= Severity::Medium,
            Self::Low => severity >= Severity::Low,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeverityCounts {
    pub critical: u32,
    pub high: u32,
    pub medium: u32,
    pub low: u32,
}

impl SeverityCounts {
    pub fn from_findings(findings: &[Finding]) -> Self {
        let mut counts = Self::default();
        for f in findings {
            match f.severity {
                Severity::Critical => counts.critical += 1,
                Severity::High => counts.high += 1,
                Severity::Medium => counts.medium += 1,
                Severity::Low => counts.low += 1,
            }
        }
        counts
    }

    pub fn total(&self) -> u32 {
        self.critical + self.high + self.medium + self.low
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub id: String,
    pub severity: Severity,
    pub confidence: u8,
    pub repo: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub title: String,
    pub evidence: String,
    pub impact: String,
    pub fix: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredReview {
    pub summary: String,
    pub findings: Vec<Finding>,
    pub severity_counts: SeverityCounts,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub structured_parse_failed: bool,
}

impl StructuredReview {
    pub fn from_parts(summary: String, mut findings: Vec<Finding>) -> Self {
        findings.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then_with(|| b.confidence.cmp(&a.confidence))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
        });
        for (idx, f) in findings.iter_mut().enumerate() {
            f.id = format!("F{}", idx + 1);
        }
        let severity_counts = SeverityCounts::from_findings(&findings);
        Self {
            summary: truncate_chars(summary.trim(), MAX_SUMMARY_CHARS),
            findings,
            severity_counts,
            structured_parse_failed: false,
        }
    }

    pub fn parse_failed() -> Self {
        Self {
            summary: String::new(),
            findings: Vec::new(),
            severity_counts: SeverityCounts::default(),
            structured_parse_failed: true,
        }
    }
}

/// 严格有界的 `submit_review_result` 工具定义（不携带大段 Markdown，避免触碰 64 KiB 工具参数上限）。
pub fn build_submit_review_result_tool(locale: Locale) -> ToolDefinition {
    let en = locale == Locale::En;
    ToolDefinition {
        kind: "function".to_string(),
        function: ToolDefinitionFunction {
            name: "submit_review_result".to_string(),
            description: if en {
                "Submit the final structured code review result and end the review immediately. Report only concrete, evidence-backed defects verified from diffs/files you actually read. Use 4-tier severity (critical, high, medium, low) and confidence (0-100)."
            } else {
                "提交最终结构化审查结果并立即结束审查。仅报告你实际阅读过 Diff/源码并确认存在证据的具体缺陷，使用 4 级严重度（critical/high/medium/low）与置信度（0-100）。"
            }
            .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": if en {
                            "Concise summary of the review outcome (<= 1000 chars)."
                        } else {
                            "简洁审查总结（不超过 1000 字）。"
                        }
                    },
                    "findings": {
                        "type": "array",
                        "maxItems": MAX_STRUCTURED_FINDINGS,
                        "description": if en {
                            "Concrete verified findings (empty array if no defects found)."
                        } else {
                            "已核实的具体问题列表（无缺陷时传空数组）。"
                        },
                        "items": {
                            "type": "object",
                            "properties": {
                                "severity": {
                                    "type": "string",
                                    "enum": ["critical", "high", "medium", "low"]
                                },
                                "confidence": {
                                    "type": "integer",
                                    "minimum": 0,
                                    "maximum": 100,
                                    "description": if en {
                                        "Confidence score 0-100 (80+ means directly proven from code evidence)."
                                    } else {
                                        "置信度 0-100（80 及以上表示由源码证据直接证实）。"
                                    }
                                },
                                "repo": {
                                    "type": "string",
                                    "description": if en {
                                        "Repository name from the review scope."
                                    } else {
                                        "审查范围内的仓库名称。"
                                    }
                                },
                                "path": {
                                    "type": "string",
                                    "description": if en {
                                        "Repository-relative POSIX file path."
                                    } else {
                                        "仓库相对正斜杠路径。"
                                    }
                                },
                                "startLine": { "type": "integer", "minimum": 1 },
                                "endLine": { "type": "integer", "minimum": 1 },
                                "title": { "type": "string" },
                                "evidence": { "type": "string" },
                                "impact": { "type": "string" },
                                "fix": { "type": "string" }
                            },
                            "required": ["severity", "confidence", "path", "title", "evidence", "fix"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["summary", "findings"],
                "additionalProperties": false
            }),
        },
    }
}

/// 解析并校验 `submit_review_result` 或尾块 JSON 为 `StructuredReview`。
pub fn parse_structured_review_json(
    raw_json: &str,
    default_repo: &str,
) -> Result<StructuredReview, String> {
    let val: Value =
        serde_json::from_str(raw_json.trim()).map_err(|e| format!("invalid JSON: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "expected top-level JSON object".to_string())?;
    let summary = obj
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let arr = obj
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing required array field \"findings\"".to_string())?;

    let mut findings = Vec::with_capacity(arr.len().min(MAX_STRUCTURED_FINDINGS));
    for (idx, item) in arr.iter().take(MAX_STRUCTURED_FINDINGS).enumerate() {
        let Some(fobj) = item.as_object() else {
            return Err(format!("findings[{idx}] must be an object"));
        };
        let raw_sev = fobj
            .get("severity")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("findings[{idx}] missing string field \"severity\""))?;
        let severity = Severity::parse_alias(raw_sev)
            .ok_or_else(|| format!("findings[{idx}] unknown severity \"{raw_sev}\""))?;
        let confidence = fobj
            .get("confidence")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_f64().map(|f| f.round().max(0.0) as u64))
            })
            .unwrap_or(80)
            .min(100) as u8;
        let path_raw = fobj
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if path_raw.is_empty() {
            return Err(format!("findings[{idx}] missing non-empty \"path\""));
        }
        let path = normalize_repo_rel_path(path_raw);
        let repo = fobj
            .get("repo")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_repo)
            .to_string();
        let start_line = fobj
            .get("startLine")
            .or_else(|| fobj.get("start_line"))
            .or_else(|| fobj.get("line"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n >= 1);
        let end_line = fobj
            .get("endLine")
            .or_else(|| fobj.get("end_line"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n >= 1)
            .map(|e| start_line.map_or(e, |s| e.max(s)));
        let title = fobj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("findings[{idx}] missing non-empty \"title\""))?;
        let evidence = fobj
            .get("evidence")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let impact = fobj
            .get("impact")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let fix = fobj
            .get("fix")
            .or_else(|| fobj.get("recommendation"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        findings.push(Finding {
            id: format!("F{}", idx + 1),
            severity,
            confidence,
            repo,
            path,
            start_line,
            end_line,
            title: truncate_chars(title, MAX_TITLE_CHARS),
            evidence: truncate_chars(evidence, MAX_EVIDENCE_CHARS),
            impact: truncate_chars(impact, MAX_IMPACT_CHARS),
            fix: truncate_chars(fix, MAX_FIX_CHARS),
        });
    }
    Ok(StructuredReview::from_parts(summary, findings))
}

/// 从 Markdown 末尾提取并剥离 `<!-- collate-findings-v1 ... -->` 注释块。
/// 返回 `(stripped_markdown, Option<Result<StructuredReview, String>>)`。
///
/// 使用 JSON 流式边界定位闭合 `-->`，避免 `evidence`/`fix` 中包含 `-->`（如 Mermaid 箭头或 HTML 注释）时被提前截断。
pub fn extract_trailing_findings_comment(
    markdown: &str,
    default_repo: &str,
) -> (String, Option<Result<StructuredReview, String>>) {
    let lower = markdown.to_ascii_lowercase();
    let Some(start) = lower.rfind(FINDINGS_COMMENT_PREFIX) else {
        return (markdown.to_string(), None);
    };
    let payload_start = start + FINDINGS_COMMENT_PREFIX.len();
    let after_prefix = &markdown[payload_start..];

    // 1. 优先按合法 JSON 对象边界精确定位紧随其后的 `-->`，完全免疫字符串内部的 `-->`。
    let trimmed_ws = after_prefix.len() - after_prefix.trim_start().len();
    let json_slice = &after_prefix[trimmed_ws..];
    let mut stream = serde_json::Deserializer::from_str(json_slice).into_iter::<Value>();
    if let Some(Ok(_)) = stream.next() {
        let json_end_in_slice = stream.byte_offset();
        let trailing = &json_slice[json_end_in_slice..];
        let trailing_ws = trailing.len() - trailing.trim_start().len();
        if trailing[trailing_ws..].starts_with(FINDINGS_COMMENT_SUFFIX) {
            let json_payload = json_slice[..json_end_in_slice].trim();
            let tail_start = payload_start
                + trimmed_ws
                + json_end_in_slice
                + trailing_ws
                + FINDINGS_COMMENT_SUFFIX.len();
            let stripped = strip_comment_span(markdown, start, tail_start);
            let parsed = parse_structured_review_json(json_payload, default_repo);
            return (stripped, Some(parsed));
        }
    }

    // 2. JSON 语法损坏或格式不规范时，回退查找最后一个 `-->`，以便干净剥离并向模型返回明确解析错误。
    let Some(end_rel) = after_prefix.rfind(FINDINGS_COMMENT_SUFFIX) else {
        return (
            markdown.to_string(),
            Some(Err("unterminated collate-findings-v1 comment".to_string())),
        );
    };
    let json_payload = after_prefix[..end_rel].trim();
    let tail_start = payload_start + end_rel + FINDINGS_COMMENT_SUFFIX.len();
    let stripped = strip_comment_span(markdown, start, tail_start);
    let parsed = parse_structured_review_json(json_payload, default_repo);
    (stripped, Some(parsed))
}

fn strip_comment_span(markdown: &str, start: usize, tail_start: usize) -> String {
    let mut stripped = String::with_capacity(markdown.len());
    stripped.push_str(markdown[..start].trim_end());
    let after = markdown[tail_start..].trim();
    if !after.is_empty() {
        if !stripped.is_empty() {
            stripped.push_str("\n\n");
        }
        stripped.push_str(after);
    }
    stripped
}

/// 将 `fast` 档位的结构化审查结果在 Rust 本地渲染为规整 Markdown（用于按需归档到 `reports`）。
pub fn render_structured_markdown(review: &StructuredReview, locale: Locale) -> String {
    let en = locale == Locale::En;
    let mut out = String::new();
    if en {
        out.push_str("# Code Review Report (Fast)\n\n");
    } else {
        out.push_str("# 代码审查报告（快速档）\n\n");
    }
    if !review.summary.is_empty() {
        out.push_str(&review.summary);
        out.push_str("\n\n");
    }
    let c = &review.severity_counts;
    if en {
        out.push_str(&format!(
            "**Severity Summary**: Critical {} · High {} · Medium {} · Low {}\n\n",
            c.critical, c.high, c.medium, c.low
        ));
    } else {
        out.push_str(&format!(
            "**严重度统计**：严重 {} · 高危 {} · 中危 {} · 低危 {}\n\n",
            c.critical, c.high, c.medium, c.low
        ));
    }
    if review.findings.is_empty() {
        if en {
            out.push_str("No actionable defects were identified in the inspected changes.\n");
        } else {
            out.push_str("在已核查的变更范围内未发现需要处理的明确缺陷。\n");
        }
        return out;
    }

    if en {
        out.push_str("## Findings\n\n");
    } else {
        out.push_str("## 发现明细\n\n");
    }
    for f in &review.findings {
        let loc = match (f.start_line, f.end_line) {
            (Some(s), Some(e)) if e > s => format!("[{}:{s}-{e}]({}#L{s}-L{e})", f.path, f.path),
            (Some(s), _) => format!("[{}:{s}]({}#L{s})", f.path, f.path),
            _ => format!("[{}]({})", f.path, f.path),
        };
        let label = f.severity.display_label(locale);
        out.push_str(&format!(
            "### [{}] {} — {} ({}%)\n\n",
            label, f.id, f.title, f.confidence
        ));
        if en {
            out.push_str(&format!("- **Location**: {} ({loc})\n", f.repo));
            if !f.evidence.is_empty() {
                out.push_str(&format!("- **Evidence**: {}\n", f.evidence));
            }
            if !f.impact.is_empty() {
                out.push_str(&format!("- **Impact**: {}\n", f.impact));
            }
            if !f.fix.is_empty() {
                out.push_str(&format!("- **Fix**: {}\n", f.fix));
            }
        } else {
            out.push_str(&format!("- **位置**：{}（{loc}）\n", f.repo));
            if !f.evidence.is_empty() {
                out.push_str(&format!("- **证据**：{}\n", f.evidence));
            }
            if !f.impact.is_empty() {
                out.push_str(&format!("- **影响**：{}\n", f.impact));
            }
            if !f.fix.is_empty() {
                out.push_str(&format!("- **建议修复**：{}\n", f.fix));
            }
        }
        out.push('\n');
    }
    out
}

/// 按严重度阈值、置信度门槛与可选 touched 路径白名单过滤命中门禁的 Findings。
pub fn filter_blocking_findings<'a>(
    findings: &'a [Finding],
    fail_on: FailOnThreshold,
    min_confidence: u8,
    only_paths: Option<&HashSet<String>>,
) -> Vec<&'a Finding> {
    if fail_on == FailOnThreshold::None {
        return Vec::new();
    }
    findings
        .iter()
        .filter(|f| {
            fail_on.matches(f.severity)
                && f.confidence >= min_confidence
                && only_paths.is_none_or(|set| {
                    let norm = normalize_repo_rel_path(&f.path);
                    set.contains(&norm)
                })
        })
        .collect()
}

pub fn normalize_repo_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_legacy_three_tier_and_bilingual_severity_aliases() {
        assert_eq!(Severity::parse_alias("严重"), Some(Severity::Critical));
        assert_eq!(Severity::parse_alias("blocker"), Some(Severity::Critical));
        assert_eq!(Severity::parse_alias("P1"), Some(Severity::High));
        assert_eq!(Severity::parse_alias("警告"), Some(Severity::Medium));
        assert_eq!(Severity::parse_alias("建议修复"), Some(Severity::Medium));
        assert_eq!(Severity::parse_alias("nit"), Some(Severity::Low));
        assert_eq!(Severity::parse_alias("建议"), Some(Severity::Low));
        assert_eq!(Severity::parse_alias("unknown"), None);
    }

    #[test]
    fn fail_on_tighten_never_relaxes() {
        assert_eq!(
            FailOnThreshold::High.tighten(FailOnThreshold::Medium),
            FailOnThreshold::Medium
        );
        assert_eq!(
            FailOnThreshold::High.tighten(FailOnThreshold::None),
            FailOnThreshold::High
        );
        assert_eq!(
            FailOnThreshold::Medium.tighten(FailOnThreshold::Critical),
            FailOnThreshold::Medium
        );
    }

    #[test]
    fn extracts_and_strips_trailing_findings_comment() {
        let md = "# Report\n\nLooks good.\n\n<!-- collate-findings-v1 {\"summary\":\"1 issue\",\"findings\":[{\"severity\":\"高危\",\"confidence\":92,\"path\":\"./src\\\\auth.rs\",\"startLine\":42,\"title\":\"Missing token check\",\"evidence\":\"token unchecked\",\"impact\":\"auth bypass\",\"fix\":\"verify signature\"}]} -->\n";
        let (stripped, parsed) = extract_trailing_findings_comment(md, "api");
        assert_eq!(stripped, "# Report\n\nLooks good.");
        let review = parsed.unwrap().unwrap();
        assert_eq!(review.findings.len(), 1);
        assert_eq!(review.findings[0].severity, Severity::High);
        assert_eq!(review.findings[0].confidence, 92);
        assert_eq!(review.findings[0].path, "src/auth.rs");
        assert_eq!(review.findings[0].repo, "api");
        assert_eq!(review.severity_counts.high, 1);
    }

    #[test]
    fn filter_blocking_enforces_severity_confidence_and_touched_paths() {
        let review = parse_structured_review_json(
            r#"{
              "summary": "mixed",
              "findings": [
                {"severity":"high","confidence":90,"path":"src/a.rs","title":"Real bug","evidence":"e","impact":"i","fix":"f"},
                {"severity":"high","confidence":60,"path":"src/a.rs","title":"Low conf","evidence":"e","impact":"i","fix":"f"},
                {"severity":"critical","confidence":95,"path":"src/untouched.rs","title":"Untouched","evidence":"e","impact":"i","fix":"f"},
                {"severity":"medium","confidence":99,"path":"src/a.rs","title":"Medium","evidence":"e","impact":"i","fix":"f"}
              ]
            }"#,
            "repo",
        )
        .unwrap();
        let touched: HashSet<String> = ["src/a.rs".to_string()].into_iter().collect();
        let blocked = filter_blocking_findings(
            &review.findings,
            FailOnThreshold::High,
            DEFAULT_HOOK_MIN_CONFIDENCE,
            Some(&touched),
        );
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].title, "Real bug");
    }

    #[test]
    fn renders_fast_markdown_locally() {
        let review = parse_structured_review_json(
            r#"{"summary":"Found 1 bug","findings":[{"severity":"critical","confidence":95,"repo":"api","path":"src/lib.rs","startLine":10,"endLine":12,"title":"SQLi","evidence":"string concat","impact":"data leak","fix":"use params"}]}"#,
            "api",
        )
        .unwrap();
        let md = render_structured_markdown(&review, Locale::En);
        assert!(md.contains("SQLi"));
        assert!(md.contains("[src/lib.rs:10-12](src/lib.rs#L10-L12)"));
        assert!(md.contains("Critical 1"));
    }

    #[test]
    fn extract_trailing_findings_comment_handles_arrows_and_html_comments_inside_json() {
        let md = "# Report\n\nMermaid flow reviewed.\n\n<!-- collate-findings-v1 {\"summary\":\"arrow inside json\",\"findings\":[{\"severity\":\"high\",\"confidence\":91,\"path\":\"src/flow.rs\",\"startLine\":12,\"title\":\"Broken transition\",\"evidence\":\"A --> B and <!-- tag --> in string\",\"impact\":\"wrong branch\",\"fix\":\"escape --> safely\"}]} -->\n\n<!-- trailing unrelated note -->";
        let (stripped, parsed) = extract_trailing_findings_comment(md, "repo");
        let review = parsed
            .expect("comment present")
            .expect("must parse cleanly");
        assert_eq!(review.findings.len(), 1);
        assert_eq!(
            review.findings[0].evidence,
            "A --> B and <!-- tag --> in string"
        );
        assert_eq!(review.findings[0].fix, "escape --> safely");
        assert!(stripped.contains("Mermaid flow reviewed."));
        assert!(stripped.contains("<!-- trailing unrelated note -->"));
        assert!(!stripped.contains("collate-findings-v1"));
    }
}
