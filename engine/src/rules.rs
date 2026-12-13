use crate::i18n::Locale;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// 内置默认提交规则（中文版），与 `shared/rules.ts`、`core/src/service/persistence.rs` 逐字一致。
pub const DEFAULT_MESSAGE_RULE_PROMPT: &str = r#"根据已暂存的变更生成一条 Git 提交信息，严格遵循以下规则：

1. 标题行使用 Conventional Commits 格式：type(scope): 摘要
   - type 限定为：feat, fix, docs, style, refactor, perf, test, build, ci, chore, revert
   - scope 用小写英文表示本次变更最核心的模块（如 auth、api、ui），无法确定时省略
   - 摘要使用中文，以动词开头，不超过 50 字，结尾不加句号
2. 标题后空一行，正文使用要点列表（变更极简单时可省略正文，只保留标题）：
   - 每条明细必须以连字符加空格 "- " 开头，禁止使用数字编号、星号或无前缀段落
   - 按逻辑变更组织，说明改了什么与为什么改，不要机械按文件名逐条罗列
   - 保留关键细节（具体行为变化、参数或阈值调整等），建议 2~6 条
3. footer 仅在必要时输出：不兼容变更标注 BREAKING CHANGE，关联议题用 Closes #编号
4. 语言与格式：
   - 优先使用中文书写，代码标识符、路径、配置项保持原样裸写
   - 只描述 diff 中真实存在的变更，不推测、不夸大，不编造未执行的测试或验证结果
   - 直接输出纯文本提交信息，不要解释，不要使用任何 Markdown 标记（禁止代码围栏、反引号、加粗等）

输出示例（仅供格式参考，内容必须基于实际 diff）：

fix(auth): 修复令牌过期后会话未刷新的问题

- 刷新失败时清除本地缓存并引导重新登录，而非静默重试
- 修复 auth.ts 中 refreshToken 过期判断的边界错误
- 将令牌提前量从 30 秒提高到 60 秒，避免时钟偏移导致的误判"#;

/// 内置默认提交规则（英文版）。
pub const DEFAULT_MESSAGE_RULE_PROMPT_EN: &str = r#"Generate a Git commit message from the staged changes, strictly following these rules:

1. Subject line using Conventional Commits format: type(scope): summary
   - Allowed types: feat, fix, docs, style, refactor, perf, test, build, ci, chore, revert
   - Use a lowercase English module name for scope (e.g., auth, api, ui); omit if unclear
   - Write the summary in English using imperative mood, within 72 characters, with no trailing period
2. Leave a blank line after the subject, then use a bulleted body (omit the body for trivial changes):
   - Every item must start with a hyphen and space "- "; do not use numbered lists, asterisks, or unprefixed paragraphs
   - Group by logical change, explaining what changed and why rather than listing files mechanically
   - Preserve key details (behavior changes, parameter or threshold adjustments, etc.), ideally 2-6 bullets
3. Include footers only when needed: note breaking changes with BREAKING CHANGE and linked issues with Closes #<id>
4. Language and formatting:
   - Write in English and keep code identifiers, file paths, and config keys verbatim without backticks
   - Describe only changes actually present in the diff; do not speculate, exaggerate, or fabricate test or verification results
   - Output plain commit message text directly with no explanations and no Markdown formatting (no code fences, backticks, or bold text)

Output example (for format reference only; content must be based on the actual diff):

fix(auth): prevent stale session after access token expiration

- Clear local auth cache and prompt re-login on refresh failure instead of retrying silently
- Fix boundary check for refreshToken expiry in auth.ts
- Increase token refresh leeway from 30s to 60s to avoid clock-skew false positives"#;

pub const LEGACY_DEFAULT_REVIEW_TEMPLATE_ZH: &str = "解释暂存改动的实际意图，并找出有证据支撑的缺陷。重点检查权限边界、数据隔离、输入校验、错误处理、资源生命周期、并发、协议兼容、事务与测试缺口。输出完整 Markdown，按需要在前部放 Mermaid 意图流程图。每项问题包含严重度、仓库、路径、快照行号、证据、触发条件、影响和建议。不确定项明确标注。没有验证事实时不能宣称已测试。";

pub const LEGACY_DEFAULT_REVIEW_TEMPLATE_EN: &str = "Explain the actual intent of the staged changes and identify evidence-backed defects. Focus on permission boundaries, data isolation, input validation, error handling, resource lifecycles, concurrency, protocol compatibility, transactions, and testing gaps. Output complete Markdown, placing a Mermaid intent diagram near the top when helpful. Each finding must include severity, repository, file path, line number, evidence, trigger condition, impact, and recommendation. Explicitly flag uncertainties. Never claim tests were run when no verified facts are provided.";

pub const DEFAULT_REVIEW_TEMPLATE_ZH: &str = r#"先用一句话概括本次审查目标的真实业务意图（全仓库审查则概括核心系统职责），再基于冻结源码/Diff 证据找出真实缺陷与回归风险。

### 1. 审查范围纪律
- 暂存与历史提交审查**只报本次变更引入或暴露的新问题**，不拿未触及的既有代码凑数；全仓库审查则直接排查既有高危缺陷，但必须证明真实可达的失败路径。
- 对**严重/高危（Critical）**发现必须核实完整证据链（确认触发条件真实存在且声称影响成立），核实不通过的降级或剔除。

### 2. Mermaid 逻辑流程图（默认附在报告前部）
- **画逻辑，不画代码调用链**：节点必须使用**业务/行为语言**表达状态、判断条件、核心动作与异常分支，**禁止**直接把文件名、函数名串成“代码 A → 代码 B”的调用图。
- **按模式选图**：
  - 暂存 / 历史提交审查：画 1 张变更后的**核心业务逻辑 / 决策流转图**，只覆盖本次改动涉及的主路径与失败分支（可在节点标注“新增/变更”）。
  - 全仓库审查：画 1 张**核心模块职责与数据流向图**，标出关键信任边界或高风险模块。
- **渲染规范**：包裹在 ```mermaid 代码块中；只用矩形、圆角矩形、菱形等基础形状；含括号、斜杠、冒号、引号或换行的节点标签统一用双引号包裹（如 `A["标题（说明）"]`，内部改用单引号），`subgraph` 必须使用 `subgraph sg1["标题"]` 写法；边标签保持单行纯文本（`<br/>` 仅用于节点内）；**不要写死 `style`/`fill`/`color` 内联配色**，以自动适配应用深浅主题。

### 3. 重点核查维度
- 逻辑正确性、空值/越界/off-by-one 边界条件、状态机转换与异常分支。
- 权限边界、数据隔离、不可信输入校验、路径穿越与敏感信息泄露。
- 协议/API/持久化数据向后兼容性与事务一致性。
- **资源与生命周期配对**：遇到锁、定时器、事件监听、句柄、中止信号或防重入标志时，核查正常返回、异常抛出、异步回调三条退出路径是否成对释放。
- 关键行为缺失的测试覆盖缺口。

### 4. 降噪规则（宁少勿误报）
- 只报有源码/Diff 控制流证据支撑的问题；禁止使用“可能/或许/建议检查一下”等无证据猜测，禁止纯描述性或夸奖性废话。
- 区分**确定性**与**触发频率**：无法证明可达路径的“潜在问题”一律不报；路径可证明且后果严重（安全/数据损坏/挂死）的低频问题照常上报并注明“触发罕见、后果严重”。
- 跳过纯文档、锁文件等非代码文件（用户明确指定审查的除外）；默认编译型/静态类型代码可正常构建、大段删除为有意为之、UI 样式与间距已确认，无确凿正确性证据时不报此类问题。
- 严禁声称运行过测试或构建（`verifiedFacts` 为空）；不确定项必须明确标注。

### 5. 输出格式（Markdown）
- **报告开头**：简短声明本次实际审查范围与一句话意图 + Mermaid 逻辑流程图。
- **无实质问题时**：直接给出 **PASSED** 结论 + 3–5 条变更/模块总结，不硬凑问题。
- **发现问题时**：按严重度分三级（**严重 / 必须修复**、**警告 / 建议修复**、**建议 / 可选优化**）输出，相似问题折叠去重；每条必须包含：
  - 一行标题 + 可点击位置链接（`[路径](路径#L起始-L结束)`，多仓库带仓库名前缀，统一使用变更后/当前行号）
  - **证据与触发条件**：结合源码说明问题输入或状态如何进入
  - **影响**：具体会造成什么故障或回归
  - **修复建议**：简单问题可直接给关键代码片段，复杂问题给清晰修改方向
- **结尾**：3–5 条精炼的变更总结（或全仓核心风险摘要）。"#;

pub const DEFAULT_REVIEW_TEMPLATE_EN: &str = r#"Start with a one-sentence summary of the actual business intent behind the review target (or core system responsibilities for a full codebase review), then identify concrete, evidence-backed defects and regression risks from the frozen source/diffs.

### 1. Scope Discipline
- For staged and historical commit reviews, report **only issues newly introduced or exposed by the changes**, ignoring untouched pre-existing code. For full codebase reviews, inspect existing high-risk defects, but only when a concrete reachable failure path can be proven.
- Verify the full evidence chain for every **Critical** finding (confirming both the trigger condition and claimed impact) before including it; downgrade or drop unverified claims.

### 2. Mermaid Logical Flowchart (Placed Near the Top)
- **Model logic, not a code call graph**: Nodes must describe **business/behavioral states, decisions, actions, and error branches** in plain language—**never** chain filenames or function names into a "code A -> code B" call diagram.
- **Diagram by mode**:
  - Staged / commit reviews: 1 **post-change core business logic / decision flow** covering only the primary and failure paths affected by this change (tag key new/changed nodes if helpful).
  - Codebase reviews: 1 **core module responsibility & data-flow diagram** highlighting trust boundaries or high-risk modules.
- **Rendering rules**: Wrap in a ```mermaid fence; use basic shapes only (rectangles, rounded boxes, diamonds); quote node labels containing parentheses, slashes, colons, quotes, or line breaks (e.g. `A["Title (note)"]`, using single quotes inside), and always declare subgraphs as `subgraph sg1["Title"]`; keep edge labels single-line plain text (`<br/>` inside nodes only); **never hardcode inline `style`/`fill`/`color`** so light/dark themes adapt cleanly.

### 3. Focus Areas
- Logic correctness, null/bounds/off-by-one edge cases, state machine transitions, and error paths.
- Permission boundaries, data isolation, untrusted input validation, path traversal, and secret exposure.
- Backward compatibility for APIs, protocols, and persisted data, plus transaction atomicity.
- **Lifecycle pairing audit**: Whenever locks, timers, event listeners, handles, abort signals, or re-entrancy guards are acquired/started, verify paired release across normal returns, thrown exceptions, and async callbacks.
- Missing test coverage for critical new or altered behavior.

### 4. Noise-Reduction Rules (Prefer Fewer Findings Over False Positives)
- Report only findings proven by control flow in the read source/diffs. Avoid speculative phrases ("might", "possibly", "consider checking") and filler praise.
- Separate **certainty** from **frequency**: drop unproven "potential" issues; keep low-frequency paths if the failure path is provable and the impact is severe (security/data corruption/hangs), explicitly noting "rare trigger, high impact".
- Skip non-code files (docs, lockfiles, etc.) unless explicitly targeted. Assume compiled/statically typed code builds, large deletions are intentional, and UI styling/spacing is approved unless a concrete correctness bug exists.
- Never claim tests or builds were executed (`verifiedFacts` is empty); explicitly label uncertainties.

### 5. Output Format (Markdown)
- **Header**: Brief statement of actual review scope and one-sentence intent + Mermaid logical flowchart.
- **No material issues**: Output **PASSED** + 3–5 bullet summary of changes/modules without padding.
- **With findings**: Group into three tiers (**Critical / Must Fix**, **Warnings / Should Fix**, **Suggestions / Consider**), folding duplicates. Each item must include:
  - One-line title + clickable location link (`[path](path#Lstart-Lend)`, repo-prefixed for multi-repo reviews, using post-change/current line numbers)
  - **Evidence & Trigger**: Concrete code evidence showing how the faulty input or state enters
  - **Impact**: Specific failure or regression caused
  - **Fix**: Short code snippet for straightforward fixes, or clear direction for complex ones
- **Closing**: 3–5 concise bullets summarizing the changes (or top codebase risks)."#;

pub fn default_message_rule_prompt(locale: Locale) -> &'static str {
    match locale {
        Locale::En => DEFAULT_MESSAGE_RULE_PROMPT_EN,
        Locale::ZhCn => DEFAULT_MESSAGE_RULE_PROMPT,
    }
}

pub fn is_builtin_default_message_rule(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    trimmed == DEFAULT_MESSAGE_RULE_PROMPT.trim()
        || trimmed == DEFAULT_MESSAGE_RULE_PROMPT_EN.trim()
}

pub fn default_review_template(locale: Locale) -> &'static str {
    match locale {
        Locale::En => DEFAULT_REVIEW_TEMPLATE_EN,
        Locale::ZhCn => DEFAULT_REVIEW_TEMPLATE_ZH,
    }
}

pub fn is_builtin_default_review_template(template: &str) -> bool {
    let trimmed = template.trim();
    trimmed == DEFAULT_REVIEW_TEMPLATE_ZH.trim()
        || trimmed == DEFAULT_REVIEW_TEMPLATE_EN.trim()
        || trimmed == LEGACY_DEFAULT_REVIEW_TEMPLATE_ZH.trim()
        || trimmed == LEGACY_DEFAULT_REVIEW_TEMPLATE_EN.trim()
}

fn code_fence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)^```[^\n]*\n(.*?)\n?```\s*$").expect("valid regex"))
}

fn trailing_fence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\r?\n`{1,3}\s*$").expect("valid regex"))
}

/// 剥离模型偶发包裹在首尾的 Markdown 代码围栏（```...```）。
pub fn clean_code_fence(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(caps) = code_fence_re().captures(trimmed)
        && let Some(inner) = caps.get(1)
    {
        return inner.as_str().trim().to_string();
    }
    trimmed.to_string()
}

/// 流式输出过程中的轻量围栏剥离：避免首行 ```lang 闪烁进提交输入框。
pub fn clean_streaming_code_fence(raw: &str) -> String {
    let leading = raw.trim_start();
    if leading.is_empty() || leading == "`" || leading == "``" {
        return String::new();
    }
    if leading.starts_with("```") {
        let Some(first_nl) = leading.find('\n') else {
            return String::new();
        };
        let body = &leading[first_nl + 1..];
        let cleaned = trailing_fence_re().replace(body, "");
        return cleaned.trim_start().to_string();
    }
    leading.to_string()
}

/// 从 Rule.content 中提取提交规则正文（内置默认规则自动跟随目标语言，自定义规则原样保留）。
pub fn extract_message_rule_prompt(content: &Value, locale: Option<Locale>) -> String {
    let raw = content.get("prompt").and_then(Value::as_str);
    match raw {
        None => locale
            .map(default_message_rule_prompt)
            .unwrap_or(DEFAULT_MESSAGE_RULE_PROMPT)
            .to_string(),
        Some(text) => {
            if let Some(loc) = locale
                && is_builtin_default_message_rule(text)
            {
                return default_message_rule_prompt(loc).to_string();
            }
            text.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cleans_fences_and_streaming_partial_fences() {
        assert_eq!(
            clean_code_fence("```text\nfeat(ui): add button\n```"),
            "feat(ui): add button"
        );
        assert_eq!(clean_code_fence("fix: plain"), "fix: plain");

        assert_eq!(clean_streaming_code_fence("`"), "");
        assert_eq!(clean_streaming_code_fence("``"), "");
        assert_eq!(clean_streaming_code_fence("```text"), "");
        assert_eq!(
            clean_streaming_code_fence("```text\nfeat(api): stream"),
            "feat(api): stream"
        );
        assert_eq!(
            clean_streaming_code_fence("```text\nfeat(api): stream\n``"),
            "feat(api): stream"
        );
    }

    #[test]
    fn extracts_builtin_and_custom_message_rules() {
        let builtin = json!({ "prompt": DEFAULT_MESSAGE_RULE_PROMPT });
        assert_eq!(
            extract_message_rule_prompt(&builtin, Some(Locale::En)),
            DEFAULT_MESSAGE_RULE_PROMPT_EN
        );
        let custom = json!({ "prompt": "custom rule" });
        assert_eq!(
            extract_message_rule_prompt(&custom, Some(Locale::En)),
            "custom rule"
        );
        assert!(is_builtin_default_review_template(
            LEGACY_DEFAULT_REVIEW_TEMPLATE_ZH
        ));
        assert!(is_builtin_default_review_template(
            DEFAULT_REVIEW_TEMPLATE_EN
        ));
    }
}
