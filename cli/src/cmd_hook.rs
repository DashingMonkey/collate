use crate::{
    cmd_trust::is_repo_trusted,
    format::{render_hook_rejection, select_blocking},
    hook_state::{
        build_file_hash_map, compute_content_hash, compute_exclusions_hash, compute_paths_hash,
        compute_review_fingerprint, diff_baselines, ensure_hashed_for_paths,
        has_covering_shared_pass, scan_worktree_baseline, scan_worktree_baseline_fast,
        to_repo_relative_path, with_session_state,
    },
    runtime::{CliRuntime, probe_git_repo_fast, resolve_target_dir},
};
use clap::{Args, Subcommand};
use collate_core::data_dir::resolve_data_root;
use collate_engine::{
    config::{
        CliConfigOverrides, HookArchivePolicy, ReviewDepth, load_repo_config_safe_for_hook,
        load_user_config, resolve_effective_config,
    },
    executor::{HeadlessReviewRequest, ReportSavePolicy},
    findings::FailOnThreshold,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Debug, Args)]
pub struct HookArgs {
    #[command(subcommand)]
    pub command: HookCommand,
}

#[derive(Debug, Subcommand)]
pub enum HookCommand {
    /// Claude Code PreToolUse lightweight pre-Bash baseline capture (<5ms, zero LLM)
    ClaudePreTool,
    /// Claude Code PostToolUse lightweight marker (<5ms, zero LLM)
    ClaudePostTool,
    /// Claude Code Stop review gate (exit 2 + stderr on blocking findings, Fail-Open)
    ClaudeStop(AgentStopArgs),
    /// Cursor afterFileEdit / afterShellExecution lightweight marker (<5ms, zero LLM)
    CursorPostEdit,
    /// Cursor stop review gate (exit 0 + {"followup_message"} on blocking findings, Fail-Open)
    CursorStop(AgentStopArgs),
    /// Git pre-commit staged review gate (default: fast, --fail-on critical)
    GitPreCommit(GitPreCommitArgs),
    /// Git post-commit non-blocking background archival review
    GitPostCommit(GitPostCommitArgs),
}

#[derive(Debug, Clone, Args, Default)]
pub struct AgentStopArgs {
    #[arg(long)]
    pub mode: Option<String>,
    #[arg(long)]
    pub fail_on: Option<String>,
    #[arg(long)]
    pub min_confidence: Option<u8>,
    #[arg(long)]
    pub max_retries: Option<u32>,
    #[arg(long)]
    pub timeout: Option<u64>,
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub skill: Option<String>,
}

#[derive(Debug, Clone, Args, Default)]
pub struct GitPreCommitArgs {
    #[arg(long)]
    pub mode: Option<String>,
    #[arg(long)]
    pub fail_on: Option<String>,
    #[arg(long)]
    pub min_confidence: Option<u8>,
    #[arg(long)]
    pub warn_only: bool,
    #[arg(long)]
    pub timeout: Option<u64>,
}

#[derive(Debug, Args)]
pub struct GitPostCommitArgs {
    /// Internal flag used by detached background child
    #[arg(long, hide = true)]
    pub detached: bool,
    /// Target commit OID (internal flag for detached child)
    #[arg(long, hide = true)]
    pub commit: Option<String>,
    /// Target repo path (internal flag for detached child)
    #[arg(long, hide = true)]
    pub repo: Option<PathBuf>,
}

pub async fn run_hook(args: HookArgs) -> i32 {
    match args.command {
        HookCommand::ClaudePreTool => run_claude_pre_tool(),
        HookCommand::ClaudePostTool => run_claude_post_tool(),
        HookCommand::ClaudeStop(a) => run_claude_stop(a).await,
        HookCommand::CursorPostEdit => run_cursor_post_edit(),
        HookCommand::CursorStop(a) => run_cursor_stop(a).await,
        HookCommand::GitPreCommit(a) => run_git_pre_commit(a).await,
        HookCommand::GitPostCommit(a) => run_git_post_commit(a).await,
    }
}

const MAX_HOOK_STDIN_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, PartialEq)]
enum StdinJsonRead {
    Parsed(Value),
    EmptyOrInvalid,
    TooLarge,
}

fn read_json_from_reader<R: Read>(reader: R, max_bytes: u64) -> StdinJsonRead {
    let mut buf = Vec::new();
    if reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .is_err()
    {
        return StdinJsonRead::EmptyOrInvalid;
    }
    if buf.len() as u64 > max_bytes {
        return StdinJsonRead::TooLarge;
    }
    let Ok(text) = std::str::from_utf8(&buf) else {
        return StdinJsonRead::EmptyOrInvalid;
    };
    let text = text.trim();
    if text.is_empty() {
        return StdinJsonRead::EmptyOrInvalid;
    }
    match serde_json::from_str(text) {
        Ok(val) => StdinJsonRead::Parsed(val),
        Err(_) => StdinJsonRead::EmptyOrInvalid,
    }
}

fn read_stdin_json() -> Option<Value> {
    match read_json_from_reader(std::io::stdin().lock(), MAX_HOOK_STDIN_BYTES) {
        StdinJsonRead::Parsed(val) => Some(val),
        StdinJsonRead::EmptyOrInvalid => None,
        StdinJsonRead::TooLarge => {
            eprintln!(
                "Collate (fail-open): hook stdin payload exceeded {MAX_HOOK_STDIN_BYTES} bytes, ignoring."
            );
            None
        }
    }
}

fn is_skip_enabled() -> bool {
    std::env::var("COLLATE_SKIP")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

/// Claude Code PreToolUse(Bash) 基线捕获（零 SQLite、零大模型、快速预算扫描，已初始化时直接返回）。
fn run_claude_pre_tool() -> i32 {
    if let Some(payload) = read_stdin_json()
        && let Ok(data_root) = resolve_data_root()
    {
        handle_claude_pre_tool_payload(&data_root, &payload);
    }
    0
}

pub fn handle_claude_pre_tool_payload(data_root: &Path, payload: &Value) {
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("default-claude");
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_target_dir(None));
    let Ok(info) = probe_git_repo_fast(&cwd) else {
        return;
    };
    let _ = with_session_state(data_root, session_id, &info.common_dir_identity, |st| {
        if !st.baseline_initialized
            && let Ok(base) = scan_worktree_baseline_fast(&info.repo_root, &info.git, true)
        {
            st.baseline_files = base;
            st.baseline_initialized = true;
            st.baseline_seeded_after_bash = false;
        }
    });
}

/// Claude Code PostToolUse 轻打标（零 SQLite、零大模型、快速预算扫描）。
fn run_claude_post_tool() -> i32 {
    if let Some(payload) = read_stdin_json()
        && let Ok(data_root) = resolve_data_root()
    {
        handle_claude_post_tool_payload(&data_root, &payload);
    }
    0
}

pub fn handle_claude_post_tool_payload(data_root: &Path, payload: &Value) {
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("default-claude");
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_target_dir(None));
    let Ok(info) = probe_git_repo_fast(&cwd) else {
        return;
    };
    let tool_name = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_input = payload.get("tool_input");

    let mut edited_paths = Vec::new();
    let mut is_bash = false;
    match tool_name {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            if let Some(input) = tool_input {
                for field in ["file_path", "notebook_path", "path"] {
                    if let Some(p) = input.get(field).and_then(Value::as_str)
                        && let Some(rel) = to_repo_relative_path(&info.repo_root, p)
                    {
                        edited_paths.push(rel);
                    }
                }
                if let Some(edits) = input.get("edits").and_then(Value::as_array) {
                    for e in edits {
                        if let Some(p) = e.get("file_path").and_then(Value::as_str)
                            && let Some(rel) = to_repo_relative_path(&info.repo_root, p)
                        {
                            edited_paths.push(rel);
                        }
                    }
                }
            }
        }
        "Bash" => {
            is_bash = true;
        }
        _ => return,
    }

    let _ = with_session_state(data_root, session_id, &info.common_dir_identity, |st| {
        if !st.baseline_initialized {
            if is_bash && edited_paths.is_empty() {
                // 首次工具调用即为已执行完的 Bash（事前无 PreToolUse 冻结基线）：
                // 绝不把已被本次命令改脏的磁盘冻结为“会话前基线”，改为标记兜底由 Stop 阶段纳入检查。
                st.baseline_seeded_after_bash = true;
            } else if let Ok(base) = scan_worktree_baseline_fast(&info.repo_root, &info.git, true) {
                st.baseline_files = base;
                st.baseline_initialized = true;
            }
        }
        if !edited_paths.is_empty() {
            st.turn_edited = true;
            for p in edited_paths {
                st.session_touched_paths.insert(p);
            }
        }
        if is_bash {
            st.turn_bash_ran = true;
        }
    });
}

/// Cursor afterFileEdit / afterShellExecution 轻打标（始终输出 `{}` + exit 0）。
fn run_cursor_post_edit() -> i32 {
    if let Some(payload) = read_stdin_json()
        && let Ok(data_root) = resolve_data_root()
    {
        handle_cursor_post_edit_payload(&data_root, &payload);
    }
    println!("{{}}");
    0
}

pub fn handle_cursor_post_edit_payload(data_root: &Path, payload: &Value) {
    let session_id = payload
        .get("conversation_id")
        .or_else(|| payload.get("session_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("default-cursor");
    let cwd = extract_cursor_cwd(payload);
    let Ok(info) = probe_git_repo_fast(&cwd) else {
        return;
    };
    let file_path = payload.get("file_path").and_then(Value::as_str);
    let is_shell = payload.get("command").and_then(Value::as_str).is_some();

    let _ = with_session_state(data_root, session_id, &info.common_dir_identity, |st| {
        if !st.baseline_initialized {
            if is_shell && file_path.is_none() {
                st.baseline_seeded_after_bash = true;
            } else if let Ok(base) = scan_worktree_baseline_fast(&info.repo_root, &info.git, true) {
                st.baseline_files = base;
                st.baseline_initialized = true;
            }
        }
        if let Some(fp) = file_path
            && let Some(rel) = to_repo_relative_path(&info.repo_root, fp)
        {
            st.turn_edited = true;
            st.session_touched_paths.insert(rel);
        }
        if is_shell {
            st.turn_bash_ran = true;
        }
    });
}

/// 尽量将路径（含尚未创建的子目录尾部）规范化到物理路径，消除 macOS `/var` 与 `/private/var` 等软链差异。
fn normalize_path_for_prefix(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
        if let Ok(mut canon) = cur.canonicalize() {
            for seg in tail.into_iter().rev() {
                canon.push(seg);
            }
            return canon;
        }
    }
    path.to_path_buf()
}

fn extract_cursor_cwd(payload: &Value) -> PathBuf {
    // 多根工作区（multi-root）场景下，afterFileEdit 带有绝对 `file_path` 时优先按编辑文件所在目录定位对应仓库，
    // 避免误把第二个根里的改动记到 `workspace_roots[0]`。
    if let Some(fp) = payload.get("file_path").and_then(Value::as_str)
        && !fp.is_empty()
    {
        let p = Path::new(fp);
        if p.is_absolute() {
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
                && parent.is_dir()
            {
                return parent.to_path_buf();
            }
            if let Some(roots) = payload.get("workspace_roots").and_then(Value::as_array) {
                let norm_p = normalize_path_for_prefix(p);
                let mut best: Option<(usize, &str)> = None;
                for root in roots
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let norm_root = normalize_path_for_prefix(Path::new(root));
                    if norm_p.starts_with(&norm_root) {
                        let depth = norm_root.components().count();
                        if best.is_none_or(|(best_depth, _)| depth > best_depth) {
                            best = Some((depth, root));
                        }
                    }
                }
                if let Some((_, r)) = best {
                    return PathBuf::from(r);
                }
            }
        }
    }
    if let Some(roots) = payload.get("workspace_roots").and_then(Value::as_array)
        && let Some(first) = roots.first().and_then(Value::as_str)
        && !first.is_empty()
    {
        return PathBuf::from(first);
    }
    if let Some(cwd) = payload.get("cwd").and_then(Value::as_str)
        && !cwd.is_empty()
    {
        return PathBuf::from(cwd);
    }
    if let Some(fp) = payload.get("file_path").and_then(Value::as_str) {
        let p = Path::new(fp);
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            return parent.to_path_buf();
        }
    }
    resolve_target_dir(None)
}

#[derive(Debug, PartialEq, Eq)]
pub enum StopGateDecision {
    Allow { stderr_notice: Option<String> },
    Block { message: String },
}

/// Claude Code 与 Cursor Stop Hook 共用的核心决策状态机（严格 Fail-Open）。
pub async fn evaluate_agent_stop_gate(
    runtime: &CliRuntime,
    session_id: &str,
    cwd: &Path,
    host_loop_count: u32,
    stop_hook_active: bool,
    args: &AgentStopArgs,
) -> StopGateDecision {
    if is_skip_enabled() {
        return StopGateDecision::Allow {
            stderr_notice: None,
        };
    }
    let Ok(info) = runtime.probe_git_repo(cwd) else {
        return StopGateDecision::Allow {
            stderr_notice: None,
        };
    };

    // 1. 隐私底线：未信任仓库一律静默放行，每会话仅提示一次授权命令。
    let trusted = is_repo_trusted(runtime, &info.common_dir_identity).await;
    if !trusted {
        let mut should_hint = false;
        let _ = with_session_state(
            &runtime.data_root,
            session_id,
            &info.common_dir_identity,
            |st| {
                if !st.untrusted_hint_shown {
                    st.untrusted_hint_shown = true;
                    should_hint = true;
                }
            },
        );
        return StopGateDecision::Allow {
            stderr_notice: should_hint.then(|| {
                format!(
                    "Collate: repository \"{}\" is not trusted for automatic Agent reviews. Run `collate trust` to enable.",
                    info.display_root
                )
            }),
        };
    }

    let user_cfg = load_user_config();
    let config_is_dirty = info
        .git
        .text(
            &info.repo_root,
            &["status", "--porcelain", "--", ".collate.toml"],
        )
        .map(|s| !s.trim().is_empty())
        .unwrap_or(true);
    let repo_cfg = load_repo_config_safe_for_hook(&info.repo_root, &info.git, config_is_dirty);
    let eff = resolve_effective_config(
        true,
        true,
        &CliConfigOverrides {
            profile: args.profile.clone(),
            model: args.model.clone(),
            skill: args.skill.clone(),
            mode: args.mode.as_deref().and_then(ReviewDepth::parse),
            fail_on: args.fail_on.as_deref().and_then(FailOnThreshold::parse),
            min_confidence: args.min_confidence,
            timeout_seconds: args.timeout,
            max_retries: args.max_retries,
            ..CliConfigOverrides::default()
        },
        &user_cfg,
        &repo_cfg,
    );
    if eff.fail_on == FailOnThreshold::None {
        return StopGateDecision::Allow {
            stderr_notice: None,
        };
    }

    // 2. 加锁读取回合状态：纯问答秒退、防死循环放行，均在锁内原子更新，绝不覆盖并发 PostToolUse 写入。
    let _ = stop_hook_active;
    enum PreCheck {
        PureQa { need_init_baseline: bool },
        RetryLimitReached,
        Proceed { effective_block_count: u32 },
    }
    let pre = match with_session_state(
        &runtime.data_root,
        session_id,
        &info.common_dir_identity,
        |st| {
            let effective_block_count = st.block_count.max(host_loop_count);
            if !st.turn_edited && !st.turn_bash_ran {
                // 本回合无代码改动即将交还控制权给用户，顺便清空可能残留的重试计数与指纹，
                // 防止上一轮未继续编辑的打回扣减下一轮新任务的重试预算。
                st.block_count = 0;
                st.last_blocked_fingerprint = None;
                return PreCheck::PureQa {
                    need_init_baseline: !st.baseline_initialized,
                };
            }
            if effective_block_count >= eff.max_retries {
                st.turn_edited = false;
                st.turn_bash_ran = false;
                st.baseline_seeded_after_bash = false;
                // 单轮修复循环达到上限放行时归零重试预算，避免同一会话后续新任务被永久锁死。
                st.block_count = 0;
                st.last_blocked_fingerprint = None;
                return PreCheck::RetryLimitReached;
            }
            PreCheck::Proceed {
                effective_block_count,
            }
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            return StopGateDecision::Allow {
                stderr_notice: Some(format!(
                    "Collate (fail-open): failed to lock hook state: {e}"
                )),
            };
        }
    };

    match pre {
        PreCheck::PureQa { need_init_baseline } => {
            if need_init_baseline
                && let Ok(base) = scan_worktree_baseline_fast(&info.repo_root, &info.git, true)
            {
                let _ = with_session_state(
                    &runtime.data_root,
                    session_id,
                    &info.common_dir_identity,
                    |st| {
                        if !st.baseline_initialized && !st.turn_edited && !st.turn_bash_ran {
                            st.baseline_files = base;
                            st.baseline_initialized = true;
                        }
                    },
                );
            }
            return StopGateDecision::Allow {
                stderr_notice: None,
            };
        }
        PreCheck::RetryLimitReached => {
            if let Ok(curr) = scan_worktree_baseline_fast(&info.repo_root, &info.git, true) {
                let _ = with_session_state(
                    &runtime.data_root,
                    session_id,
                    &info.common_dir_identity,
                    |st| {
                        st.baseline_files = curr;
                        st.baseline_initialized = true;
                    },
                );
            }
            return StopGateDecision::Allow {
                stderr_notice: None,
            };
        }
        PreCheck::Proceed { .. } => {}
    }
    let effective_block_count = match pre {
        PreCheck::Proceed {
            effective_block_count,
        } => effective_block_count,
        _ => unreachable!(),
    };

    // 4. 扫描当前工作区基线，在文件锁内合并 Bash / 子代理导致的增量变化并消费本回合编辑标记。
    let mut curr_baseline = match scan_worktree_baseline(&info.repo_root, &info.git, true) {
        Ok(b) => b,
        Err(e) => {
            return StopGateDecision::Allow {
                stderr_notice: Some(format!("Collate (fail-open): git status failed: {e}")),
            };
        }
    };
    let (dirty_touched, passed_fingerprints, last_blocked_fingerprint) = match with_session_state(
        &runtime.data_root,
        session_id,
        &info.common_dir_identity,
        |st| {
            if st.baseline_initialized {
                for changed in diff_baselines(&st.baseline_files, &curr_baseline) {
                    st.session_touched_paths.insert(changed);
                }
            } else if st.baseline_seeded_after_bash {
                // 首个工具调用即为 Bash 且未提前建基线：把当前全部脏文件纳入本轮触碰集合，绝不漏审。
                for path in curr_baseline.keys() {
                    st.session_touched_paths.insert(path.clone());
                }
            }
            st.baseline_files = curr_baseline.clone();
            st.baseline_initialized = true;
            st.baseline_seeded_after_bash = false;
            st.turn_edited = false;
            st.turn_bash_ran = false;

            let mut dirty: Vec<String> = st
                .session_touched_paths
                .iter()
                .filter(|p| curr_baseline.contains_key(*p))
                .cloned()
                .collect();
            dirty.sort();
            if dirty.is_empty() {
                st.block_count = 0;
                st.last_blocked_fingerprint = None;
            }
            (
                dirty,
                st.passed_fingerprints.clone(),
                st.last_blocked_fingerprint.clone(),
            )
        },
    ) {
        Ok(res) => res,
        Err(e) => {
            return StopGateDecision::Allow {
                stderr_notice: Some(format!(
                    "Collate (fail-open): failed to update hook state: {e}"
                )),
            };
        }
    };

    if dirty_touched.is_empty() {
        return StopGateDecision::Allow {
            stderr_notice: None,
        };
    }

    let resolved = match runtime.resolve_repo_for_path(&info.repo_root).await {
        Ok(r) => r,
        Err(e) => {
            return StopGateDecision::Allow {
                stderr_notice: Some(format!(
                    "Collate (fail-open): workspace resolution failed: {}",
                    e.message
                )),
            };
        }
    };

    let (resolved_profile_id, resolved_model, effective_exclusions, review_rule_version_id) =
        match runtime
            .executor
            .resolve_review_policy_inputs(
                Some(&resolved.workspace_id),
                eff.profile.as_deref(),
                eff.model.as_deref(),
                &eff.extra_exclusions,
            )
            .await
        {
            Ok(tuple) => tuple,
            Err(e) => {
                return StopGateDecision::Allow {
                    stderr_notice: Some(format!(
                        "Collate (fail-open): profile/model unavailable ({})",
                        e.message
                    )),
                };
            }
        };

    // 5. 全量内容 SHA-256 去重与跨通道共享 PASS 缓存校验（按逐文件哈希、排除规则与规则版本精确匹配）。
    ensure_hashed_for_paths(&info.repo_root, &dirty_touched, &mut curr_baseline);
    let head = info.git.head(&info.repo_root);
    let target_file_hashes = build_file_hash_map(&dirty_touched, &curr_baseline);
    let content_hash = compute_content_hash(head.as_deref(), &dirty_touched, &curr_baseline);
    let paths_hash = compute_paths_hash(&dirty_touched);
    let skill_key = eff.skill.clone().unwrap_or_default();
    let exclusions_hash = compute_exclusions_hash(&effective_exclusions);
    let fingerprint = compute_review_fingerprint(
        &info.common_dir_identity,
        &content_hash,
        &resolved_profile_id,
        &resolved_model,
        &skill_key,
        eff.fail_on,
        eff.min_confidence,
        eff.mode,
        &exclusions_hash,
        &review_rule_version_id,
    );

    let hit_passed_cache = passed_fingerprints.iter().any(|f| f == &fingerprint)
        || has_covering_shared_pass(
            &runtime.data_root,
            &info.common_dir_identity,
            head.as_deref(),
            &target_file_hashes,
            &content_hash,
            &paths_hash,
            eff.mode,
            eff.fail_on,
            eff.min_confidence,
            &resolved_profile_id,
            &resolved_model,
            &skill_key,
            &exclusions_hash,
            &review_rule_version_id,
        );
    let hit_same_blocked =
        !hit_passed_cache && last_blocked_fingerprint.as_deref() == Some(fingerprint.as_str());
    if hit_passed_cache || hit_same_blocked {
        // 缓存命中放行同样结束本轮修复循环并归零重试计数，防止残留的 block_count 影响后续新回合。
        let _ = with_session_state(
            &runtime.data_root,
            session_id,
            &info.common_dir_identity,
            |st| {
                if hit_passed_cache {
                    st.record_passed(fingerprint);
                } else {
                    st.block_count = 0;
                }
            },
        );
        return StopGateDecision::Allow {
            stderr_notice: None,
        };
    }

    // 6. 触发 `fast` 无头审查（仅审 `onlyPaths = dirty_touched`，默认 `fail-only` 归档）。
    let touched_set: HashSet<String> = dirty_touched.iter().cloned().collect();
    let save_policy = match eff.archive {
        HookArchivePolicy::All => ReportSavePolicy::Always,
        HookArchivePolicy::FailOnly => ReportSavePolicy::FailOnly {
            fail_on: eff.fail_on,
            min_confidence: eff.min_confidence,
            touched_paths: Some(touched_set.clone()),
        },
    };
    let authorized_repo_id = resolved.repo_id.clone();
    let repo_spec = json!({
        "repoId": resolved.repo_id,
        "targetKind": "working-tree",
        "includeUntracked": true,
        "onlyPaths": dirty_touched,
        "exclusions": eff.extra_exclusions,
    });
    let outcome = match runtime
        .executor
        .run_review_headless(HeadlessReviewRequest {
            workspace_id: resolved.workspace_id,
            repositories: vec![repo_spec],
            intent: "Agent stop gate review on edited files".to_string(),
            profile_selector: Some(resolved_profile_id),
            model_override: Some(resolved_model),
            skill_id: eff.skill,
            depth: eff.mode,
            trigger: "hook".to_string(),
            save_policy,
            extra_exclusions: eff.extra_exclusions,
            timeout: eff.timeout_seconds.map(Duration::from_secs),
            persist_progress: false,
            existing_review_id: None,
            cancel: None,
            skip_empty_repos: false,
            context_repo_ids: Some(vec![authorized_repo_id]),
            on_progress: None,
        })
        .await
    {
        Ok(out) => out,
        Err(e) => {
            return StopGateDecision::Allow {
                stderr_notice: Some(format!(
                    "Collate (fail-open): review skipped due to [{}] {}",
                    e.code, e.message
                )),
            };
        }
    };

    if outcome.structured.structured_parse_failed {
        return StopGateDecision::Allow {
            stderr_notice: Some(
                "Collate (fail-open): structured findings could not be parsed.".to_string(),
            ),
        };
    }

    let blocking = select_blocking(
        &outcome,
        eff.fail_on,
        eff.min_confidence,
        Some(&touched_set),
    );
    if blocking.is_empty() {
        // 仅合并审查通过指纹，绝不覆写 LLM 耗时期间并发 PostToolUse 写入的 touched_paths/turn_edited。
        let _ = with_session_state(
            &runtime.data_root,
            session_id,
            &info.common_dir_identity,
            |st| {
                st.record_passed(fingerprint);
            },
        );
        StopGateDecision::Allow {
            stderr_notice: None,
        }
    } else {
        let mut next_attempt = effective_block_count + 1;
        let _ = with_session_state(
            &runtime.data_root,
            session_id,
            &info.common_dir_identity,
            |st| {
                next_attempt = st.block_count.max(host_loop_count) + 1;
                st.block_count = next_attempt;
                st.last_blocked_fingerprint = Some(fingerprint);
            },
        );
        let msg = render_hook_rejection(
            &blocking,
            outcome.report_id.as_deref(),
            next_attempt,
            eff.max_retries,
        );
        StopGateDecision::Block { message: msg }
    }
}

async fn run_claude_stop(args: AgentStopArgs) -> i32 {
    let payload = read_stdin_json().unwrap_or_else(|| json!({}));
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("default-claude");
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_target_dir(None));
    let stop_hook_active = payload
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let runtime = match CliRuntime::open() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Collate (fail-open): {}", e.message);
            return 0;
        }
    };
    match evaluate_agent_stop_gate(&runtime, session_id, &cwd, 0, stop_hook_active, &args).await {
        StopGateDecision::Allow { stderr_notice } => {
            if let Some(msg) = stderr_notice {
                eprintln!("{msg}");
            }
            0
        }
        StopGateDecision::Block { message } => {
            eprintln!("{message}");
            2
        }
    }
}

async fn run_cursor_stop(args: AgentStopArgs) -> i32 {
    let payload = read_stdin_json().unwrap_or_else(|| json!({}));
    let out = evaluate_cursor_stop_payload(&payload, &args).await;
    println!("{out}");
    0
}

pub async fn evaluate_cursor_stop_payload(payload: &Value, args: &AgentStopArgs) -> Value {
    // Cursor 仅在 status == "completed" 时允许打回；aborted / error 必须立即放行输出 {}。
    let status = payload.get("status").and_then(Value::as_str);
    if status != Some("completed") {
        return json!({});
    }
    let session_id = payload
        .get("conversation_id")
        .or_else(|| payload.get("session_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("default-cursor");
    let cwd = extract_cursor_cwd(payload);
    let loop_count = payload
        .get("loop_count")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;
    let Ok(runtime) = CliRuntime::open() else {
        return json!({});
    };
    evaluate_cursor_stop_with_runtime(&runtime, session_id, &cwd, loop_count, args).await
}

pub async fn evaluate_cursor_stop_with_runtime(
    runtime: &CliRuntime,
    session_id: &str,
    cwd: &Path,
    loop_count: u32,
    args: &AgentStopArgs,
) -> Value {
    match evaluate_agent_stop_gate(runtime, session_id, cwd, loop_count, false, args).await {
        StopGateDecision::Allow { stderr_notice } => {
            if let Some(msg) = stderr_notice {
                eprintln!("{msg}");
            }
            json!({})
        }
        StopGateDecision::Block { message } => {
            // Cursor stop 协议：exit 0 + 严格 {"followup_message": "..."}（additionalProperties: false）。
            json!({ "followup_message": message })
        }
    }
}

/// 从宿主 Git pre-commit 钩子环境中解析当前提交实际使用的 `GIT_INDEX_FILE`（解析为绝对路径）。
fn resolve_git_index_file_from_env(cwd: &Path, repo_root: &Path) -> Option<PathBuf> {
    let raw = std::env::var_os("GIT_INDEX_FILE")?;
    if raw.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(raw);
    let abs = if candidate.is_absolute() {
        candidate
    } else {
        let from_cwd = cwd.join(&candidate);
        if from_cwd.exists() {
            from_cwd
        } else {
            let from_root = repo_root.join(&candidate);
            if from_root.exists() {
                from_root
            } else {
                from_cwd
            }
        }
    };
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canon_parent) = parent.canonicalize()
    {
        // Windows canonicalize() 会带 verbatim 前缀，传给 Git 会无法创建索引锁文件，需剥离。
        let joined = canon_parent.join(name);
        return Some(PathBuf::from(collate_core::util::strip_windows_verbatim(
            &joined.to_string_lossy(),
        )));
    }
    Some(abs)
}

/// Git `pre-commit`：默认审查暂存区（`fast` + `--fail-on critical`），遵守仓库信任底线、
/// 绑定 Git 传入的 `GIT_INDEX_FILE`（支持按路径提交与 `commit -a`）且基础设施故障 Fail-Open。
async fn run_git_pre_commit(args: GitPreCommitArgs) -> i32 {
    if is_skip_enabled() {
        return 0;
    }
    let cwd = resolve_target_dir(None);
    let runtime = match CliRuntime::open() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Collate pre-commit (fail-open): {}", e.message);
            return 0;
        }
    };
    let Ok(info) = runtime.probe_git_repo(&cwd) else {
        return 0;
    };
    let index_file = resolve_git_index_file_from_env(&cwd, &info.repo_root);
    evaluate_git_pre_commit_with_runtime(&runtime, &cwd, index_file.as_deref(), &args).await
}

pub async fn evaluate_git_pre_commit_with_runtime(
    runtime: &CliRuntime,
    cwd: &Path,
    index_file: Option<&Path>,
    args: &GitPreCommitArgs,
) -> i32 {
    if is_skip_enabled() {
        return 0;
    }
    let Ok(info) = runtime.probe_git_repo(cwd) else {
        return 0;
    };
    // 隐私底线：与 Stop 门禁保持一致，防止恶意仓库通过 core.hooksPath / .husky 未经授权触发模型外发代码。
    if !is_repo_trusted(runtime, &info.common_dir_identity).await {
        eprintln!(
            "Collate pre-commit: repository \"{}\" is not trusted for automatic hook reviews. Run `collate trust` to enable.",
            info.display_root
        );
        return 0;
    }
    let resolved = match runtime.resolve_repo_for_path(&info.repo_root).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Collate pre-commit (fail-open): {}", e.message);
            return 0;
        }
    };
    let active_git = match index_file {
        Some(idx) => info.git.with_index_file(idx.to_path_buf()),
        None => info.git.clone(),
    };
    let user_cfg = load_user_config();
    let config_is_dirty = active_git
        .text(
            &info.repo_root,
            &["status", "--porcelain", "--", ".collate.toml"],
        )
        .map(|s| !s.trim().is_empty())
        .unwrap_or(true);
    let repo_cfg =
        load_repo_config_safe_for_hook(&resolved.repo_root, &active_git, config_is_dirty);
    let eff = resolve_effective_config(
        true,
        true,
        &CliConfigOverrides {
            mode: args.mode.as_deref().and_then(ReviewDepth::parse),
            fail_on: args.fail_on.as_deref().and_then(FailOnThreshold::parse),
            min_confidence: args.min_confidence,
            timeout_seconds: args.timeout,
            fallback_fail_on: Some(FailOnThreshold::Critical),
            ..CliConfigOverrides::default()
        },
        &user_cfg,
        &repo_cfg,
    );
    if eff.fail_on == FailOnThreshold::None {
        return 0;
    }

    let save_policy = match eff.archive {
        HookArchivePolicy::All => ReportSavePolicy::Always,
        HookArchivePolicy::FailOnly => ReportSavePolicy::FailOnly {
            fail_on: eff.fail_on,
            min_confidence: eff.min_confidence,
            touched_paths: None,
        },
    };
    let authorized_repo_id = resolved.repo_id.clone();
    let mut repo_spec = json!({
        "repoId": resolved.repo_id,
        "exclusions": eff.extra_exclusions,
    });
    if let Some(idx) = index_file {
        repo_spec["indexFile"] = json!(idx.to_string_lossy().as_ref());
    }
    let outcome = match runtime
        .executor
        .run_review_headless(HeadlessReviewRequest {
            workspace_id: resolved.workspace_id,
            repositories: vec![repo_spec],
            intent: "Git pre-commit staged review".to_string(),
            profile_selector: eff.profile,
            model_override: eff.model,
            skill_id: eff.skill,
            depth: eff.mode,
            trigger: "hook".to_string(),
            save_policy,
            extra_exclusions: eff.extra_exclusions,
            timeout: eff.timeout_seconds.map(Duration::from_secs),
            persist_progress: false,
            existing_review_id: None,
            cancel: None,
            skip_empty_repos: false,
            context_repo_ids: Some(vec![authorized_repo_id]),
            on_progress: None,
        })
        .await
    {
        Ok(out) => out,
        Err(e) if e.code == "EMPTY_INDEX" => return 0,
        Err(e) => {
            eprintln!("Collate pre-commit (fail-open): [{}] {}", e.code, e.message);
            return 0;
        }
    };

    if outcome.structured.structured_parse_failed {
        eprintln!("Collate pre-commit (fail-open): structured findings could not be parsed.");
        return 0;
    }

    let blocking = select_blocking(&outcome, eff.fail_on, eff.min_confidence, None);
    if blocking.is_empty() {
        0
    } else {
        eprintln!(
            "{}",
            render_hook_rejection(&blocking, outcome.report_id.as_deref(), 1, 1)
        );
        if args.warn_only { 0 } else { 1 }
    }
}

/// 检测仓库是否正处于 rebase / cherry-pick / merge 中（使用 `git rev-parse --git-dir` 兼容 worktree）。
pub fn is_git_in_progress_operation(git_dir: &Path) -> bool {
    [
        "rebase-merge",
        "rebase-apply",
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
    ]
    .iter()
    .any(|marker| git_dir.join(marker).exists())
}

/// Git `post-commit`：
/// - 处于 rebase/cherry-pick/merge 中直接 `exit 0` 跳过；
/// - 前台调用脱离控制终端并重定向 `stdin`/`stdout`/`stderr` 为 `Stdio::null()`（防 IDE Git 面板卡死）；
/// - 后台子进程先 `sleep(500ms)` 复核 `HEAD` 未前进再执行 `fast` 提交审查并归档。
async fn run_git_post_commit(args: GitPostCommitArgs) -> i32 {
    if is_skip_enabled() {
        return 0;
    }
    let cwd = resolve_target_dir(args.repo.as_deref());
    if !args.detached {
        // 前台快速路径优先走零 SQLite 探测；若系统 PATH 中无 Git，再回退读取桌面端配置的自定义 gitPath。
        let info = match probe_git_repo_fast(&cwd) {
            Ok(i) => i,
            Err(_) => {
                let Ok(rt) = CliRuntime::open() else {
                    return 0;
                };
                let Ok(i) = rt.probe_git_repo(&cwd) else {
                    return 0;
                };
                i
            }
        };
        if is_git_in_progress_operation(&info.git_dir) {
            return 0;
        }
        let Some(head) = info.git.head(&info.repo_root) else {
            return 0;
        };
        let Ok(exe) = std::env::current_exe() else {
            return 0;
        };
        let mut cmd = Command::new(exe);
        cmd.args([
            "hook",
            "git-post-commit",
            "--detached",
            "--commit",
            &head,
            "--repo",
        ])
        .arg(&info.repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
        }
        let _ = cmd.spawn();
        return 0;
    }

    // 后台去抖：等待 500ms，若期间 HEAD 已前进则自动退出合并高频连续提交。
    tokio::time::sleep(Duration::from_millis(500)).await;
    let Ok(runtime) = CliRuntime::open() else {
        return 0;
    };
    let Ok(info) = runtime.probe_git_repo(&cwd) else {
        return 0;
    };
    if is_git_in_progress_operation(&info.git_dir) {
        return 0;
    }
    let Some(head) = info.git.head(&info.repo_root) else {
        return 0;
    };
    let expected_commit = args.commit.unwrap_or(head);
    if info.git.head(&info.repo_root).as_deref() != Some(expected_commit.as_str()) {
        return 0;
    }
    if !is_repo_trusted(&runtime, &info.common_dir_identity).await {
        return 0;
    }
    let Ok(resolved) = runtime.resolve_repo_for_path(&info.repo_root).await else {
        return 0;
    };
    let user_cfg = load_user_config();
    let repo_cfg = load_repo_config_safe_for_hook(&resolved.repo_root, &info.git, true);
    let eff = resolve_effective_config(
        true,
        true,
        &CliConfigOverrides::default(),
        &user_cfg,
        &repo_cfg,
    );
    let authorized_repo_id = resolved.repo_id.clone();
    let _ = runtime
        .executor
        .run_review_headless(HeadlessReviewRequest {
            workspace_id: resolved.workspace_id,
            repositories: vec![json!({
                "repoId": resolved.repo_id,
                "targetKind": "commit",
                "commitOid": expected_commit,
                "exclusions": eff.extra_exclusions,
            })],
            intent: "Git post-commit background review".to_string(),
            profile_selector: eff.profile,
            model_override: eff.model,
            skill_id: eff.skill,
            depth: ReviewDepth::Fast,
            trigger: "hook".to_string(),
            save_policy: ReportSavePolicy::Always,
            extra_exclusions: eff.extra_exclusions,
            timeout: eff.timeout_seconds.map(Duration::from_secs),
            persist_progress: false,
            existing_review_id: None,
            cancel: None,
            skip_empty_repos: false,
            context_repo_ids: Some(vec![authorized_repo_id]),
            on_progress: None,
        })
        .await;
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn git_cmd(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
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
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git_cmd(dir, &["init", "-b", "main"]);
        git_cmd(dir, &["config", "user.name", "Hook Test"]);
        git_cmd(dir, &["config", "user.email", "hook@example.invalid"]);
        fs::write(dir.join("old_dirty.rs"), "pub fn old() {}\n").unwrap();
        fs::write(dir.join("edited.rs"), "pub fn edited() -> i32 { 1 }\n").unwrap();
        git_cmd(dir, &["add", "."]);
        git_cmd(dir, &["commit", "-m", "init"]);
        // 构造历史脏区文件（在会话开始前已脏）。
        fs::write(
            dir.join("old_dirty.rs"),
            "pub fn old() { /* pre-existing dirty */ }\n",
        )
        .unwrap();
    }

    async fn read_req(sock: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..pos]);
                let cl = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if buf.len() >= pos + 4 + cl {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn sse_submit(findings_json: Value) -> String {
        let payload = json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "submit_review_result",
                            "arguments": findings_json.to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "total_tokens": 25 }
        })
        .to_string();
        let body = format!("data: {payload}\n\ndata: [DONE]\n\n");
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn hook_state_machine_enforces_trust_qa_fast_exit_touched_only_and_cursor_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo = dir.path().join("repo");
        init_repo(&repo);

        let runtime = CliRuntime::open_at(data_dir.clone()).unwrap();
        let info = probe_git_repo_fast(&repo).unwrap();

        // 1. 未信任仓库：静默放行，首次给出一次提示，第二次不再提示。
        let first_untrusted = evaluate_agent_stop_gate(
            &runtime,
            "s-untrusted",
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        assert!(matches!(
            first_untrusted,
            StopGateDecision::Allow {
                stderr_notice: Some(_)
            }
        ));
        let second_untrusted = evaluate_agent_stop_gate(
            &runtime,
            "s-untrusted",
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        assert_eq!(
            second_untrusted,
            StopGateDecision::Allow {
                stderr_notice: None
            }
        );

        // 信任仓库。
        runtime
            .core
            .call(
                "trust.add",
                json!({
                    "commonDirIdentity": info.common_dir_identity,
                    "displayPath": info.display_root,
                    "source": "cli-trust",
                }),
            )
            .await
            .unwrap();

        // 启动本地 Mock LLM Server。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = std::sync::Arc::clone(&hits);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let h = std::sync::Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let _ = read_req(&mut sock).await;
                    h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // 同时返回 untouched（old_dirty.rs）与 touched（edited.rs）问题，验证只按 touched 拦截。
                    let resp = sse_submit(json!({
                        "summary": "Found issue",
                        "findings": [
                            {
                                "severity": "critical",
                                "confidence": 95,
                                "repo": "repo",
                                "path": "old_dirty.rs",
                                "startLine": 1,
                                "title": "Untouched pre-existing bug",
                                "evidence": "e",
                                "impact": "i",
                                "fix": "f"
                            },
                            {
                                "severity": "high",
                                "confidence": 90,
                                "repo": "repo",
                                "path": "edited.rs",
                                "startLine": 1,
                                "title": "Real bug in edited file",
                                "evidence": "e",
                                "impact": "i",
                                "fix": "fix edited.rs"
                            }
                        ]
                    }));
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        runtime
            .credentials
            .save(json!({
                "name": "HookMock",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-fast",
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

        // 2. 纯问答回合（存在历史脏区 old_dirty.rs，但无 PostToolUse 编辑）：秒退、零模型调用！
        let qa =
            evaluate_agent_stop_gate(&runtime, "s-qa", &repo, 0, false, &AgentStopArgs::default())
                .await;
        assert_eq!(
            qa,
            StopGateDecision::Allow {
                stderr_notice: None
            }
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);

        // 3. PostToolUse(Edit) 改动 edited.rs -> Stop 命中高危且属于 touched -> 打回（且不包含 old_dirty.rs）！
        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 999 }\n").unwrap();
        handle_claude_post_tool_payload(
            &data_dir,
            &json!({
                "session_id": "s-qa",
                "cwd": repo.to_string_lossy(),
                "tool_name": "Edit",
                "tool_input": { "file_path": repo.join("edited.rs").to_string_lossy() }
            }),
        );
        let blocked =
            evaluate_agent_stop_gate(&runtime, "s-qa", &repo, 0, false, &AgentStopArgs::default())
                .await;
        match blocked {
            StopGateDecision::Block { message } => {
                assert!(message.contains("Real bug in edited file"));
                assert!(!message.contains("Untouched pre-existing bug"));
            }
            other => panic!("expected Block, got {other:?}"),
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 4. Cursor stop：status != "completed" 直接放行输出 {}；status == "completed" 且达 loop_count 上限放行；
        //    正常编辑后返回严格 {"followup_message": "..."}。
        let aborted = evaluate_cursor_stop_payload(
            &json!({ "status": "aborted", "conversation_id": "c1", "workspace_roots": [repo.to_string_lossy()] }),
            &AgentStopArgs::default(),
        )
        .await;
        assert_eq!(aborted, json!({}));

        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 777 }\n").unwrap();
        handle_cursor_post_edit_payload(
            &data_dir,
            &json!({
                "conversation_id": "c-cursor",
                "workspace_roots": [repo.to_string_lossy()],
                "file_path": repo.join("edited.rs").to_string_lossy()
            }),
        );
        let cursor_block = evaluate_cursor_stop_with_runtime(
            &runtime,
            "c-cursor",
            &repo,
            0,
            &AgentStopArgs::default(),
        )
        .await;
        assert!(
            cursor_block
                .get("followup_message")
                .and_then(Value::as_str)
                .is_some()
        );
        assert_eq!(cursor_block.as_object().unwrap().len(), 1);

        // loop_count >= max_retries(2) -> 必须放行 {}。
        let cursor_cap = evaluate_cursor_stop_with_runtime(
            &runtime,
            "c-cursor",
            &repo,
            2,
            &AgentStopArgs::default(),
        )
        .await;
        assert_eq!(cursor_cap, json!({}));

        // 5. 首次工具调用即为 Bash（无 PreToolUse 提前建基线）：修改 edited.rs 必须被审查并打回，绝不漏审！
        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 555 }\n").unwrap();
        handle_claude_post_tool_payload(
            &data_dir,
            &json!({
                "session_id": "s-first-bash",
                "cwd": repo.to_string_lossy(),
                "tool_name": "Bash",
                "tool_input": { "command": "sed -i ... edited.rs" }
            }),
        );
        let first_bash_res = evaluate_agent_stop_gate(
            &runtime,
            "s-first-bash",
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        assert!(
            matches!(first_bash_res, StopGateDecision::Block { .. }),
            "first Bash edit must not bypass stop gate: {first_bash_res:?}"
        );

        // 6. 有 PreToolUse 预先建基线 + Bash 修改 edited.rs：仅审增量 edited.rs，不误报历史脏区 old_dirty.rs。
        handle_claude_pre_tool_payload(
            &data_dir,
            &json!({
                "session_id": "s-pre-bash",
                "cwd": repo.to_string_lossy(),
                "tool_name": "Bash"
            }),
        );
        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 666 }\n").unwrap();
        handle_claude_post_tool_payload(
            &data_dir,
            &json!({
                "session_id": "s-pre-bash",
                "cwd": repo.to_string_lossy(),
                "tool_name": "Bash",
                "tool_input": { "command": "echo edit > edited.rs" }
            }),
        );
        let pre_bash_res = evaluate_agent_stop_gate(
            &runtime,
            "s-pre-bash",
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        match pre_bash_res {
            StopGateDecision::Block { message } => {
                assert!(message.contains("Real bug in edited file"));
                assert!(!message.contains("Untouched pre-existing bug"));
            }
            other => panic!("expected Block with touched-only isolation, got {other:?}"),
        }

        // 7. 达到 max_retries 放行后必须重置 block_count，绝不能把同一会话余下所有新任务永久锁死；
        //    命中共享 PASS 缓存放行时同样必须归零 block_count。
        let retry_sess = "s-retry-reset";
        for (idx, val) in [101, 102, 103].into_iter().enumerate() {
            fs::write(
                repo.join("edited.rs"),
                format!("pub fn edited() -> i32 {{ {val} }}\n"),
            )
            .unwrap();
            handle_claude_post_tool_payload(
                &data_dir,
                &json!({
                    "session_id": retry_sess,
                    "cwd": repo.to_string_lossy(),
                    "tool_name": "Edit",
                    "tool_input": { "file_path": repo.join("edited.rs").to_string_lossy() }
                }),
            );
            let decision = evaluate_agent_stop_gate(
                &runtime,
                retry_sess,
                &repo,
                0,
                false,
                &AgentStopArgs::default(),
            )
            .await;
            if idx < 2 {
                assert!(
                    matches!(decision, StopGateDecision::Block { .. }),
                    "attempt {} should block, got {decision:?}",
                    idx + 1
                );
            } else {
                assert_eq!(
                    decision,
                    StopGateDecision::Allow {
                        stderr_notice: None
                    },
                    "3rd attempt should hit RetryLimitReached and Allow"
                );
            }
        }
        let st_after_cap =
            crate::hook_state::load_session_state(&data_dir, retry_sess, &info.common_dir_identity);
        assert_eq!(st_after_cap.block_count, 0);
        assert!(st_after_cap.last_blocked_fingerprint.is_none());

        // 下一个新任务编辑 edited.rs 时，门禁必须恢复生效（再次 Block），不再被永久跳过！
        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 104 }\n").unwrap();
        handle_claude_post_tool_payload(
            &data_dir,
            &json!({
                "session_id": retry_sess,
                "cwd": repo.to_string_lossy(),
                "tool_name": "Edit",
                "tool_input": { "file_path": repo.join("edited.rs").to_string_lossy() }
            }),
        );
        let next_turn_block = evaluate_agent_stop_gate(
            &runtime,
            retry_sess,
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        assert!(
            matches!(next_turn_block, StopGateDecision::Block { .. }),
            "new user turn after RetryLimitReached must be reviewed again: {next_turn_block:?}"
        );
        assert_eq!(
            crate::hook_state::load_session_state(&data_dir, retry_sess, &info.common_dir_identity)
                .block_count,
            1
        );

        // 此时写入覆盖当前工作区的共享 PASS 缓存并触发 Stop：放行且 block_count 归零。
        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 105 }\n").unwrap();
        handle_claude_post_tool_payload(
            &data_dir,
            &json!({
                "session_id": retry_sess,
                "cwd": repo.to_string_lossy(),
                "tool_name": "Edit",
                "tool_input": { "file_path": repo.join("edited.rs").to_string_lossy() }
            }),
        );
        let baseline = scan_worktree_baseline(&repo, &info.git, true).unwrap();
        let head = info.git.head(&repo);
        let all_paths: Vec<String> = baseline.keys().cloned().collect();
        let resolved_repo = runtime.resolve_repo_for_path(&repo).await.unwrap();
        let (prof_id, model_name, eff_exclusions, rule_version_id) = runtime
            .executor
            .resolve_review_policy_inputs(Some(&resolved_repo.workspace_id), None, None, &[])
            .await
            .unwrap();
        crate::hook_state::record_shared_pass(
            &data_dir,
            &info.common_dir_identity,
            crate::hook_state::SharedPassEntry {
                content_hash: compute_content_hash(head.as_deref(), &all_paths, &baseline),
                head_oid: head.unwrap_or_else(|| "UNBORN".to_string()),
                file_hashes: build_file_hash_map(&all_paths, &baseline),
                depth: ReviewDepth::Fast,
                fail_on: FailOnThreshold::High,
                min_confidence: 80,
                profile: prof_id,
                model: model_name,
                skill: String::new(),
                exclusions_hash: compute_exclusions_hash(&eff_exclusions),
                review_rule_version_id: rule_version_id,
                paths_subset_hash: "*".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .unwrap();
        let cached_allow = evaluate_agent_stop_gate(
            &runtime,
            retry_sess,
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        assert_eq!(
            cached_allow,
            StopGateDecision::Allow {
                stderr_notice: None
            }
        );
        let st_after_cache =
            crate::hook_state::load_session_state(&data_dir, retry_sess, &info.common_dir_identity);
        assert_eq!(st_after_cache.block_count, 0);
        assert!(st_after_cache.last_blocked_fingerprint.is_none());

        // 7b. 被打回（block_count = 1）后若模型直接纯文本结束回合（PureQa 放行），必须清空 block_count，
        // 避免下一轮新任务的重试额度被提前扣减。
        let pure_qa_sess = "sess-pure-qa-reset";
        fs::write(repo.join("edited.rs"), "pub fn edited() -> i32 { 201 }\n").unwrap();
        handle_claude_post_tool_payload(
            &data_dir,
            &json!({
                "session_id": pure_qa_sess,
                "cwd": repo.to_string_lossy(),
                "tool_name": "Edit",
                "tool_input": { "file_path": repo.join("edited.rs").to_string_lossy() }
            }),
        );
        let first_blk = evaluate_agent_stop_gate(
            &runtime,
            pure_qa_sess,
            &repo,
            0,
            false,
            &AgentStopArgs::default(),
        )
        .await;
        assert!(matches!(first_blk, StopGateDecision::Block { .. }));
        assert_eq!(
            crate::hook_state::load_session_state(
                &data_dir,
                pure_qa_sess,
                &info.common_dir_identity
            )
            .block_count,
            1
        );
        // 下一回合无任何 Edit/Bash -> PureQa 放行并归零 block_count 与 last_blocked_fingerprint。
        let pure_allow = evaluate_agent_stop_gate(
            &runtime,
            pure_qa_sess,
            &repo,
            0,
            true,
            &AgentStopArgs::default(),
        )
        .await;
        assert_eq!(
            pure_allow,
            StopGateDecision::Allow {
                stderr_notice: None
            }
        );
        let st_after_pure = crate::hook_state::load_session_state(
            &data_dir,
            pure_qa_sess,
            &info.common_dir_identity,
        );
        assert_eq!(st_after_pure.block_count, 0);
        assert!(st_after_pure.last_blocked_fingerprint.is_none());

        // 8. git-post-commit rebase 标记检测。
        let rebase_dir = info.git_dir.join("rebase-merge");
        fs::create_dir_all(&rebase_dir).unwrap();
        assert!(is_git_in_progress_operation(&info.git_dir));
        fs::remove_dir_all(&rebase_dir).unwrap();
        assert!(!is_git_in_progress_operation(&info.git_dir));

        // 9. Cursor 多根工作区：afterFileEdit 传入第二个根内文件时应定位到第二个根，无 file_path 时回退第一个根。
        let second_repo = dir.path().join("repo-second");
        fs::create_dir_all(second_repo.join("src")).unwrap();
        let edited_in_second = second_repo.join("src/mod.rs");
        fs::write(&edited_in_second, "pub fn m() {}\n").unwrap();
        let multi_root_edit_cwd = extract_cursor_cwd(&json!({
            "workspace_roots": [repo.to_string_lossy(), second_repo.to_string_lossy()],
            "file_path": edited_in_second.to_string_lossy(),
        }));
        assert_eq!(multi_root_edit_cwd, second_repo.join("src"));
        let multi_root_stop_cwd = extract_cursor_cwd(&json!({
            "workspace_roots": [repo.to_string_lossy(), second_repo.to_string_lossy()],
        }));
        assert_eq!(multi_root_stop_cwd, repo);

        // 9b. 回退匹配在父目录尚不存在且存在软链差异（如 macOS /var vs /private/var）时仍应精确命中对应根。
        #[cfg(unix)]
        {
            let symlink_root = dir.path().join("repo-second-link");
            std::os::unix::fs::symlink(&second_repo, &symlink_root).unwrap();
            let missing_file_via_link = symlink_root.join("nonexistent-sub/new.rs");
            let resolved_via_link = extract_cursor_cwd(&json!({
                "workspace_roots": [repo.to_string_lossy(), second_repo.to_string_lossy()],
                "file_path": missing_file_via_link.to_string_lossy(),
            }));
            assert_eq!(resolved_via_link, second_repo);
        }

        server.abort();
    }

    #[test]
    fn read_json_from_reader_enforces_size_limit() {
        let valid = br#"  {"ok": true}  "#;
        assert_eq!(
            read_json_from_reader(&valid[..], 64),
            StdinJsonRead::Parsed(json!({ "ok": true }))
        );
        assert_eq!(
            read_json_from_reader(&b"   "[..], 64),
            StdinJsonRead::EmptyOrInvalid
        );
        assert_eq!(
            read_json_from_reader(&[0xff, 0xfe][..], 64),
            StdinJsonRead::EmptyOrInvalid
        );
        assert_eq!(
            read_json_from_reader(&b"{not json"[..], 64),
            StdinJsonRead::EmptyOrInvalid
        );

        let exact = br#"{"a":1}"#;
        assert_eq!(
            read_json_from_reader(&exact[..], exact.len() as u64),
            StdinJsonRead::Parsed(json!({ "a": 1 }))
        );
        assert_eq!(
            read_json_from_reader(&exact[..], (exact.len() - 1) as u64),
            StdinJsonRead::TooLarge
        );
    }
}
