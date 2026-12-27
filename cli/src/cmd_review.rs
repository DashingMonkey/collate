use crate::{
    cmd_trust::is_repo_trusted,
    format::{
        OutputFormat, ReviewVerdict, compute_verdict, render_empty_sarif,
        render_review_output_with_workspace, select_blocking,
    },
    hook_state::{
        SharedPassEntry, build_file_hash_map, compute_content_hash_from_file_hashes,
        compute_exclusions_hash, compute_paths_hash, filter_file_hashes_by_provided,
        record_shared_pass, scan_worktree_baseline,
    },
    runtime::{CliRuntime, canonicalize_safe_target_dir, prepare_review_specs, resolve_target_dir},
};
use clap::Args;
use collate_core::error::AppError;
use collate_engine::{
    config::{
        CliConfigOverrides, ReviewDepth, load_repo_config, load_user_config,
        resolve_effective_config,
    },
    executor::{HeadlessReviewRequest, ReportSavePolicy},
    findings::{FailOnThreshold, normalize_repo_rel_path},
    i18n::current_locale,
};
use serde_json::json;
use std::{path::PathBuf, time::Duration};

#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// Workspace folder or Git repository path (defaults to current working directory)
    pub path: Option<PathBuf>,

    /// Review scope: uncommitted | staged | commit | codebase
    #[arg(long, default_value = "uncommitted")]
    pub scope: String,

    /// Commit OID or ref (used when --scope commit; defaults to HEAD)
    #[arg(long)]
    pub rev: Option<String>,

    /// Base ref for three-dot merge-base range review (overrides --scope)
    #[arg(long)]
    pub base: Option<String>,

    /// Include working tree edits on top of --base range
    #[arg(long)]
    pub include_working: bool,

    /// Include untracked files in uncommitted/working-tree scope (default: true)
    #[arg(long, conflicts_with = "no_untracked")]
    pub include_untracked: bool,

    /// Exclude untracked files in uncommitted/working-tree scope
    #[arg(long)]
    pub no_untracked: bool,

    /// Restrict review scope to specific workspace/repository-relative paths or prefixes
    #[arg(long = "files", num_args = 1..)]
    pub files: Vec<String>,

    /// Review depth mode: fast | deep
    #[arg(long)]
    pub mode: Option<String>,

    /// Exit code 1 when findings at or above this severity exist: critical|high|medium|low|none
    #[arg(long)]
    pub fail_on: Option<String>,

    /// Minimum confidence (0-100) for a finding to trigger --fail-on
    #[arg(long)]
    pub min_confidence: Option<u8>,

    /// Profile ID or name
    #[arg(long)]
    pub profile: Option<String>,

    /// Model override
    #[arg(long)]
    pub model: Option<String>,

    /// Installed skill ID
    #[arg(long)]
    pub skill: Option<String>,

    /// Review intent / context note
    #[arg(long, default_value = "")]
    pub intent: String,

    /// Wall-clock timeout in seconds
    #[arg(long)]
    pub timeout: Option<u64>,

    /// Do not archive report to local SQLite
    #[arg(long)]
    pub no_save: bool,

    /// Output format: text | prompt-only | json | markdown | sarif
    #[arg(long, default_value = "text")]
    pub format: String,
}

pub async fn run_review(args: ReviewArgs) -> i32 {
    let Some(format) = OutputFormat::parse(&args.format) else {
        eprintln!(
            "collate review: invalid --format \"{}\" (expected: text, prompt-only, json, markdown, sarif)",
            args.format
        );
        return 2;
    };
    let parsed_mode = match args.mode.as_deref() {
        Some(raw) => match ReviewDepth::parse(raw) {
            Some(m) => Some(m),
            None => {
                eprintln!("collate review: invalid --mode \"{raw}\" (expected: fast, deep)");
                return 2;
            }
        },
        None => None,
    };
    let parsed_fail_on = match args.fail_on.as_deref() {
        Some(raw) => match FailOnThreshold::parse(raw) {
            Some(f) => Some(f),
            None => {
                eprintln!(
                    "collate review: invalid --fail-on \"{raw}\" (expected: critical, high, medium, low, none)"
                );
                return 2;
            }
        },
        None => None,
    };
    let scope = args.scope.trim().to_ascii_lowercase();
    if args.base.is_none()
        && !matches!(
            scope.as_str(),
            "uncommitted" | "working-tree" | "staged" | "commit" | "codebase"
        )
    {
        eprintln!(
            "collate review: invalid --scope \"{}\" (expected: uncommitted, staged, commit, codebase)",
            args.scope
        );
        return 2;
    }

    let runtime = match CliRuntime::open() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("collate review: {}", e.message);
            return classify_exit_code(&e);
        }
    };
    let target_dir = resolve_target_dir(args.path.as_deref());
    let canonical_target = match canonicalize_safe_target_dir(&target_dir) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("collate review: {msg}");
            return 2;
        }
    };
    let resolved = match runtime.resolve_workspace_for_path(&canonical_target).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("collate review: {}", e.message);
            return classify_exit_code(&e);
        }
    };

    let target_repos = resolved.target_repositories();
    let trusted = if target_repos.is_empty() {
        false
    } else {
        let mut all_trusted = true;
        for r in &target_repos {
            if !is_repo_trusted(&runtime, &r.common_dir_identity).await {
                all_trusted = false;
                break;
            }
        }
        all_trusted
    };
    let user_cfg = load_user_config();
    let repo_cfg = load_repo_config(resolved.config_dir());
    let eff = resolve_effective_config(
        false,
        trusted,
        &CliConfigOverrides {
            profile: args.profile.clone(),
            model: args.model.clone(),
            skill: args.skill.clone(),
            mode: parsed_mode,
            fail_on: parsed_fail_on,
            min_confidence: args.min_confidence,
            timeout_seconds: args.timeout,
            ..CliConfigOverrides::default()
        },
        &user_cfg,
        &repo_cfg,
    );

    let include_untracked = !args.no_untracked;
    let only_paths: Vec<String> = args
        .files
        .iter()
        .map(|f| normalize_repo_rel_path(f))
        .filter(|f| !f.is_empty())
        .collect();

    let prepared = match prepare_review_specs(
        &runtime,
        &resolved,
        &scope,
        args.base.as_deref(),
        args.rev.as_deref(),
        args.include_working,
        include_untracked,
        &only_paths,
        &eff.extra_exclusions,
    ) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("collate review: {msg}");
            return 2;
        }
    };
    let scope_label = prepared.scope_label;
    let workspace_summary = resolved.to_summary_json();

    // 在启动审查前采样单仓未提交工作区基线与 HEAD，避免审查耗时期间的并发编辑被错误写入共享 PASS 缓存。
    let pre_pass_basis = if scope_label == "uncommitted"
        && let (Some(repo_root), Some(common_ident)) = (
            resolved.focused_repo_root.as_deref(),
            resolved.focused_common_dir_identity.as_deref(),
        )
        && let Ok(git) = runtime.locate_git()
        && let Ok(baseline) = scan_worktree_baseline(repo_root, &git, include_untracked)
    {
        let head = git.head(repo_root);
        let effective_only_paths: Vec<String> = prepared
            .repositories
            .first()
            .and_then(|spec| spec.get("onlyPaths"))
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(|s| s.trim_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let paths_for_hash: Vec<String> = if effective_only_paths.is_empty() {
            baseline.keys().cloned().collect()
        } else {
            let mut matched: Vec<String> = baseline
                .keys()
                .filter(|k| {
                    effective_only_paths.iter().any(|f| {
                        k.as_str() == f.as_str()
                            || (k.starts_with(f.as_str())
                                && k.as_bytes().get(f.len()) == Some(&b'/'))
                    })
                })
                .cloned()
                .collect();
            if matched.is_empty() {
                matched = effective_only_paths.clone();
            }
            matched
        };
        let file_hashes = build_file_hash_map(&paths_for_hash, &baseline);
        Some((
            common_ident.to_string(),
            head.unwrap_or_else(|| "UNBORN".to_string()),
            file_hashes,
        ))
    } else {
        None
    };

    let context_repo_ids = if target_repos.is_empty() {
        None
    } else {
        Some(target_repos.iter().map(|r| r.id.clone()).collect())
    };

    let outcome = match runtime
        .executor
        .run_review_headless(HeadlessReviewRequest {
            workspace_id: resolved.workspace_id.clone(),
            repositories: prepared.repositories,
            intent: args.intent.clone(),
            profile_selector: eff.profile.clone(),
            model_override: eff.model.clone(),
            skill_id: eff.skill.clone(),
            depth: eff.mode,
            trigger: "cli".to_string(),
            save_policy: if args.no_save {
                ReportSavePolicy::Never
            } else {
                ReportSavePolicy::Always
            },
            extra_exclusions: eff.extra_exclusions.clone(),
            timeout: eff.timeout_seconds.map(Duration::from_secs),
            persist_progress: false,
            existing_review_id: None,
            cancel: None,
            skip_empty_repos: prepared.skip_empty_repos,
            context_repo_ids,
            on_progress: None,
        })
        .await
    {
        Ok(out) => out,
        Err(e)
            if matches!(
                e.code.as_str(),
                "EMPTY_WORKING_TREE" | "EMPTY_INDEX" | "EMPTY_RANGE" | "EMPTY_COMMIT"
            ) =>
        {
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        json!({
                            "workspace": workspace_summary,
                            "scope": scope_label,
                            "verdict": "pass",
                            "passed": true,
                            "structuredParseFailed": false,
                            "empty": true,
                            "summary": e.message,
                            "findings": [],
                            "blockingFindings": [],
                        })
                    );
                }
                OutputFormat::Sarif => {
                    println!("{}", render_empty_sarif());
                }
                OutputFormat::PromptOnly => {
                    println!("Collate review: no changes to review.");
                }
                _ => {
                    println!("Collate Review [PASS]: {}", e.message);
                }
            }
            return 0;
        }
        Err(e) => {
            eprintln!("collate review failed [{}]: {}", e.code, e.message);
            return classify_exit_code(&e);
        }
    };

    let blocking = select_blocking(&outcome, eff.fail_on, eff.min_confidence, None);
    let verdict = compute_verdict(&outcome, &blocking);
    let rendered = render_review_output_with_workspace(
        format,
        &scope_label,
        &outcome,
        &blocking,
        current_locale(),
        Some(&workspace_summary),
    );
    println!("{rendered}");

    if verdict == ReviewVerdict::Inconclusive {
        eprintln!(
            "collate review: warning: structured findings could not be parsed from model output."
        );
    }

    // 仅当结构化解析成功、无拦截缺陷（且未在 --fail-on none 下忽略已检出缺陷）时，
    // 仅将本次实际覆盖（coverage.provided）的冻结文件哈希写入共享 PASS 缓存，供后续 Agent Stop Hook 免重复调用大模型。
    let should_cache_pass = verdict == ReviewVerdict::Pass
        && !(eff.fail_on == FailOnThreshold::None && !outcome.structured.findings.is_empty());
    if should_cache_pass && let Some((common_ident, head_oid, raw_file_hashes)) = pre_pass_basis {
        let covered_hashes =
            filter_file_hashes_by_provided(&raw_file_hashes, &outcome.provided_paths);
        if !covered_hashes.is_empty() {
            let covered_paths: Vec<String> = covered_hashes.keys().cloned().collect();
            let content_hash = compute_content_hash_from_file_hashes(&head_oid, &covered_hashes);
            let paths_subset_hash = compute_paths_hash(&covered_paths);
            let _ = record_shared_pass(
                &runtime.data_root,
                &common_ident,
                SharedPassEntry {
                    content_hash,
                    head_oid,
                    file_hashes: covered_hashes,
                    depth: eff.mode,
                    fail_on: eff.fail_on,
                    min_confidence: eff.min_confidence,
                    profile: outcome.profile_id.clone(),
                    model: outcome.model.clone(),
                    skill: eff.skill.clone().unwrap_or_default(),
                    exclusions_hash: compute_exclusions_hash(&outcome.effective_exclusions),
                    review_rule_version_id: outcome
                        .review_rule_version_id
                        .clone()
                        .unwrap_or_default(),
                    paths_subset_hash,
                    created_at: chrono::Utc::now().to_rfc3339(),
                },
            );
        }
    }

    match verdict {
        ReviewVerdict::Inconclusive if eff.fail_on != FailOnThreshold::None => 3,
        ReviewVerdict::Fail => 1,
        _ => 0,
    }
}

pub fn classify_exit_code(err: &AppError) -> i32 {
    match err.code.as_str() {
        "INVALID_ARGUMENT"
        | "NOT_A_REPOSITORY"
        | "FORBIDDEN_PATH"
        | "INDEX_CONFLICT"
        | "CONTENT_LIMIT"
        | "GIT_NOT_FOUND"
        | "GIT_VERSION_TOO_OLD"
        | "UNSUPPORTED_CAPABILITY" => 2,
        _ => 3,
    }
}
