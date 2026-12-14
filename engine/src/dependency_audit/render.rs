use super::DependencyAuditResult;
use crate::{
    findings::{SeverityCounts, StructuredReview},
    i18n::Locale,
};

pub(super) fn collapse_single_line(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            _ => c,
        })
        .collect();
    let collapsed = single_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut s: String = collapsed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn escape_md_table_cell(raw: &str, max_chars: usize) -> String {
    collapse_single_line(raw, max_chars).replace('|', "\\|")
}

fn format_md_code_cell(raw: &str, max_chars: usize) -> String {
    let escaped = escape_md_table_cell(raw, max_chars).replace('`', "'");
    format!("`{escaped}`")
}

/// Renders an authoritative OSV.dev Dependency Vulnerability Summary Markdown table
/// (used in Fast gate mode when `submit_review_result` renders structured findings).
pub fn render_dependency_vulnerability_table(
    result: &DependencyAuditResult,
    locale: Locale,
) -> String {
    if result.vulnerabilities.is_empty() {
        return String::new();
    }
    let mut rows = String::new();
    for v in &result.vulnerabilities {
        let pkg = format_md_code_cell(&v.package, 120);
        let ver = format_md_code_cell(&v.version, 60);
        let id_cell = format_md_code_cell(&v.primary_id, 60);
        let sev = escape_md_table_cell(&v.severity.to_ascii_uppercase(), 20);
        let diff_flag = match (locale, v.introduced_in_change) {
            (Locale::ZhCn, Some(true)) => "是",
            (Locale::ZhCn, Some(false)) => "否",
            (Locale::ZhCn, None) => "无法比对",
            (Locale::En, Some(true)) => "Yes",
            (Locale::En, Some(false)) => "No",
            (Locale::En, None) => "Unknown",
        };
        let fixed = if !v.fixed_versions.is_empty() {
            v.fixed_versions
                .iter()
                .take(4)
                .map(|fv| format_md_code_cell(fv, 40))
                .collect::<Vec<_>>()
                .join(", ")
        } else if !v.fixed_commits.is_empty() {
            let prefix = match locale {
                Locale::ZhCn => "修复提交：",
                Locale::En => "commit: ",
            };
            let commits = v
                .fixed_commits
                .iter()
                .take(2)
                .map(|c| {
                    let short: String = c.chars().take(12).collect();
                    format_md_code_cell(&short, 20)
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("{prefix}{commits}")
        } else {
            "-".to_string()
        };
        let lockfiles = if v.lockfiles.is_empty() {
            "-".to_string()
        } else {
            v.lockfiles
                .iter()
                .take(3)
                .map(|lf| format_md_code_cell(lf, 120))
                .collect::<Vec<_>>()
                .join(", ")
        };
        rows.push_str(&format!(
            "| {pkg} | {ver} | {id_cell} | {sev} | {diff_flag} | {fixed} | {lockfiles} |\n"
        ));
    }
    match locale {
        Locale::ZhCn => format!(
            "## 依赖漏洞汇总表（OSV.dev 权威清单）\n\n\
             | 包名 | 当前版本 | 漏洞编号 | 公告等级 | 本次变更引入 | 建议修复版本 | 所在锁文件 |\n\
             | :--- | :--- | :--- | :---: | :---: | :--- | :--- |\n\
             {rows}"
        ),
        Locale::En => format!(
            "## Dependency Vulnerability Summary (Authoritative OSV.dev Inventory)\n\n\
             | Package | Version | Advisory ID | Severity | Introduced in Change | Fixed Versions | Lockfiles |\n\
             | :--- | :--- | :--- | :---: | :---: | :--- | :--- |\n\
             {rows}"
        ),
    }
}

/// Generates a clean Markdown report and structured output for the 0-vulnerability fast-path
/// (skips LLM completely: 0 tokens, sub-second completion).
pub fn render_zero_vuln_report(
    result: &DependencyAuditResult,
    locale: Locale,
) -> (String, StructuredReview) {
    let no_lockfiles = result.lockfiles.is_empty();
    let parse_error_count = result
        .lockfiles
        .iter()
        .filter(|lf| lf.parse_error.is_some())
        .count();
    let zero_queried = result.queried_packages == 0;

    let (markdown, summary) = match locale {
        Locale::ZhCn => {
            if no_lockfiles {
                if !result.skipped_lockfiles.is_empty() {
                    let md = format!(
                        "# 依赖安全审查报告\n\n\
                         **结论**：⚠️ 发现 {} 个锁文件但均因体积超限、符号链接或读取受限被跳过，未能完成依赖安全核验（未触发 OSV.dev 远程查询与大模型调用）。\n\n\
                         - **已跳过锁文件**：{}\n",
                        result.skipped_lockfiles.len(),
                        result
                            .skipped_lockfiles
                            .iter()
                            .map(|p| format_md_code_cell(p, 160))
                            .collect::<Vec<_>>()
                            .join("、"),
                    );
                    let sum = format!(
                        "发现 {} 个锁文件但均被跳过，未能完成 OSV.dev 依赖安全核验（未调用模型）。",
                        result.skipped_lockfiles.len()
                    );
                    (md, sum)
                } else {
                    let md = "# 依赖安全审查报告\n\n\
                         **结论**：当前审查范围内未发现受支持的依赖锁文件，未触发远程漏洞查询与大模型调用。\n\n\
                         - **支持识别的锁文件**：`package-lock.json`、`pnpm-lock.yaml`、`yarn.lock`、`Cargo.lock`、`go.sum`、`requirements.txt`、`uv.lock`、`poetry.lock`\n\
                         - **排查建议**：如项目使用上述依赖管理但锁文件在子目录或被排除规则忽略，请检查代码库审查范围与排除规则设置。\n"
                        .to_string();
                    let sum = "当前审查范围内未发现受支持的依赖锁文件（0 漏洞，未调用模型）。"
                        .to_string();
                    (md, sum)
                }
            } else {
                let eco_list = result
                    .ecosystem_counts
                    .iter()
                    .map(|(k, v)| format!("`{k}` ({v})"))
                    .collect::<Vec<_>>()
                    .join("、");
                let mut rows = String::new();
                for lf in &result.lockfiles {
                    let diff_mark = if lf.touched_in_diff { "是" } else { "否" };
                    let note_raw = if let Some(ref err) = lf.parse_error {
                        err.clone()
                    } else {
                        let mut parts = Vec::new();
                        if let Some(ref reason) = lf.previous_unavailable {
                            parts.push(format!("变更前基线不可用：{reason}"));
                        }
                        if !lf.unfollowed_includes.is_empty() {
                            parts.push(format!(
                                "含未展开引用：{}",
                                lf.unfollowed_includes.join("、")
                            ));
                        }
                        if lf.unpinned_count > 0 {
                            parts.push(format!("跳过 {} 条未精确锁定约束", lf.unpinned_count));
                        }
                        if parts.is_empty() {
                            "正常".to_string()
                        } else {
                            format!("正常（{}）", parts.join("；"))
                        }
                    };
                    let note = escape_md_table_cell(&note_raw, 140);
                    rows.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} |\n",
                        format_md_code_cell(&lf.repo_name, 80),
                        format_md_code_cell(&lf.path, 160),
                        format_md_code_cell(&lf.ecosystem, 40),
                        lf.package_count,
                        lf.skipped_private,
                        diff_mark,
                        note
                    ));
                }
                let (verdict, source_cell, vuln_cell, sum) = if zero_queried
                    && parse_error_count > 0
                {
                    (
                        format!(
                            "⚠️ 发现 {} 个锁文件，但其中 **{}** 个解析失败且未提取到可查询的精确公开依赖包（核验包数 **0**），本次依赖安全扫描未完成，请修复锁文件格式后重试（未触发 OSV.dev 远程查询与大模型调用）。",
                            result.lockfiles.len(),
                            parse_error_count,
                        ),
                        "未触发（锁文件解析失败或无可查公开包）",
                        "**未核验（0 个公开包可查）**",
                        format!(
                            "依赖安全扫描未完成：{} 个锁文件中有 {} 个解析失败，0 个公开依赖包得到核验（未调用模型）。",
                            result.lockfiles.len(),
                            parse_error_count,
                        ),
                    )
                } else if zero_queried {
                    let unpinned_clause = if result.skipped_unpinned_packages > 0 {
                        format!(
                            "、跳过未精确锁定约束 {} 条",
                            result.skipped_unpinned_packages
                        )
                    } else {
                        String::new()
                    };
                    (
                        format!(
                            "⚠️ 发现 {} 个锁文件，但未提取到可查询的精确公开依赖包（核验包数 **0**，本地跳过私有/非公开源依赖 {} 个{unpinned_clause}；例如锁文件为空、均为私有/本地依赖，或 `requirements.txt` 未使用 `==` 精确锁定版本），未触发 OSV.dev 远程查询与大模型调用。",
                            result.lockfiles.len(),
                            result.skipped_private_packages,
                        ),
                        "未触发（无可查询的精确公开包）",
                        "**未核验（0 个公开包可查）**",
                        format!(
                            "发现 {} 个锁文件，但未提取到可查询的精确公开依赖包（跳过私有/非公开源 {} 个{unpinned_clause}，未触发 OSV.dev 与模型调用）。",
                            result.lockfiles.len(),
                            result.skipped_private_packages,
                        ),
                    )
                } else if parse_error_count > 0 {
                    (
                        format!(
                            "⚠️ 已通过 OSV.dev 实时漏洞库核验 **{}** 个公开依赖包（0 漏洞），但有 **{}** 个锁文件解析失败未纳入扫描，请查看下方清单与审查局限说明后修复重试（已跳过大模型调用）。",
                            result.queried_packages, parse_error_count,
                        ),
                        "OSV.dev 实时漏洞库（`api.osv.dev`）",
                        "**0**（部分锁文件解析失败）",
                        format!(
                            "已核验 {} 个公开依赖包未检出已知漏洞，但有 {} 个锁文件解析失败未纳入扫描（已跳过大模型调用）。",
                            result.queried_packages, parse_error_count,
                        ),
                    )
                } else {
                    (
                        format!(
                            "✅ 已通过 OSV.dev 实时漏洞库核验，当前扫描的 **{}** 个公开依赖包未检出已知安全漏洞（0 漏洞，已自动跳过大模型调用）。",
                            result.queried_packages,
                        ),
                        "OSV.dev 实时漏洞库（`api.osv.dev`）",
                        "**0**",
                        format!(
                            "已核验 {} 个锁文件中的 {} 个公开依赖包，未检出已知 OSV 漏洞（0 漏洞，已跳过大模型调用）。",
                            result.lockfiles.len(),
                            result.queried_packages,
                        ),
                    )
                };
                let md = format!(
                    "# 依赖安全审查报告\n\n\
                     **结论**：{verdict}\n\n\
                     ## 扫描概览\n\n\
                     | 指标 | 数值 |\n\
                     | :--- | :--- |\n\
                     | 数据源 | {source_cell} |\n\
                     | 扫描锁文件数 | {} |\n\
                     | 涉及生态 | {} |\n\
                     | 核验公开依赖（去重） | {} |\n\
                     | 本地跳过私有依赖 | {} |\n\
                     | 检出已知漏洞 | {vuln_cell} |\n\
                     | 耗时 | {} ms（0 Token） |\n\n\
                     ## 已扫描锁文件清单\n\n\
                     | 仓库 | 锁文件路径 | 生态 | 公开包数 | 跳过私有包 | 本次变更涉及 | 状态 |\n\
                     | :--- | :--- | :--- | ---: | ---: | :---: | :--- |\n\
                     {rows}",
                    result.lockfiles.len(),
                    if eco_list.is_empty() { "-" } else { &eco_list },
                    result.queried_packages,
                    result.skipped_private_packages,
                    result.elapsed_ms,
                );
                (md, sum)
            }
        }
        Locale::En => {
            if no_lockfiles {
                if !result.skipped_lockfiles.is_empty() {
                    let md = format!(
                        "# Dependency Security Review Report\n\n\
                         **Verdict**: ⚠️ Found {} lockfile(s), but all were skipped due to size limits, symlinks, or read restrictions. Dependency verification could not run (skipped OSV.dev lookup and LLM invocation).\n\n\
                         - **Skipped lockfiles**: {}\n",
                        result.skipped_lockfiles.len(),
                        result
                            .skipped_lockfiles
                            .iter()
                            .map(|p| format_md_code_cell(p, 160))
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                    let sum = format!(
                        "Found {} lockfile(s) but all were skipped; OSV.dev verification did not run (LLM skipped).",
                        result.skipped_lockfiles.len()
                    );
                    (md, sum)
                } else {
                    let md = "# Dependency Security Review Report\n\n\
                         **Verdict**: No supported dependency lockfiles were found in the current review scope. Skipped remote advisory lookup and LLM invocation.\n\n\
                         - **Supported lockfiles**: `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `Cargo.lock`, `go.sum`, `requirements.txt`, `uv.lock`, `poetry.lock`\n\
                         - **Tip**: If your project uses one of these package managers, check your codebase scope or exclusion settings.\n"
                        .to_string();
                    let sum = "No supported dependency lockfiles found in scope (0 vulnerabilities, LLM skipped).".to_string();
                    (md, sum)
                }
            } else {
                let eco_list = result
                    .ecosystem_counts
                    .iter()
                    .map(|(k, v)| format!("`{k}` ({v})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut rows = String::new();
                for lf in &result.lockfiles {
                    let diff_mark = if lf.touched_in_diff { "Yes" } else { "No" };
                    let note_raw = if let Some(ref err) = lf.parse_error {
                        err.clone()
                    } else {
                        let mut parts = Vec::new();
                        if let Some(ref reason) = lf.previous_unavailable {
                            parts.push(format!("diff baseline unavailable: {reason}"));
                        }
                        if !lf.unfollowed_includes.is_empty() {
                            parts.push(format!(
                                "unfollowed includes: {}",
                                lf.unfollowed_includes.join(", ")
                            ));
                        }
                        if lf.unpinned_count > 0 {
                            parts.push(format!("{} unpinned skipped", lf.unpinned_count));
                        }
                        if parts.is_empty() {
                            "OK".to_string()
                        } else {
                            format!("OK ({})", parts.join("; "))
                        }
                    };
                    let note = escape_md_table_cell(&note_raw, 140);
                    rows.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} |\n",
                        format_md_code_cell(&lf.repo_name, 80),
                        format_md_code_cell(&lf.path, 160),
                        format_md_code_cell(&lf.ecosystem, 40),
                        lf.package_count,
                        lf.skipped_private,
                        diff_mark,
                        note
                    ));
                }
                let (verdict, source_cell, vuln_cell, sum) = if zero_queried
                    && parse_error_count > 0
                {
                    (
                        format!(
                            "⚠️ Found {} lockfile(s), but **{}** failed to parse and **0** pinned public packages could be queried. Dependency security audit is incomplete — fix lockfile syntax and re-run (skipped OSV.dev lookup and LLM invocation).",
                            result.lockfiles.len(),
                            parse_error_count,
                        ),
                        "Not queried (lockfile parse error or no public packages)",
                        "**Not checked (0 public packages)**",
                        format!(
                            "Dependency security audit incomplete: {} of {} lockfile(s) failed to parse and 0 public packages were checked (LLM skipped).",
                            parse_error_count,
                            result.lockfiles.len(),
                        ),
                    )
                } else if zero_queried {
                    let unpinned_clause = if result.skipped_unpinned_packages > 0 {
                        format!(
                            ", {} unpinned specifier(s) skipped",
                            result.skipped_unpinned_packages
                        )
                    } else {
                        String::new()
                    };
                    (
                        format!(
                            "⚠️ Found {} lockfile(s), but **0** pinned public packages were extracted ({} private/non-public skipped locally{unpinned_clause} — e.g. empty lockfiles, private/local-only dependencies, or unpinned `requirements.txt` specifiers). Skipped OSV.dev lookup and LLM invocation.",
                            result.lockfiles.len(),
                            result.skipped_private_packages,
                        ),
                        "Not queried (no pinned public packages)",
                        "**Not checked (0 public packages)**",
                        format!(
                            "Found {} lockfile(s) but 0 pinned public packages could be queried ({} private/non-public skipped{unpinned_clause}; OSV.dev and LLM skipped).",
                            result.lockfiles.len(),
                            result.skipped_private_packages,
                        ),
                    )
                } else if parse_error_count > 0 {
                    (
                        format!(
                            "⚠️ Checked **{}** unique public packages against OSV.dev (0 known vulnerabilities found), but **{}** lockfile(s) failed to parse and were not scanned — review the table and limitations below before retrying (LLM skipped).",
                            result.queried_packages, parse_error_count,
                        ),
                        "OSV.dev live database (`api.osv.dev`)",
                        "**0** (incomplete: lockfile parse errors)",
                        format!(
                            "Checked {} public packages via OSV.dev with 0 known vulnerabilities, but {} lockfile(s) failed to parse (LLM skipped).",
                            result.queried_packages, parse_error_count,
                        ),
                    )
                } else {
                    (
                        format!(
                            "✅ Checked **{}** unique public packages against live OSV.dev advisories — **0 known vulnerabilities found** (LLM call skipped automatically).",
                            result.queried_packages,
                        ),
                        "OSV.dev live database (`api.osv.dev`)",
                        "**0**",
                        format!(
                            "Checked {} unique public packages across {} lockfile(s) via OSV.dev; 0 known vulnerabilities found (LLM skipped).",
                            result.queried_packages,
                            result.lockfiles.len(),
                        ),
                    )
                };
                let md = format!(
                    "# Dependency Security Review Report\n\n\
                     **Verdict**: {verdict}\n\n\
                     ## Scan Summary\n\n\
                     | Metric | Value |\n\
                     | :--- | :--- |\n\
                     | Advisory Source | {source_cell} |\n\
                     | Lockfiles Scanned | {} |\n\
                     | Ecosystems | {} |\n\
                     | Unique Public Packages Checked | {} |\n\
                     | Private Packages Skipped Locally | {} |\n\
                     | Known Vulnerabilities Found | {vuln_cell} |\n\
                     | Elapsed | {} ms (0 tokens) |\n\n\
                     ## Scanned Lockfiles\n\n\
                     | Repository | Lockfile Path | Ecosystem | Public Packages | Skipped Private | Touched in Diff | Status |\n\
                     | :--- | :--- | :--- | ---: | ---: | :---: | :--- |\n\
                     {rows}",
                    result.lockfiles.len(),
                    if eco_list.is_empty() { "-" } else { &eco_list },
                    result.queried_packages,
                    result.skipped_private_packages,
                    result.elapsed_ms,
                );
                (md, sum)
            }
        }
    };

    let structured = StructuredReview {
        summary,
        findings: Vec::new(),
        severity_counts: SeverityCounts::default(),
        structured_parse_failed: false,
    };
    (markdown, structured)
}
