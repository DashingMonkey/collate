use crate::{
    cmd_trust::is_repo_trusted,
    format::{OutputFormat, render_empty_sarif, render_review_output, select_blocking},
    hook_state::{
        SharedPassEntry, build_file_hash_map, compute_content_hash, compute_paths_hash,
        record_shared_pass, scan_worktree_baseline,
    },
    runtime::{CliRuntime, resolve_target_dir},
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
    /// Repository path (defaults to current working directory)
    pub path: Option<PathBuf>,

    /// Review scope: uncommitted | staged | commit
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

    /// Restrict review snapshot to specific repository-relative paths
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
            "uncommitted" | "working-tree" | "staged" | "commit"
        )
    {
        eprintln!(
            "collate review: invalid --scope \"{}\" (expected: uncommitted, staged, commit)",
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
    let resolved = match runtime.resolve_repo_for_path(&target_dir).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("collate review: {}", e.message);
            return classify_exit_code(&e);
        }
    };

    let trusted = is_repo_trusted(&runtime, &resolved.common_dir_identity).await;
    let user_cfg = load_user_config();
    let repo_cfg = load_repo_config(&resolved.repo_root);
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

    if args.base.is_none()
        && matches!(scope.as_str(), "staged" | "commit")
        && !only_paths.is_empty()
    {
        eprintln!(
            "collate review: --files is only supported with --scope uncommitted or --base <ref> (not --scope {scope})"
        );
        return 2;
    }

    let (scope_label, repo_spec) = if let Some(ref base_ref) = args.base {
        let mut obj = json!({
            "repoId": resolved.repo_id,
            "targetKind": "range",
            "baseRef": base_ref,
            "includeWorking": args.include_working,
            "includeUntracked": include_untracked,
            "exclusions": eff.extra_exclusions,
        });
        if !only_paths.is_empty() {
            obj["onlyPaths"] = json!(only_paths);
        }
        (format!("range:{base_ref}"), obj)
    } else if scope == "staged" {
        (
            "staged".to_string(),
            json!({
                "repoId": resolved.repo_id,
                "exclusions": eff.extra_exclusions,
            }),
        )
    } else if scope == "commit" {
        let git = match runtime.locate_git() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("collate review: {}", e.message);
                return classify_exit_code(&e);
            }
        };
        let rev_expr = args.rev.as_deref().unwrap_or("HEAD");
        let commit_oid = match git.resolve_commit_oid(&resolved.repo_root, rev_expr) {
            Ok(oid) => oid,
            Err(e) => {
                eprintln!(
                    "collate review: failed to resolve commit \"{rev_expr}\": {}",
                    e.message
                );
                return 2;
            }
        };
        (
            format!("commit:{}", &commit_oid[..commit_oid.len().min(8)]),
            json!({
                "repoId": resolved.repo_id,
                "targetKind": "commit",
                "commitOid": commit_oid,
                "exclusions": eff.extra_exclusions,
            }),
        )
    } else {
        let mut obj = json!({
            "repoId": resolved.repo_id,
            "targetKind": "working-tree",
            "includeUntracked": include_untracked,
            "exclusions": eff.extra_exclusions,
        });
        if !only_paths.is_empty() {
            obj["onlyPaths"] = json!(only_paths);
        }
        ("uncommitted".to_string(), obj)
    };

    // 在启动审查前采样未提交工作区基线与 HEAD，避免审查耗时期间的并发编辑被错误写入共享 PASS 缓存。
    let pre_pass_basis = if scope_label == "uncommitted"
        && let Ok(git) = runtime.locate_git()
        && let Ok(baseline) = scan_worktree_baseline(&resolved.repo_root, &git, include_untracked)
    {
        let head = git.head(&resolved.repo_root);
        let paths_for_hash: Vec<String> = if only_paths.is_empty() {
            baseline.keys().cloned().collect()
        } else {
            only_paths.clone()
        };
        let content_hash = compute_content_hash(head.as_deref(), &paths_for_hash, &baseline);
        let file_hashes = build_file_hash_map(&paths_for_hash, &baseline);
        let paths_subset_hash = if only_paths.is_empty() {
            "*".to_string()
        } else {
            compute_paths_hash(&paths_for_hash)
        };
        Some((
            head.unwrap_or_else(|| "UNBORN".to_string()),
            content_hash,
            file_hashes,
            paths_subset_hash,
        ))
    } else {
        None
    };

    let outcome = match runtime
        .executor
        .run_review_headless(HeadlessReviewRequest {
            workspace_id: resolved.workspace_id.clone(),
            repositories: vec![repo_spec],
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
                            "scope": scope_label,
                            "passed": true,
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
    let parse_failed = outcome.structured.structured_parse_failed;
    let rendered =
        render_review_output(format, &scope_label, &outcome, &blocking, current_locale());
    println!("{rendered}");

    if parse_failed {
        eprintln!(
            "collate review: warning: structured findings could not be parsed from model output."
        );
    }

    // 仅当结构化解析成功、无拦截缺陷（且未在 --fail-on none 下忽略已检出缺陷）时，
    // 使用审查前采样的工作区快照哈希写入共享 PASS 缓存，供后续 Agent Stop Hook 免重复调用大模型。
    let should_cache_pass = !parse_failed
        && blocking.is_empty()
        && !(eff.fail_on == FailOnThreshold::None && !outcome.structured.findings.is_empty());
    if should_cache_pass
        && let Some((head_oid, content_hash, file_hashes, paths_subset_hash)) = pre_pass_basis
    {
        let _ = record_shared_pass(
            &runtime.data_root,
            &resolved.common_dir_identity,
            SharedPassEntry {
                content_hash,
                head_oid,
                file_hashes,
                depth: eff.mode,
                fail_on: eff.fail_on,
                min_confidence: eff.min_confidence,
                profile: outcome.profile_id.clone(),
                model: outcome.model.clone(),
                skill: eff.skill.clone().unwrap_or_default(),
                paths_subset_hash,
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        );
    }

    if parse_failed && eff.fail_on != FailOnThreshold::None {
        3
    } else if blocking.is_empty() {
        0
    } else {
        1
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
