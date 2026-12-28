use crate::{
    error::{AppError, Result},
    model::*,
    store::Store,
    util::*,
};
use regex::Regex;
use rusqlite::OptionalExtension;
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

/// 跨 Core 与桌面端（如 `skills.rs`）共享的隔离环境变量清单，防止宿主机 IDE/环境污染 Git 子进程。
pub const GIT_STRIPPED_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

pub const MAX_BLOB: usize = 16 * 1024 * 1024;
pub const PREVIEW_BYTES: usize = 192 * 1024;
/// UI 全文 Diff 预览的单侧字节上限（对齐 VS Code / Monaco：常见大源码文件完整传给 DiffEditor，
/// 超出上限时熔断不再截断前部，避免文件后半段改动丢失或误报“无变更”）。
pub const DIFF_PREVIEW_BYTES: usize = 5 * 1024 * 1024;
/// status 条目及其原始路径（路径供指纹与批量 token 复用，避免再查一次 SQLite）。
type StatusEntry = (ChangeEntry, Vec<u8>, Option<Vec<u8>>);

/// Windows 下默认对所有 Git 子进程套 JobObject（超时连带终止子孙进程）；
/// 仅对确定不触发 hook、不联网、不调用外部 diff/pager 驱动的本地只读 plumbing 白名单放行，
/// 只保留 CREATE_NO_WINDOW，省去每条命令约 32ms 的 JobObject 包装开销。
#[cfg_attr(not(windows), allow(dead_code))]
fn is_job_object_exempt_read<S: AsRef<OsStr>>(args: &[S], write: bool) -> bool {
    if write {
        return false;
    }
    let Some(subcommand) = args.first().and_then(|arg| arg.as_ref().to_str()) else {
        return false;
    };
    matches!(
        subcommand,
        "rev-parse"
            | "symbolic-ref"
            | "status"
            | "ls-files"
            | "write-tree"
            | "config"
            | "rev-list"
            | "ls-tree"
            | "cat-file"
            | "hash-object"
            | "for-each-ref"
    )
}

fn index_stat(path: &Path) -> Option<(Option<u128>, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    Some((mtime, meta.len()))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedBranch {
    head: Option<String>,
    branch: Option<String>,
    has_upstream: bool,
    ahead: i32,
    behind: i32,
}

#[derive(Clone)]
pub struct Git {
    pub executable: PathBuf,
    pub version: String,
    index_file: Option<PathBuf>,
}
pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}
pub struct RepoPaths {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub index_path: PathBuf,
}
#[derive(Debug)]
pub struct RawChange {
    pub path: Vec<u8>,
    pub old_path: Option<Vec<u8>>,
    pub change: String,
    pub before_oid: String,
    pub after_oid: String,
    pub before_mode: String,
    pub after_mode: String,
}

#[derive(Debug, Clone)]
pub struct WorkingStatusEntry {
    pub path: Vec<u8>,
    pub old_path: Option<Vec<u8>>,
    pub xy: String,
    pub sub: String,
    pub head_mode: String,
    pub index_mode: String,
    pub worktree_mode: String,
    pub head_oid: String,
    pub conflict: bool,
    pub untracked: bool,
}

fn drain(mut input: impl Read, max: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut all = Vec::new();
    let mut buf = [0; 8192];
    let mut overflow = false;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let take = n.min(max.saturating_sub(all.len()));
        all.extend_from_slice(&buf[..take]);
        overflow |= take < n;
    }
    Ok((all, overflow))
}
fn join_git<T>(handle: thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    handle.join().map_err(|_| {
        AppError::i18n(
            "INTERNAL_ERROR",
            "git.readerThreadError",
            "Git 读取线程异常",
        )
    })?
}

/// 实现依赖 `--path-format=absolute`（Git 2.31+）、`--pathspec-from-file`（2.25+）
/// 与 `git log --stdin`；低于该版本时直接给出明确提示，避免运行期零散失败。
const MIN_GIT_VERSION: (u32, u32) = (2, 31);

fn parse_git_version(raw: &str) -> Option<(u32, u32)> {
    let rest = raw.trim().strip_prefix("git version ")?;
    let version = rest.split_whitespace().next()?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

fn git_version_supported(raw: &str) -> bool {
    parse_git_version(raw).is_some_and(|version| version >= MIN_GIT_VERSION)
}

impl Git {
    pub fn locate(custom: Option<&str>) -> Result<Self> {
        let mut candidates = Vec::new();
        if let Some(path) = custom.filter(|s| !s.is_empty()) {
            candidates.push(PathBuf::from(path));
        } else {
            if let Some(paths) = std::env::var_os("PATH") {
                for p in std::env::split_paths(&paths) {
                    if p.is_absolute() {
                        candidates.push(p.join(if cfg!(windows) { "git.exe" } else { "git" }));
                    }
                }
            }
            if cfg!(windows) {
                for key in ["ProgramFiles", "LOCALAPPDATA"] {
                    if let Some(p) = std::env::var_os(key) {
                        candidates.push(PathBuf::from(p).join("Git/cmd/git.exe"));
                    }
                }
            } else {
                candidates.extend([
                    PathBuf::from("/usr/bin/git"),
                    PathBuf::from("/opt/homebrew/bin/git"),
                    PathBuf::from("/usr/local/bin/git"),
                ]);
            }
        }
        let mut too_old: Option<String> = None;
        for candidate in candidates {
            if !candidate.is_absolute() || !candidate.is_file() {
                continue;
            }
            let git = Self {
                executable: candidate.canonicalize()?,
                version: String::new(),
                index_file: None,
            };
            let probe_dir = if cfg!(windows) {
                std::env::temp_dir()
            } else {
                PathBuf::from("/")
            };
            if let Ok(out) = git.run(&probe_dir, &["--version"], None, false) {
                let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if out.success && version.starts_with("git version ") {
                    if git_version_supported(&version) {
                        return Ok(Self { version, ..git });
                    }
                    too_old.get_or_insert(version);
                }
            }
        }
        if let Some(current) = too_old {
            let required = format!("{}.{}", MIN_GIT_VERSION.0, MIN_GIT_VERSION.1);
            return Err(AppError::i18n(
                "GIT_VERSION_TOO_OLD",
                "git.versionTooOld",
                format!("Git 版本过低（当前 {current}），需要 {required} 或更高版本"),
            )
            .with_params([("current", current), ("required", required)]));
        }
        Err(if custom.is_some() {
            AppError::i18n(
                "GIT_NOT_FOUND",
                "git.customNotFound",
                "指定的 Git 不可用，请重新选择路径或恢复自动检测",
            )
        } else {
            AppError::i18n(
                "GIT_NOT_FOUND",
                "git.systemNotFound",
                "未找到系统 Git，请安装 Git 或选择可执行文件",
            )
        })
    }
    /// 返回绑定到指定索引文件（`GIT_INDEX_FILE`）的克隆实例，仅用于 `pre-commit` 单仓快照捕获。
    pub fn with_index_file(&self, index_file: PathBuf) -> Self {
        // Windows canonicalize() 产生的 verbatim 前缀会让 Git 无法创建索引锁文件，绑定前统一剥离。
        let index_file = PathBuf::from(crate::util::strip_windows_verbatim(
            &index_file.to_string_lossy(),
        ));
        Self {
            executable: self.executable.clone(),
            version: self.version.clone(),
            index_file: Some(index_file),
        }
    }
    pub fn run<S: AsRef<OsStr>>(
        &self,
        cwd: &Path,
        args: &[S],
        input: Option<&[u8]>,
        write: bool,
    ) -> Result<Output> {
        self.run_with_timeout(
            cwd,
            args,
            input,
            write,
            Duration::from_secs(if write { 120 } else { 30 }),
        )
    }
    fn run_with_timeout<S: AsRef<OsStr>>(
        &self,
        cwd: &Path,
        args: &[S],
        input: Option<&[u8]>,
        write: bool,
        timeout: Duration,
    ) -> Result<Output> {
        let mut command = Command::new(&self.executable);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command.current_dir(cwd);
        // check-ignore accepts pathnames, not pathspecs, and rejects literal magic.
        if args
            .first()
            .is_none_or(|a| a.as_ref() != OsStr::new("check-ignore"))
        {
            command.arg("--literal-pathspecs");
        }
        // Browsing an untrusted repository must not run its configured fsmonitor hook.
        command.arg("-c").arg("core.fsmonitor=false");
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Never inherit an IDE's alternate index or repository routing into another repo.
        for key in GIT_STRIPPED_ENV_VARS {
            command.env_remove(key);
        }
        if let Some(ref index_file) = self.index_file {
            command.env("GIT_INDEX_FILE", index_file);
        }
        command
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
            .env("GIT_HTTP_LOW_SPEED_TIME", "60")
            .env("LC_ALL", "C");
        #[cfg(windows)]
        let mut command = {
            use process_wrap::std::{CommandWrap, CreationFlags, JobObject};
            use windows::Win32::System::Threading::CREATE_NO_WINDOW;
            let mut wrapped = CommandWrap::from(command);
            wrapped.wrap(CreationFlags(CREATE_NO_WINDOW));
            if !is_job_object_exempt_read(args, write) {
                wrapped.wrap(JobObject);
            }
            wrapped
        };
        let mut child = command
            .spawn()
            .map_err(|e| AppError::new("REPOSITORY_UNAVAILABLE", e.to_string()))?;
        #[cfg(not(windows))]
        let (stdout, stderr, mut stdin) = (
            child.stdout.take().unwrap(),
            child.stderr.take().unwrap(),
            child.stdin.take().unwrap(),
        );
        #[cfg(windows)]
        let (stdout, stderr, mut stdin) = (
            child.stdout().take().unwrap(),
            child.stderr().take().unwrap(),
            child.stdin().take().unwrap(),
        );
        let out_reader = thread::spawn(move || drain(stdout, 32 * 1024 * 1024));
        let err_reader = thread::spawn(move || drain(stderr, 64 * 1024));
        let data = input.map(|b| b.to_vec());
        let in_writer = thread::spawn(move || {
            if let Some(bytes) = data {
                let _ = stdin.write_all(&bytes);
            }
        });
        let start = Instant::now();
        let status = loop {
            if in_writer.is_finished()
                && out_reader.is_finished()
                && err_reader.is_finished()
                && let Some(status) = child.try_wait()?
            {
                break status;
            }
            if start.elapsed() > timeout {
                // Hooks and transports inherit pipes: terminate the whole group, including
                // descendants that outlive Git, before returning an uncertain write result.
                #[cfg(unix)]
                if let Ok(pid) = i32::try_from(child.id())
                    && pid > 0
                {
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(if write {
                    AppError::i18n(
                        "GIT_TIMEOUT",
                        "git.writeTimeout",
                        "Git 写操作超时，已停止；请核对仓库结果，未自动重试",
                    )
                } else {
                    AppError::i18n("GIT_TIMEOUT", "git.readTimeout", "Git 读取超时")
                });
            }
            // 1ms 轮询：命令多在几十毫秒内结束，粗粒度睡眠会把每条命令的等待拉长，
            // 并行批次里尤其明显。try_wait 是廉价的非阻塞探测，1ms 粒度 CPU 开销可忽略。
            thread::sleep(Duration::from_millis(1));
        };
        let _ = in_writer.join();
        let (stdout, overflow) = out_reader.join().map_err(|_| {
            AppError::i18n("INTERNAL_ERROR", "git.stdoutReadFailed", "输出读取失败")
        })??;
        let (stderr, stderr_overflow) = err_reader.join().map_err(|_| {
            AppError::i18n("INTERNAL_ERROR", "git.stderrReadFailed", "诊断读取失败")
        })??;
        if overflow {
            return Err(AppError::i18n(
                "CONTENT_LIMIT",
                "git.outputLimit",
                "Git 输出超出工程读取限制，请缩小范围",
            ));
        }
        Ok(Output {
            success: status.success(),
            stdout,
            stderr: format!(
                "{}{}",
                String::from_utf8_lossy(&stderr),
                if stderr_overflow {
                    "\n[output truncated]"
                } else {
                    ""
                }
            ),
        })
    }
    pub fn bytes<S: AsRef<OsStr>>(&self, root: &Path, args: &[S]) -> Result<Vec<u8>> {
        let out = self.run(root, args, None, false)?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        Ok(out.stdout)
    }
    pub fn text(&self, root: &Path, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes(root, args)?)
            .trim()
            .into())
    }
    pub fn optional(&self, root: &Path, args: &[&str]) -> Option<String> {
        self.text(root, args).ok().filter(|s| !s.is_empty())
    }
    pub fn head(&self, root: &Path) -> Option<String> {
        self.optional(root, &["rev-parse", "--verify", "HEAD"])
    }
    pub fn branch(&self, root: &Path) -> Option<String> {
        self.optional(root, &["symbolic-ref", "-q", "HEAD"])
    }
    pub fn tree(&self, root: &Path) -> Result<String> {
        self.text(root, &["write-tree"])
    }
    pub fn empty_tree(&self, root: &Path) -> Result<String> {
        let out = self.run(
            root,
            &["hash-object", "-t", "tree", "--stdin"],
            Some(b""),
            false,
        )?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().into())
    }
    pub fn paths(store: &Store, repo: &str) -> Result<RepoPaths> {
        store.db.query_row("SELECT root_path_bytes,git_dir_bytes,common_dir_bytes FROM repositories WHERE id=?1",[repo],|r| {
            let root = PathBuf::from(os(&r.get::<_,Vec<u8>>(0)?));
            let git_dir = PathBuf::from(os(&r.get::<_,Vec<u8>>(1)?));
            let common_dir = PathBuf::from(os(&r.get::<_,Vec<u8>>(2)?));
            let index_path = git_dir.join("index");
            Ok(RepoPaths { root, git_dir, common_dir, index_path })
        }).optional()?.ok_or_else(||AppError::i18n("REPOSITORY_UNAVAILABLE","git.repoNotRegistered","仓库未登记"))
    }
    pub fn identity(&self, root: &Path) -> Result<(RepoPaths, String)> {
        // 五条 rev-parse 信息互相无依赖，合并成一次进程调用，输出按 flag 顺序逐行；
        // --git-path index 兼容 worktree 与 split index，不做 canonicalize（空仓库可能尚无 index 文件）。
        let out = self.bytes(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
                "--show-object-format",
                "--git-path",
                "index",
            ],
        )?;
        let mut lines = out.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        fn path(bytes: &[u8]) -> Result<PathBuf> {
            Ok(PathBuf::from(os(bytes)).canonicalize()?)
        }
        fn missing(field: &str) -> AppError {
            AppError::i18n(
                "GIT_PARSE_ERROR",
                "git.revParseMissing",
                format!("rev-parse 缺少 {field}"),
            )
            .with_params([("field", field)])
        }
        let resolved_root = path(lines.next().ok_or_else(|| missing("toplevel"))?)?;
        let git_dir = path(lines.next().ok_or_else(|| missing("git-dir"))?)?;
        let common_dir = path(lines.next().ok_or_else(|| missing("common-dir"))?)?;
        let format = String::from_utf8_lossy(lines.next().ok_or_else(|| missing("object-format"))?)
            .trim()
            .to_string();
        let index_candidate =
            PathBuf::from(os(lines.next().ok_or_else(|| missing("index-path"))?));
        let index_path = if index_candidate.is_absolute() {
            index_candidate
        } else {
            resolved_root.join(index_candidate)
        };
        Ok((
            RepoPaths {
                root: resolved_root,
                git_dir,
                common_dir,
                index_path,
            },
            format,
        ))
    }
    pub fn validate_identity(&self, store: &Store, repo: &str) -> Result<RepoPaths> {
        let saved = Self::paths(store, repo)?;
        let (current, _) = self.identity(&saved.root)?;
        if saved.root != current.root
            || saved.git_dir != current.git_dir
            || saved.common_dir != current.common_dir
        {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "git.repoIdentityChanged",
                "仓库身份已改变，请重新扫描",
            ));
        }
        Ok(RepoPaths {
            index_path: current.index_path,
            ..saved
        })
    }
    /// 单条 rev-parse 同时复核 HEAD OID 与分支完整引用名；
    /// unborn 分支（尚无提交）时 rev-parse 返回非零，回退读 head/branch。
    fn head_and_branch(&self, root: &Path) -> (Option<String>, Option<String>) {
        if let Ok(out) = self.run(
            root,
            &["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"],
            None,
            false,
        ) && out.success
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let head = lines.next().map(String::from);
            let branch = lines.next().filter(|b| *b != "HEAD").map(String::from);
            return (head, branch);
        }
        (self.head(root), self.branch(root))
    }
    pub fn status(
        &self,
        store: &Store,
        repo: &str,
        session: &str,
        revision: u32,
    ) -> Result<RepositoryStatus> {
        let paths = self.validate_identity(store, repo)?;
        let root = &paths.root;
        let active_index = self.index_file.as_deref().unwrap_or(&paths.index_path);
        for _ in 0..3 {
            let index_before = index_stat(active_index);
            let output = self.bytes(
                root,
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--branch",
                    "--untracked-files=all",
                ],
            )?;
            // 只以 status 自身为界比对 index stat：write-tree 在部分 git 版本（如 2.53）会回写
            // cache-tree 扩展、刷新 index mtime，若把它纳入比对会每轮都判定“期间发生变化”。
            if index_before != index_stat(active_index) {
                continue;
            }
            let (parsed_branch, entries_with_paths) = parse_status_v2(store, repo, &output)?;
            let head = parsed_branch.head;
            let branch = parsed_branch.branch;
            let conflict = entries_with_paths.iter().any(|(e, _, _)| e.conflict);

            // 指纹只回答“这次看到的状态是否还是刚才那份”：变更清单 + HEAD + index tree
            // + 每个条目的 (mtime, len)。不读文件内容——文件内容是否变化由 git 自己的 index
            // 语义、以及写操作时对目标路径的读取来保证，这也是主流 Git 客户端的做法。
            let mut observation = output.clone();
            for (_, raw_path, _) in &entries_with_paths {
                if safe_relative(raw_path).is_err() {
                    continue;
                }
                let target = root.join(os(raw_path));
                if let Ok(meta) = fs::symlink_metadata(&target) {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos());
                    observation.extend_from_slice(format!("{mtime:?}:{}", meta.len()).as_bytes());
                }
            }

            // 第二批：复核 head/branch、write-tree（不缓存，确保 tree 对象真实存在）、
            // 有上游时补取 remote/merge 配置并行执行。
            let (head2, branch2, tree, upstream) = thread::scope(|s| {
                let head_branch = s.spawn(|| self.head_and_branch(root));
                let tree = s.spawn(|| -> Result<Option<String>> {
                    if conflict {
                        Ok(None)
                    } else {
                        self.tree(root).map(Some)
                    }
                });
                let upstream = s.spawn(|| {
                    self.upstream_from_config(
                        root,
                        branch.as_deref(),
                        parsed_branch.has_upstream,
                        parsed_branch.ahead,
                        parsed_branch.behind,
                    )
                });
                let (h2, b2) = head_branch.join().unwrap_or((None, None));
                Ok::<_, AppError>((h2, b2, join_git(tree)?, upstream.join().unwrap_or(None)))
            })?;
            if head != head2 || branch != branch2 {
                continue;
            }
            let entries = entries_with_paths.into_iter().map(|(e, _, _)| e).collect();
            return Ok(RepositoryStatus {
                repo_id: repo.into(),
                revision,
                core_session_id: session.into(),
                branch_name: branch
                    .as_ref()
                    .map(|s| s.trim_start_matches("refs/heads/").to_string())
                    .unwrap_or_else(|| "detached HEAD".into()),
                expected: ExpectedState {
                    head_oid: head,
                    index_tree_oid: tree,
                    branch_ref: branch,
                    fingerprint: digest(&observation),
                },
                index_conflict: conflict,
                upstream,
                entries,
            });
        }
        Err(AppError::i18n(
            "STATE_CHANGED",
            "git.repoChangedDuringRead",
            "读取期间仓库发生变化，请刷新后重试",
        ))
    }

    /// `reset --hard` 会丢弃的已跟踪改动（暂存 + 未暂存，不含未跟踪文件）。
    /// 与 `git diff HEAD --name-only` 一致；冲突条目同样计入。
    /// 统计会被 Hard Reset 丢弃的已跟踪文件。
    /// 用 porcelain=v2 而不是 `diff --name-only HEAD`：后者在 `diff.renames=false`
    /// 时把一次重命名算成“删除 + 新增”两条，和前端 status 的条目数对不上。
    pub fn dirty_tracked(&self, root: &Path) -> Result<Vec<String>> {
        Ok(self.dirty_tracked_snapshot(root)?.0)
    }

    /// 返回 `(待丢弃的已跟踪路径清单, 包含 status 与工作区文件内容哈希的强一致指纹)`，
    /// 供 Hard Reset 计划与执行前复核识别“同数换文件”与“同路径再次编辑”。
    pub fn dirty_tracked_snapshot(&self, root: &Path) -> Result<(Vec<String>, String)> {
        let out = self.run(
            root,
            &["status", "--porcelain=v2", "-z", "--untracked-files=no"],
            None,
            false,
        )?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        let mut paths = Vec::new();
        let mut raw_paths: Vec<Vec<u8>> = Vec::new();
        let mut records = out.stdout.split(|b| *b == 0);
        while let Some(record) = records.next() {
            if record.is_empty() {
                continue;
            }
            match record[0] {
                // 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
                b'1' => {
                    if let Some(path) = record.splitn(9, |b| *b == b' ').nth(8) {
                        paths.push(String::from_utf8_lossy(path).into_owned());
                        raw_paths.push(path.to_vec());
                    }
                }
                // 2 <XY> ... <path>\0<origPath>；原始路径单独占一个 NUL 字段。
                b'2' => {
                    if let Some(path) = record.splitn(10, |b| *b == b' ').nth(9) {
                        paths.push(String::from_utf8_lossy(path).into_owned());
                        raw_paths.push(path.to_vec());
                    }
                    if let Some(orig) = records.next()
                        && !orig.is_empty()
                    {
                        raw_paths.push(orig.to_vec());
                    }
                }
                // u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
                b'u' => {
                    if let Some(path) = record.splitn(11, |b| *b == b' ').nth(10) {
                        paths.push(String::from_utf8_lossy(path).into_owned());
                        raw_paths.push(path.to_vec());
                    }
                }
                _ => {}
            }
        }
        raw_paths.sort();
        raw_paths.dedup();
        let mut observation = out.stdout;
        observation.extend_from_slice(b"\0--DIRTY-WORKTREE--\0");
        for raw_path in &raw_paths {
            observation.extend_from_slice(raw_path);
            observation.push(b'=');
            if safe_relative(raw_path).is_err() {
                observation.extend_from_slice(b"UNSAFE\0");
                continue;
            }
            let full = root.join(os(raw_path));
            match fs::symlink_metadata(&full) {
                Err(_) => observation.extend_from_slice(b"ABSENT\0"),
                Ok(meta) if meta.file_type().is_symlink() => {
                    observation.extend_from_slice(b"SYMLINK:");
                    if let Ok(target) = fs::read_link(&full) {
                        observation.extend_from_slice(&raw(target.as_os_str()));
                    }
                    observation.push(0);
                }
                Ok(meta) if meta.is_dir() => {
                    observation.extend_from_slice(b"DIR\0");
                }
                Ok(meta) if meta.is_file() && meta.len() <= MAX_BLOB as u64 => {
                    match fs::read(&full) {
                        Ok(bytes) => {
                            observation.extend_from_slice(b"FILE:");
                            observation.extend_from_slice(digest(&bytes).as_bytes());
                            observation.push(0);
                        }
                        Err(_) => {
                            let mtime = meta
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map(|d| d.as_nanos());
                            observation.extend_from_slice(
                                format!("UNREADABLE:{}:{mtime:?}\0", meta.len()).as_bytes(),
                            );
                        }
                    }
                }
                Ok(meta) => {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos());
                    observation
                        .extend_from_slice(format!("BIG:{}:{mtime:?}\0", meta.len()).as_bytes());
                }
            }
        }
        Ok((paths, digest(&observation)))
    }

    /// 检查 `git reset --hard <target_commit>` 要写入的目标树路径是否会覆盖或删除磁盘上
    /// 未跟踪或被 `.gitignore` 忽略的文件/符号链接/目录（含同名文件、目录变文件、文件变目录，
    /// 以及大小写不敏感文件系统上的跨大小写冲突与仅改大小写重命名区分）。
    pub fn reset_hard_untracked_conflicts(
        &self,
        root: &Path,
        target_commit: &str,
    ) -> Result<Vec<String>> {
        use std::collections::HashSet;

        fn fold_path(path: &[u8]) -> String {
            String::from_utf8_lossy(path).to_lowercase()
        }

        fn add_ancestors(set: &mut HashSet<Vec<u8>>, folded: &mut HashSet<String>, path: &[u8]) {
            let mut end = path.len();
            while let Some(pos) = path[..end].iter().rposition(|&b| b == b'/') {
                if pos > 0 {
                    let anc = &path[..pos];
                    set.insert(anc.to_vec());
                    folded.insert(fold_path(anc));
                }
                end = pos;
            }
        }

        // 从仓库根逐级校验每一个路径段（目录与叶文件名）是否与磁盘目录项逐字节精确匹配，
        // 用于在大小写不敏感文件系统（macOS/Windows）上准确区分“仅改大小写的已跟踪重命名”与真实未跟踪冲突。
        fn has_exact_disk_path(root: &Path, raw_path: &[u8]) -> bool {
            let mut cur = root.to_path_buf();
            for comp in raw_path.split(|&b| b == b'/') {
                if comp.is_empty() {
                    continue;
                }
                let want = os(comp);
                let Ok(rd) = fs::read_dir(&cur) else {
                    return false;
                };
                let mut found = false;
                for entry in rd.flatten() {
                    if entry.file_name() == want {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return false;
                }
                cur.push(&want);
            }
            true
        }

        let ignore_case = self
            .optional(root, &["config", "--bool", "--get", "core.ignorecase"])
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));

        // 1. 解析目标提交树中的所有文件路径、gitlink（160000 submodule）及其父目录集合（含大小写折叠视图）。
        //    与普通文件不同，git reset --hard 恢复 160000 gitlink 时不会覆盖或删除已有目录，
        //    仅在对应路径（或其父目录段）被普通文件/符号链接占据时冲突。
        let tree_out = self.bytes(root, &["ls-tree", "-r", "-z", target_commit, "--"])?;
        let mut target_files: HashSet<Vec<u8>> = HashSet::new();
        let mut target_files_folded: HashSet<String> = HashSet::new();
        let mut target_gitlinks: HashSet<Vec<u8>> = HashSet::new();
        let mut target_gitlinks_folded: HashSet<String> = HashSet::new();
        let mut target_dirs: HashSet<Vec<u8>> = HashSet::new();
        let mut target_dirs_folded: HashSet<String> = HashSet::new();
        for record in tree_out.split(|b| *b == 0) {
            if record.is_empty() {
                continue;
            }
            if let Some(tab) = record.iter().position(|&b| b == b'\t') {
                let header = &record[..tab];
                let path = &record[tab + 1..];
                if !path.is_empty() {
                    if header.starts_with(b"160000 ") {
                        target_gitlinks.insert(path.to_vec());
                        target_gitlinks_folded.insert(fold_path(path));
                    } else {
                        target_files.insert(path.to_vec());
                        target_files_folded.insert(fold_path(path));
                    }
                    add_ancestors(&mut target_dirs, &mut target_dirs_folded, path);
                }
            }
        }

        // 2. 读取当前索引中的所有已跟踪路径及其父目录集合（含大小写折叠视图）。
        let idx_out = self.bytes(root, &["ls-files", "--cached", "-z"])?;
        let mut index_files: HashSet<Vec<u8>> = HashSet::new();
        let mut index_files_folded: HashSet<String> = HashSet::new();
        let mut index_dirs: HashSet<Vec<u8>> = HashSet::new();
        let mut index_dirs_folded: HashSet<String> = HashSet::new();
        for path in idx_out.split(|b| *b == 0) {
            if !path.is_empty() {
                index_files.insert(path.to_vec());
                index_files_folded.insert(fold_path(path));
                add_ancestors(&mut index_dirs, &mut index_dirs_folded, path);
            }
        }

        let matches_target_file = |p: &[u8]| -> bool {
            target_files.contains(p) || (ignore_case && target_files_folded.contains(&fold_path(p)))
        };
        let matches_target_gitlink = |p: &[u8]| -> bool {
            target_gitlinks.contains(p)
                || (ignore_case && target_gitlinks_folded.contains(&fold_path(p)))
        };
        let matches_target_dir = |p: &[u8]| -> bool {
            target_dirs.contains(p) || (ignore_case && target_dirs_folded.contains(&fold_path(p)))
        };
        let is_tracked_in_index_as_file = |p: &[u8]| -> bool {
            index_files.contains(p)
                || (ignore_case
                    && index_files_folded.contains(&fold_path(p))
                    && !has_exact_disk_path(root, p))
        };
        let is_tracked_in_index_as_dir = |p: &[u8]| -> bool {
            index_dirs.contains(p)
                || (ignore_case
                    && index_dirs_folded.contains(&fold_path(p))
                    && !has_exact_disk_path(root, p))
        };

        let mut conflicts: HashSet<String> = HashSet::new();
        let mut folded_conflicts: HashSet<String> = HashSet::new();
        fn record_conflict(
            conflicts: &mut HashSet<String>,
            folded_conflicts: &mut HashSet<String>,
            ignore_case: bool,
            path_str: String,
        ) {
            if ignore_case {
                if folded_conflicts.insert(path_str.to_lowercase()) {
                    conflicts.insert(path_str);
                }
            } else {
                conflicts.insert(path_str);
            }
        }

        // 3. 扫描所有未跟踪（?）与被忽略（!）路径，检测与目标树文件/目录之间的所有冲突（含跨大小写冲突）。
        let status_out = self.bytes(
            root,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
            ],
        )?;
        let mut records = status_out.split(|b| *b == 0);
        while let Some(record) = records.next() {
            if record.is_empty() {
                continue;
            }
            if record[0] == b'2' {
                // 跳过重命名记录附带的 origPath NUL 字段。
                let _ = records.next();
                continue;
            }
            if !record.starts_with(b"? ") && !record.starts_with(b"! ") {
                continue;
            }
            let raw_entry = &record[2..];
            let trimmed = raw_entry.strip_suffix(b"/").unwrap_or(raw_entry);
            if trimmed.is_empty() {
                continue;
            }
            // 3a. 同路径命中目标树普通文件（含同名未跟踪/忽略文件，或同名未跟踪/忽略目录）。
            if matches_target_file(trimmed) {
                record_conflict(
                    &mut conflicts,
                    &mut folded_conflicts,
                    ignore_case,
                    String::from_utf8_lossy(trimmed).into_owned(),
                );
                continue;
            }
            // 3b. 目标树中的某个普通文件是该未跟踪/忽略路径的严格父目录（目标写入文件会删除整个目录及其内部未跟踪/忽略内容）。
            let mut end = trimmed.len();
            let mut ancestor_hit = false;
            while let Some(pos) = trimmed[..end].iter().rposition(|&b| b == b'/') {
                if pos > 0 && matches_target_file(&trimmed[..pos]) {
                    record_conflict(
                        &mut conflicts,
                        &mut folded_conflicts,
                        ignore_case,
                        String::from_utf8_lossy(trimmed).into_owned(),
                    );
                    ancestor_hit = true;
                    break;
                }
                end = pos;
            }
            if ancestor_hit {
                continue;
            }
            // 3c. 该未跟踪/忽略路径在目标树中需要作为目录或 submodule 目录存在，但磁盘上它不是目录（文件/符号链接挡住创建）。
            if (matches_target_dir(trimmed) || matches_target_gitlink(trimmed))
                && safe_relative(trimmed).is_ok()
                && let Ok(meta) = fs::symlink_metadata(root.join(os(trimmed)))
                && !meta.is_dir()
            {
                record_conflict(
                    &mut conflicts,
                    &mut folded_conflicts,
                    ignore_case,
                    String::from_utf8_lossy(trimmed).into_owned(),
                );
            }
        }

        // 4. 直接探测目标树中“当前索引未跟踪”的每一条路径及其父目录，兜住：
        //    - 未被 git status 报告的空未跟踪目录；
        //    - 被 --ignored=matching 折叠为 `! dir/` 的忽略目录内部具体冲突文件；
        //    - 大小写不敏感文件系统上与目标路径仅大小写不同的未跟踪/忽略文件（优先保留 Step 3 的磁盘拼写不重复计数，
        //      同时放行仅改大小写的已跟踪重命名与类型切换）。
        for path in target_files.iter().chain(target_gitlinks.iter()) {
            let is_gitlink = target_gitlinks.contains(path);
            if index_files.contains(path) || safe_relative(path).is_err() {
                continue;
            }
            // 4a. 检查所有父目录段：若磁盘上存在非目录且不属于当前索引已跟踪路径，会阻止目标目录创建。
            let mut end = path.len();
            while let Some(pos) = path[..end].iter().rposition(|&b| b == b'/') {
                if pos > 0 {
                    let anc = &path[..pos];
                    if !is_tracked_in_index_as_dir(anc)
                        && !is_tracked_in_index_as_file(anc)
                        && let Ok(meta) = fs::symlink_metadata(root.join(os(anc)))
                        && !meta.is_dir()
                    {
                        record_conflict(
                            &mut conflicts,
                            &mut folded_conflicts,
                            ignore_case,
                            String::from_utf8_lossy(anc).into_owned(),
                        );
                    }
                }
                end = pos;
            }
            // 4b. 检查路径本身是否在磁盘上存在。
            if let Ok(meta) = fs::symlink_metadata(root.join(os(path))) {
                if meta.is_dir() {
                    // gitlink（160000 submodule）恢复时保留同名目录，不视为覆盖冲突。
                    if !is_gitlink && !is_tracked_in_index_as_dir(path) {
                        // 目录内若已由步骤 3 报告了具体未跟踪/忽略子文件则不重复噪音；否则报告目录本身。
                        let prefix = format!("{}/", String::from_utf8_lossy(path));
                        let prefix_folded = prefix.to_lowercase();
                        let child_already_reported = conflicts.iter().any(|c| {
                            if ignore_case {
                                c.to_lowercase().starts_with(&prefix_folded)
                            } else {
                                c.starts_with(&prefix)
                            }
                        });
                        if !child_already_reported {
                            record_conflict(
                                &mut conflicts,
                                &mut folded_conflicts,
                                ignore_case,
                                String::from_utf8_lossy(path).into_owned(),
                            );
                        }
                    }
                } else if !is_tracked_in_index_as_file(path) {
                    record_conflict(
                        &mut conflicts,
                        &mut folded_conflicts,
                        ignore_case,
                        String::from_utf8_lossy(path).into_owned(),
                    );
                }
            }
        }

        let mut list: Vec<String> = conflicts.into_iter().collect();
        list.sort();
        Ok(list)
    }
    pub fn upstream(&self, root: &Path) -> Option<Upstream> {
        self.upstream_with_branch(root, self.branch(root))
    }
    /// 当 porcelain=v2 已给出 # branch.upstream 与 # branch.ab 时，
    /// 仅补取 branch.<name>.remote 与 branch.<name>.merge（保持 target_ref 完整 refs/heads/... 语义）。
    fn upstream_from_config(
        &self,
        root: &Path,
        branch: Option<&str>,
        has_upstream: bool,
        ahead: i32,
        behind: i32,
    ) -> Option<Upstream> {
        if !has_upstream {
            return None;
        }
        let name = branch?.strip_prefix("refs/heads/")?.to_string();
        let (remote, target) = thread::scope(|s| {
            let remote = s.spawn(|| {
                self.optional(root, &["config", "--get", &format!("branch.{name}.remote")])
            });
            let target = s.spawn(|| {
                self.optional(root, &["config", "--get", &format!("branch.{name}.merge")])
            });
            (remote.join().unwrap_or(None), target.join().unwrap_or(None))
        });
        Some(Upstream {
            remote: remote?,
            target_ref: target?,
            ahead,
            behind,
        })
    }
    fn upstream_with_branch(&self, root: &Path, branch: Option<String>) -> Option<Upstream> {
        let name = branch?.strip_prefix("refs/heads/")?.to_string();
        // remote/merge/rev-list 互相无依赖，并行。
        let (remote, target, counts) = thread::scope(|s| {
            let remote = s.spawn(|| {
                self.optional(root, &["config", "--get", &format!("branch.{name}.remote")])
            });
            let target = s.spawn(|| {
                self.optional(root, &["config", "--get", &format!("branch.{name}.merge")])
            });
            let counts = s.spawn(|| {
                self.optional(
                    root,
                    &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
                )
                .unwrap_or_default()
            });
            (
                remote.join().unwrap_or(None),
                target.join().unwrap_or(None),
                counts.join().unwrap_or_default(),
            )
        });
        let n: Vec<_> = counts.split_whitespace().collect();
        Some(Upstream {
            remote: remote?,
            target_ref: target?,
            ahead: n.first().and_then(|s| s.parse().ok()).unwrap_or(0),
            behind: n.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
        })
    }
    /// 检查单个工作区路径在给定 `include_untracked` 策略下是否允许作为上下文读取：
    /// - `include_untracked == false`：仅允许已在索引中跟踪（`ls-files --cached`）的路径；
    /// - `include_untracked == true`：允许已跟踪路径或未被 `.gitignore` 忽略的未跟踪路径。
    pub fn is_working_path_eligible(
        &self,
        root: &Path,
        raw_path: &[u8],
        include_untracked: bool,
    ) -> Result<bool> {
        let path_os = os(raw_path);
        let mut args: Vec<&OsStr> = vec![OsStr::new("ls-files"), OsStr::new("--cached")];
        if include_untracked {
            args.push(OsStr::new("--others"));
            args.push(OsStr::new("--exclude-standard"));
        }
        args.push(OsStr::new("-z"));
        args.push(OsStr::new("--"));
        args.push(path_os.as_os_str());
        let out = self.bytes(root, &args)?;
        Ok(out.split(|b| *b == 0).any(|entry| entry == raw_path))
    }
    /// 只读解析 `git status --porcelain=v2 -z --branch`，绝不触发 `write-tree` 或修改 `.git/index`。
    pub fn working_status_v2(
        &self,
        root: &Path,
        include_untracked: bool,
    ) -> Result<(Option<String>, Option<String>, Vec<WorkingStatusEntry>)> {
        let untracked_flag = if include_untracked {
            "--untracked-files=all"
        } else {
            "--untracked-files=no"
        };
        let output = self.bytes(
            root,
            &["status", "--porcelain=v2", "-z", "--branch", untracked_flag],
        )?;
        let parts: Vec<_> = output.split(|b| *b == 0).collect();
        let mut head_oid: Option<String> = None;
        let mut branch_ref: Option<String> = None;
        let mut entries = Vec::new();
        let mut i = 0;
        while i < parts.len() {
            let line = parts[i];
            i += 1;
            if line.is_empty() {
                continue;
            }
            if line[0] == b'#' {
                let header = String::from_utf8_lossy(line);
                if let Some(oid) = header.strip_prefix("# branch.oid ") {
                    let oid = oid.trim();
                    head_oid = if oid.is_empty() || oid == "(initial)" {
                        None
                    } else {
                        Some(oid.to_string())
                    };
                } else if let Some(head_name) = header.strip_prefix("# branch.head ") {
                    let head_name = head_name.trim();
                    branch_ref = if head_name.is_empty() || head_name == "(detached)" {
                        None
                    } else {
                        Some(format!("refs/heads/{head_name}"))
                    };
                }
                continue;
            }
            if line.len() < 3 || line[1] != b' ' {
                return Err(AppError::i18n(
                    "GIT_PARSE_ERROR",
                    "git.invalidStatusRecord",
                    "无效 status 记录",
                ));
            }
            match line[0] {
                b'?' => {
                    entries.push(WorkingStatusEntry {
                        path: line[2..].to_vec(),
                        old_path: None,
                        xy: "??".to_string(),
                        sub: "N...".to_string(),
                        head_mode: "000000".to_string(),
                        index_mode: "000000".to_string(),
                        worktree_mode: "000000".to_string(),
                        head_oid: String::new(),
                        conflict: false,
                        untracked: true,
                    });
                }
                b'!' => {}
                b'1' | b'2' => {
                    let count = if line[0] == b'1' { 9 } else { 10 };
                    let fields: Vec<_> = line.splitn(count, |b| *b == b' ').collect();
                    if fields.len() != count {
                        return Err(AppError::i18n(
                            "GIT_PARSE_ERROR",
                            "git.invalidStatusRecord",
                            "无效 status 记录",
                        ));
                    }
                    let xy = std::str::from_utf8(fields[1])
                        .map_err(|_| {
                            AppError::i18n("GIT_PARSE_ERROR", "git.invalidStatusCode", "无效状态码")
                        })?
                        .to_string();
                    let sub = String::from_utf8_lossy(fields[2]).into_owned();
                    let head_mode = String::from_utf8_lossy(fields[3]).into_owned();
                    let index_mode = String::from_utf8_lossy(fields[4]).into_owned();
                    let worktree_mode = String::from_utf8_lossy(fields[5]).into_owned();
                    let h_oid = String::from_utf8_lossy(fields[6]).into_owned();
                    let old_path = if line[0] == b'2' {
                        let p = parts.get(i).ok_or_else(|| {
                            AppError::i18n(
                                "GIT_PARSE_ERROR",
                                "git.missingRenamePath",
                                "缺失重命名路径",
                            )
                        })?;
                        i += 1;
                        Some(p.to_vec())
                    } else {
                        None
                    };
                    entries.push(WorkingStatusEntry {
                        path: fields[count - 1].to_vec(),
                        old_path,
                        xy,
                        sub,
                        head_mode,
                        index_mode,
                        worktree_mode,
                        head_oid: h_oid,
                        conflict: false,
                        untracked: false,
                    });
                }
                b'u' => {
                    let fields: Vec<_> = line.splitn(11, |b| *b == b' ').collect();
                    if fields.len() != 11 {
                        return Err(AppError::i18n(
                            "GIT_PARSE_ERROR",
                            "git.invalidStatusRecord",
                            "无效 status 记录",
                        ));
                    }
                    entries.push(WorkingStatusEntry {
                        path: fields[10].to_vec(),
                        old_path: None,
                        xy: String::from_utf8_lossy(fields[1]).into_owned(),
                        sub: String::from_utf8_lossy(fields[2]).into_owned(),
                        head_mode: "000000".to_string(),
                        index_mode: "000000".to_string(),
                        worktree_mode: "000000".to_string(),
                        head_oid: String::new(),
                        conflict: true,
                        untracked: false,
                    });
                }
                _ => {
                    return Err(AppError::i18n(
                        "GIT_PARSE_ERROR",
                        "git.unsupportedStatusRecord",
                        "不支持的 Git 状态记录",
                    ));
                }
            }
        }
        Ok((head_oid, branch_ref, entries))
    }

    /// 校验并解析外部传入的提交引用（防选项注入：拒绝前导 `-`、空白与控制字符）。
    pub fn resolve_commit_oid(&self, root: &Path, rev_expr: &str) -> Result<String> {
        let trimmed = rev_expr.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('-')
            || trimmed.contains('\0')
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(AppError::i18n(
                "INVALID_ARGUMENT",
                "snapshot.invalidBaseRef",
                "无效的对比基准引用",
            ));
        }
        self.text(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{trimmed}^{{commit}}"),
            ],
        )
    }

    /// 计算三点范围对比基准 `git merge-base <base_ref> <head_oid>`。
    pub fn merge_base(&self, root: &Path, base_ref: &str, head_oid: &str) -> Result<String> {
        let base_commit = self.resolve_commit_oid(root, base_ref)?;
        valid_oid(head_oid)?;
        self.text(root, &["merge-base", &base_commit, head_oid])
    }

    pub fn changes(&self, root: &Path, base: &str, target: &str) -> Result<Vec<RawChange>> {
        valid_oid(base)?;
        valid_oid(target)?;
        parse_raw_diff(&self.bytes(
            root,
            &[
                "diff",
                "--raw",
                "-z",
                "--no-abbrev",
                "--find-renames",
                "--no-ext-diff",
                "--no-textconv",
                base,
                target,
                "--",
            ],
        )?)
    }
    pub fn object(
        &self,
        store: &Store,
        root: &Path,
        oid: &str,
        mode: &str,
        persist: bool,
    ) -> Result<Content> {
        if mode == "000000" || oid.bytes().all(|c| c == b'0') {
            return Ok(Content::absent());
        }
        valid_oid(oid)?;
        if mode == "160000" {
            return Ok(Content {
                kind: "gitlink".into(),
                git_oid: Some(oid.into()),
                mode: mode.into(),
                ..Content::absent()
            });
        }
        let size: usize = self
            .text(root, &["cat-file", "-s", oid])?
            .parse()
            .map_err(|_| {
                AppError::i18n(
                    "SNAPSHOT_INCOMPLETE",
                    "git.invalidObjectSize",
                    "无效对象大小",
                )
            })?;
        if size > MAX_BLOB {
            return Err(AppError::i18n(
                "CONTENT_LIMIT",
                "git.objectTooLarge",
                format!(
                    "对象大小 {size} 字节，超过当前工程限制 {} 字节；未生成不完整快照",
                    MAX_BLOB
                ),
            )
            .with_params([("size", size.to_string()), ("limit", MAX_BLOB.to_string())]));
        }
        let bytes = self.bytes(root, &["cat-file", "blob", oid])?;
        if bytes.len() != size {
            return Err(AppError::i18n(
                "SNAPSHOT_INCOMPLETE",
                "git.objectLengthMismatch",
                "对象长度不匹配",
            ));
        }
        if persist {
            store.put_blob(&bytes, Some(oid.into()), mode)
        } else {
            Ok(preview(&bytes, Some(oid.into()), mode))
        }
    }
    /// Batch-read raw blob bytes up to `max_bytes` directly from Git object store via
    /// `git cat-file --batch-check` + `git cat-file --batch`, strictly rejecting symlinks/submodules
    /// and isolating single-object read failures so healthy blobs in the batch still succeed.
    /// Results align by index with `items` (`(oid, mode)`).
    pub fn read_blobs_batch(
        &self,
        root: &Path,
        items: &[(String, String)],
        max_bytes: usize,
    ) -> Result<Vec<std::result::Result<Vec<u8>, &'static str>>> {
        let effective_limit = max_bytes.min(MAX_BLOB);
        let mut unique: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut bytes_by_oid: HashMap<String, Vec<u8>> = HashMap::new();
        let mut error_by_oid: HashMap<String, &'static str> = HashMap::new();

        for (oid, mode) in items {
            if mode == "000000"
                || oid.bytes().all(|c| c == b'0')
                || mode == "120000"
                || mode == "160000"
                || mode == "040000"
            {
                continue;
            }
            if valid_oid(oid).is_err() {
                error_by_oid.insert(oid.clone(), "read_failed");
                continue;
            }
            if seen.insert(oid.clone()) {
                unique.push(oid.clone());
            }
        }

        if !unique.is_empty() {
            let mut sizes: HashMap<String, usize> = HashMap::new();
            self.batch_check_group_isolated(
                root,
                &unique,
                effective_limit,
                &mut sizes,
                &mut error_by_oid,
            );

            let readable: Vec<String> = unique
                .into_iter()
                .filter(|oid| sizes.contains_key(oid))
                .collect();
            const CHUNK_BYTES: usize = 24 * 1024 * 1024;
            const CHUNK_OBJS: usize = 1000;
            let mut start = 0;
            while start < readable.len() {
                let (mut end, mut acc) = (start, 0usize);
                while end < readable.len() && end - start < CHUNK_OBJS {
                    let Some(&size) = sizes.get(&readable[end]) else {
                        break;
                    };
                    if end > start && acc + size > CHUNK_BYTES {
                        break;
                    }
                    acc += size;
                    end += 1;
                }
                let group = &readable[start..end];
                if group.is_empty() {
                    break;
                }
                self.read_blob_group_isolated(
                    root,
                    group,
                    effective_limit,
                    &mut bytes_by_oid,
                    &mut error_by_oid,
                );
                start = end;
            }
        }

        let mut results = Vec::with_capacity(items.len());
        for (oid, mode) in items {
            if mode == "000000" || oid.bytes().all(|c| c == b'0') {
                results.push(Err("missing"));
            } else if mode == "120000" {
                results.push(Err("symlink"));
            } else if mode == "160000" || mode == "040000" {
                results.push(Err("not_regular"));
            } else if let Some(bytes) = bytes_by_oid.get(oid) {
                results.push(Ok(bytes.clone()));
            } else if let Some(&reason) = error_by_oid.get(oid) {
                results.push(Err(reason));
            } else {
                results.push(Err("read_failed"));
            }
        }
        Ok(results)
    }

    fn batch_check_group_isolated(
        &self,
        root: &Path,
        group: &[String],
        effective_limit: usize,
        sizes: &mut HashMap<String, usize>,
        error_by_oid: &mut HashMap<String, &'static str>,
    ) {
        if group.is_empty() {
            return;
        }
        let input = group.join("\n") + "\n";
        let ok_out = self
            .run(
                root,
                &["cat-file", "--batch-check"],
                Some(input.as_bytes()),
                false,
            )
            .ok()
            .filter(|out| out.success);
        let Some(out) = ok_out else {
            if group.len() == 1 {
                error_by_oid.insert(group[0].clone(), "read_failed");
            } else {
                let mid = group.len() / 2;
                self.batch_check_group_isolated(
                    root,
                    &group[..mid],
                    effective_limit,
                    sizes,
                    error_by_oid,
                );
                self.batch_check_group_isolated(
                    root,
                    &group[mid..],
                    effective_limit,
                    sizes,
                    error_by_oid,
                );
            }
            return;
        };
        let mut parsed_count = 0usize;
        let mut group_sizes = HashMap::new();
        let mut group_errors = HashMap::new();
        for line in out.stdout.split(|c| *c == b'\n') {
            if line.is_empty() {
                continue;
            }
            parsed_count += 1;
            let text = String::from_utf8_lossy(line);
            let mut parts = text.split(' ');
            let oid = parts.next().unwrap_or_default();
            let kind = parts.next().unwrap_or_default();
            if kind == "missing" {
                group_errors.insert(oid.to_string(), "missing");
                continue;
            }
            if kind != "blob" {
                group_errors.insert(oid.to_string(), "not_regular");
                continue;
            }
            let Ok(size) = parts.next().unwrap_or_default().parse::<usize>() else {
                group_errors.insert(oid.to_string(), "read_failed");
                continue;
            };
            if size > effective_limit {
                group_errors.insert(oid.to_string(), "size_limit");
                continue;
            }
            group_sizes.insert(oid.to_string(), size);
        }
        if parsed_count != group.len() {
            if group.len() == 1 {
                error_by_oid.insert(group[0].clone(), "read_failed");
            } else {
                let mid = group.len() / 2;
                self.batch_check_group_isolated(
                    root,
                    &group[..mid],
                    effective_limit,
                    sizes,
                    error_by_oid,
                );
                self.batch_check_group_isolated(
                    root,
                    &group[mid..],
                    effective_limit,
                    sizes,
                    error_by_oid,
                );
            }
            return;
        }
        sizes.extend(group_sizes);
        error_by_oid.extend(group_errors);
    }

    fn read_blob_chunk_raw(
        &self,
        root: &Path,
        group: &[String],
        effective_limit: usize,
    ) -> Result<BlobChunkOutcome> {
        let input = group.join("\n") + "\n";
        let out = self.run(
            root,
            &["cat-file", "--batch"],
            Some(input.as_bytes()),
            false,
        )?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        let mut chunk_bytes = HashMap::with_capacity(group.len());
        let mut chunk_errors = HashMap::new();
        let mut cursor = 0usize;
        for oid in group {
            let nl = out.stdout[cursor..]
                .iter()
                .position(|c| *c == b'\n')
                .map(|p| cursor + p)
                .ok_or_else(|| {
                    AppError::i18n(
                        "GIT_PARSE_ERROR",
                        "git.batchOutputTruncated",
                        "batch 输出截断",
                    )
                })?;
            let header = String::from_utf8_lossy(&out.stdout[cursor..nl]);
            let mut parts = header.split(' ');
            let h_oid = parts.next().unwrap_or_default();
            let h_type = parts.next().unwrap_or_default();
            if h_oid == oid && h_type == "missing" {
                chunk_errors.insert(oid.clone(), "missing");
                cursor = nl + 1;
                continue;
            }
            let h_size: usize = parts.next().unwrap_or_default().parse().map_err(|_| {
                AppError::i18n("GIT_PARSE_ERROR", "git.invalidObjectSize", "无效对象大小")
            })?;
            if h_oid != oid {
                return Err(AppError::i18n(
                    "SNAPSHOT_INCOMPLETE",
                    "git.batchObjectMismatch",
                    "batch 对象不匹配",
                ));
            }
            let body = nl + 1;
            let end_body = body.checked_add(h_size).ok_or_else(|| {
                AppError::i18n(
                    "GIT_PARSE_ERROR",
                    "git.batchContentTruncated",
                    "batch 内容截断",
                )
            })?;
            if end_body >= out.stdout.len() || out.stdout[end_body] != b'\n' {
                return Err(AppError::i18n(
                    "GIT_PARSE_ERROR",
                    "git.batchContentTruncated",
                    "batch 内容截断",
                ));
            }
            if h_type != "blob" {
                chunk_errors.insert(oid.clone(), "not_regular");
            } else if h_size > effective_limit {
                chunk_errors.insert(oid.clone(), "size_limit");
            } else {
                chunk_bytes.insert(oid.clone(), out.stdout[body..end_body].to_vec());
            }
            cursor = end_body + 1;
        }
        Ok(BlobChunkOutcome {
            bytes: chunk_bytes,
            errors: chunk_errors,
        })
    }

    fn read_blob_group_isolated(
        &self,
        root: &Path,
        group: &[String],
        effective_limit: usize,
        bytes_by_oid: &mut HashMap<String, Vec<u8>>,
        error_by_oid: &mut HashMap<String, &'static str>,
    ) {
        if group.is_empty() {
            return;
        }
        match self.read_blob_chunk_raw(root, group, effective_limit) {
            Ok(outcome) => {
                bytes_by_oid.extend(outcome.bytes);
                error_by_oid.extend(outcome.errors);
            }
            Err(_) => {
                if group.len() == 1 {
                    error_by_oid.insert(group[0].clone(), "read_failed");
                } else {
                    let mid = group.len() / 2;
                    self.read_blob_group_isolated(
                        root,
                        &group[..mid],
                        effective_limit,
                        bytes_by_oid,
                        error_by_oid,
                    );
                    self.read_blob_group_isolated(
                        root,
                        &group[mid..],
                        effective_limit,
                        bytes_by_oid,
                        error_by_oid,
                    );
                }
            }
        }
    }
    /// Fetch many blobs through `git cat-file --batch` instead of two processes per
    /// object. Items are (oid, mode); results align by index and match `object(persist=true)`.
    pub fn objects_batch(
        &self,
        store: &Store,
        root: &Path,
        items: &[(String, String)],
    ) -> Result<Vec<Content>> {
        let mut unique: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (oid, mode) in items {
            if mode == "000000" || oid.bytes().all(|c| c == b'0') || mode == "160000" {
                continue;
            }
            valid_oid(oid)?;
            if seen.insert(oid.clone()) {
                unique.push(oid.clone());
            }
        }
        let mut bytes_by_oid: HashMap<String, Vec<u8>> = HashMap::new();
        if !unique.is_empty() {
            let input = unique.join("\n") + "\n";
            let out = self.run(
                root,
                &["cat-file", "--batch-check"],
                Some(input.as_bytes()),
                false,
            )?;
            if !out.success {
                return Err(git_error(&out.stderr));
            }
            let mut sizes: HashMap<String, usize> = HashMap::new();
            for line in out.stdout.split(|c| *c == b'\n') {
                if line.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(line);
                let mut parts = text.split(' ');
                let oid = parts.next().unwrap_or_default();
                let kind = parts.next().unwrap_or_default();
                let size: usize = parts.next().unwrap_or_default().parse().map_err(|_| {
                    AppError::i18n("GIT_PARSE_ERROR", "git.invalidObjectSize", "无效对象大小")
                })?;
                if kind != "blob" {
                    return Err(AppError::i18n(
                        "SNAPSHOT_INCOMPLETE",
                        "git.objectNotBlob",
                        "对象不是 blob",
                    ));
                }
                if size > MAX_BLOB {
                    return Err(AppError::i18n(
                        "CONTENT_LIMIT",
                        "git.objectTooLarge",
                        format!(
                            "对象大小 {size} 字节，超过当前工程限制 {MAX_BLOB} 字节；未生成不完整快照"
                        ),
                    )
                    .with_params([("size", size.to_string()), ("limit", MAX_BLOB.to_string())]));
                }
                sizes.insert(oid.to_string(), size);
            }
            // Keep each chunk's output under the 32 MiB stdout drain limit (content + headers).
            const CHUNK_BYTES: usize = 24 * 1024 * 1024;
            const CHUNK_OBJS: usize = 1000;
            let mut start = 0;
            while start < unique.len() {
                let (mut end, mut acc) = (start, 0usize);
                while end < unique.len() && end - start < CHUNK_OBJS {
                    let size = *sizes.get(&unique[end]).ok_or_else(|| {
                        AppError::i18n(
                            "GIT_PARSE_ERROR",
                            "git.batchOutputTruncated",
                            "batch 输出截断",
                        )
                    })?;
                    if end > start && acc + size > CHUNK_BYTES {
                        break;
                    }
                    acc += size;
                    end += 1;
                }
                let group = &unique[start..end];
                let input = group.join("\n") + "\n";
                let out = self.run(
                    root,
                    &["cat-file", "--batch"],
                    Some(input.as_bytes()),
                    false,
                )?;
                if !out.success {
                    return Err(git_error(&out.stderr));
                }
                let mut cursor = 0usize;
                for oid in group {
                    let nl = out.stdout[cursor..]
                        .iter()
                        .position(|c| *c == b'\n')
                        .map(|p| cursor + p)
                        .ok_or_else(|| {
                            AppError::i18n(
                                "GIT_PARSE_ERROR",
                                "git.batchOutputTruncated",
                                "batch 输出截断",
                            )
                        })?;
                    let header = String::from_utf8_lossy(&out.stdout[cursor..nl]);
                    let mut parts = header.split(' ');
                    let h_oid = parts.next().unwrap_or_default();
                    let h_type = parts.next().unwrap_or_default();
                    let h_size: usize = parts.next().unwrap_or_default().parse().map_err(|_| {
                        AppError::i18n("GIT_PARSE_ERROR", "git.invalidObjectSize", "无效对象大小")
                    })?;
                    if h_oid != oid || h_type != "blob" {
                        return Err(AppError::i18n(
                            "SNAPSHOT_INCOMPLETE",
                            "git.batchObjectMismatch",
                            "batch 对象不匹配",
                        ));
                    }
                    let body = nl + 1;
                    let end_body = body + h_size;
                    if end_body >= out.stdout.len() || out.stdout[end_body] != b'\n' {
                        return Err(AppError::i18n(
                            "GIT_PARSE_ERROR",
                            "git.batchContentTruncated",
                            "batch 内容截断",
                        ));
                    }
                    bytes_by_oid.insert(oid.clone(), out.stdout[body..end_body].to_vec());
                    cursor = end_body + 1;
                }
                start = end;
            }
        }
        let mut result = Vec::with_capacity(items.len());
        for (oid, mode) in items {
            if mode == "000000" || oid.bytes().all(|c| c == b'0') {
                result.push(Content::absent());
            } else if mode == "160000" {
                result.push(Content {
                    kind: "gitlink".into(),
                    git_oid: Some(oid.clone()),
                    mode: mode.clone(),
                    ..Content::absent()
                });
            } else {
                let bytes = bytes_by_oid.get(oid).ok_or_else(|| {
                    AppError::i18n("SNAPSHOT_INCOMPLETE", "git.objectNotRead", "对象未读取")
                })?;
                result.push(store.put_blob(bytes, Some(oid.clone()), mode)?);
            }
        }
        Ok(result)
    }
    /// 一次性读取整棵提交树的 `(path -> (oid, mode))` 映射，避免对多文件逐个调用 `git ls-tree`。
    pub fn tree_entries(
        &self,
        root: &Path,
        tree: &str,
    ) -> Result<HashMap<Vec<u8>, (String, String)>> {
        valid_oid(tree)?;
        let bytes = self.bytes(root, &["ls-tree", "-r", "-z", tree, "--"])?;
        Ok(parse_ls_tree_z(&bytes))
    }
    /// 仅针对指定路径集合读取提交树条目，避免大仓库 `context.search` 命中少量文件时遍历整棵树。
    pub fn tree_entries_for_paths(
        &self,
        root: &Path,
        tree: &str,
        paths: &[Vec<u8>],
    ) -> Result<HashMap<Vec<u8>, (String, String)>> {
        valid_oid(tree)?;
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut args: Vec<OsString> = vec![
            "ls-tree".into(),
            "-r".into(),
            "-z".into(),
            tree.into(),
            "--".into(),
        ];
        for path in paths {
            safe_relative(path)?;
            args.push(os(path));
        }
        let bytes = self.bytes(root, &args)?;
        Ok(parse_ls_tree_z(&bytes))
    }
    /// 读取指定路径集合的提交树条目并保留非 blob 类型（gitlink/commit、tree 目录等），
    /// 以便调用方精确区分 `not_regular`、`symlink` 与 `missing`。
    pub fn tree_entries_all_for_paths(
        &self,
        root: &Path,
        tree: &str,
        paths: &[Vec<u8>],
    ) -> Result<HashMap<Vec<u8>, (String, String, String)>> {
        valid_oid(tree)?;
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut args: Vec<OsString> = vec![
            "ls-tree".into(),
            "-r".into(),
            "-t".into(),
            "-z".into(),
            tree.into(),
            "--".into(),
        ];
        for path in paths {
            safe_relative(path)?;
            args.push(os(path));
        }
        let bytes = self.bytes(root, &args)?;
        Ok(parse_ls_tree_z_all(&bytes))
    }
    /// 在冻结提交树上通过 `git grep -l -I -z -F -i` 多线程检索包含字面量 `query` 的文件路径列表。
    /// 只返回路径名不输出行内容，避免超常见关键词触发 32 MiB stdout 上限，也不受 500 文件截断限制。
    pub fn grep_tree_files(
        &self,
        root: &Path,
        tree: &str,
        query: &str,
        pathspecs: &[String],
    ) -> Result<Vec<Vec<u8>>> {
        valid_oid(tree)?;
        let mut args: Vec<OsString> = vec![
            "grep".into(),
            "-l".into(),
            "-I".into(),
            "-z".into(),
            "-F".into(),
            "-i".into(),
            "-e".into(),
            OsString::from(query),
            OsString::from(tree),
            "--".into(),
        ];
        for spec in pathspecs {
            args.push(OsString::from(spec));
        }
        let out = self.run(root, &args, None, false)?;
        if !out.success {
            // git grep 未命中任何文件时退出码为 1 且 stderr 为空，属于正常空结果。
            if out.stdout.is_empty() && out.stderr.trim().is_empty() {
                return Ok(Vec::new());
            }
            return Err(git_error(&out.stderr));
        }
        let prefix = format!("{tree}:");
        let prefix_bytes = prefix.as_bytes();
        let mut matched = Vec::new();
        for record in out.stdout.split(|b| *b == 0) {
            if record.is_empty() {
                continue;
            }
            if let Some(rel) = record.strip_prefix(prefix_bytes)
                && !rel.is_empty()
            {
                matched.push(rel.to_vec());
            }
        }
        Ok(matched)
    }
    /// 批量读取提交树中多个 blob 的文本预览（不落盘），跳过超出预览上限、非 blob 或二进制条目。
    pub fn objects_batch_preview(
        &self,
        root: &Path,
        items: &[(String, String)],
    ) -> Result<Vec<Option<Content>>> {
        let mut unique: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (oid, mode) in items {
            if mode == "000000" || oid.bytes().all(|c| c == b'0') || mode == "160000" {
                continue;
            }
            valid_oid(oid)?;
            if seen.insert(oid.clone()) {
                unique.push(oid.clone());
            }
        }
        let mut bytes_by_oid: HashMap<String, Vec<u8>> = HashMap::new();
        if !unique.is_empty() {
            let input = unique.join("\n") + "\n";
            let out = self.run(
                root,
                &["cat-file", "--batch-check"],
                Some(input.as_bytes()),
                false,
            )?;
            if !out.success {
                return Err(git_error(&out.stderr));
            }
            let mut sizes: HashMap<String, usize> = HashMap::new();
            for line in out.stdout.split(|c| *c == b'\n') {
                if line.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(line);
                let mut parts = text.split(' ');
                let oid = parts.next().unwrap_or_default();
                let kind = parts.next().unwrap_or_default();
                let Ok(size) = parts.next().unwrap_or_default().parse::<usize>() else {
                    continue;
                };
                if kind == "blob" && size <= PREVIEW_BYTES {
                    sizes.insert(oid.to_string(), size);
                }
            }
            let readable: Vec<String> = unique
                .into_iter()
                .filter(|oid| sizes.contains_key(oid))
                .collect();
            const CHUNK_BYTES: usize = 24 * 1024 * 1024;
            const CHUNK_OBJS: usize = 1000;
            let mut start = 0;
            while start < readable.len() {
                let (mut end, mut acc) = (start, 0usize);
                while end < readable.len() && end - start < CHUNK_OBJS {
                    let Some(&size) = sizes.get(&readable[end]) else {
                        break;
                    };
                    if end > start && acc + size > CHUNK_BYTES {
                        break;
                    }
                    acc += size;
                    end += 1;
                }
                let group = &readable[start..end];
                if group.is_empty() {
                    break;
                }
                let input = group.join("\n") + "\n";
                let out = self.run(
                    root,
                    &["cat-file", "--batch"],
                    Some(input.as_bytes()),
                    false,
                )?;
                if !out.success {
                    return Err(git_error(&out.stderr));
                }
                let mut cursor = 0usize;
                for oid in group {
                    let nl = out.stdout[cursor..]
                        .iter()
                        .position(|c| *c == b'\n')
                        .map(|p| cursor + p)
                        .ok_or_else(|| {
                            AppError::i18n(
                                "GIT_PARSE_ERROR",
                                "git.batchOutputTruncated",
                                "batch 输出截断",
                            )
                        })?;
                    let header = String::from_utf8_lossy(&out.stdout[cursor..nl]);
                    let mut parts = header.split(' ');
                    let h_oid = parts.next().unwrap_or_default();
                    let h_type = parts.next().unwrap_or_default();
                    let h_size: usize = parts.next().unwrap_or_default().parse().map_err(|_| {
                        AppError::i18n("GIT_PARSE_ERROR", "git.invalidObjectSize", "无效对象大小")
                    })?;
                    if h_oid != oid || h_type != "blob" {
                        return Err(AppError::i18n(
                            "SNAPSHOT_INCOMPLETE",
                            "git.batchObjectMismatch",
                            "batch 对象不匹配",
                        ));
                    }
                    let body = nl + 1;
                    let end_body = body + h_size;
                    if end_body >= out.stdout.len() || out.stdout[end_body] != b'\n' {
                        return Err(AppError::i18n(
                            "GIT_PARSE_ERROR",
                            "git.batchContentTruncated",
                            "batch 内容截断",
                        ));
                    }
                    bytes_by_oid.insert(oid.clone(), out.stdout[body..end_body].to_vec());
                    cursor = end_body + 1;
                }
                start = end;
            }
        }
        let mut result = Vec::with_capacity(items.len());
        for (oid, mode) in items {
            if let Some(bytes) = bytes_by_oid.get(oid) {
                let content = preview(bytes, Some(oid.clone()), mode);
                if content.binary || content.truncated {
                    result.push(None);
                } else {
                    result.push(Some(content));
                }
            } else {
                result.push(None);
            }
        }
        Ok(result)
    }
    pub fn tree_file(
        &self,
        store: &Store,
        root: &Path,
        tree: &str,
        path: &[u8],
    ) -> Result<Content> {
        self.tree_file_with_persist(store, root, tree, path, false)
    }
    pub fn tree_file_persisted(
        &self,
        store: &Store,
        root: &Path,
        tree: &str,
        path: &[u8],
    ) -> Result<Content> {
        self.tree_file_with_persist(store, root, tree, path, true)
    }
    fn tree_file_with_persist(
        &self,
        store: &Store,
        root: &Path,
        tree: &str,
        path: &[u8],
        persist: bool,
    ) -> Result<Content> {
        valid_oid(tree)?;
        safe_relative(path)?;
        let args = [
            OsString::from("ls-tree"),
            "-z".into(),
            tree.into(),
            "--".into(),
            os(path),
        ];
        let bytes = self.bytes(root, &args)?;
        let Some(tab) = bytes.iter().position(|c| *c == b'\t') else {
            return Ok(Content::absent());
        };
        let meta = String::from_utf8_lossy(&bytes[..tab]);
        let fields: Vec<_> = meta.split(' ').collect();
        if fields.len() != 3 {
            return Err(AppError::i18n(
                "GIT_PARSE_ERROR",
                "git.invalidTreeRecord",
                "无效 tree 记录",
            ));
        }
        self.object(store, root, fields[2], fields[0], persist)
    }
    /// Reads a working-tree file without executing any Git command, so it also
    /// works when no Git executable was found.
    pub fn working_file(root: &Path, path: &[u8]) -> Result<Content> {
        let Some((bytes, mode)) = Self::working_file_raw(root, path)? else {
            return Ok(Content::absent());
        };
        Ok(preview(&bytes, None, &mode))
    }
    pub fn working_file_persisted(store: &Store, root: &Path, path: &[u8]) -> Result<Content> {
        let Some((bytes, mode)) = Self::working_file_raw(root, path)? else {
            return Ok(Content::absent());
        };
        store.put_blob(&bytes, None, &mode)
    }
    fn working_file_diff_preview(root: &Path, path: &[u8]) -> Result<Content> {
        let target = checked_path(root, path)?;
        let meta = match fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Content::absent()),
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            let bytes = raw(link_beneath(root, path)?.as_os_str());
            return Ok(diff_preview(&bytes, None, "120000"));
        }
        if !meta.is_file() {
            return Err(AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "git.entryNotRegularFile",
                "该条目不是普通文件",
            ));
        }
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            }
        };
        #[cfg(not(unix))]
        let mode = "100644";
        if meta.len() > DIFF_PREVIEW_BYTES as u64 {
            return Ok(diff_preview_too_large(meta.len(), None, mode));
        }
        let bytes = read_beneath(root, path, DIFF_PREVIEW_BYTES)?;
        let after = fs::symlink_metadata(&target)?;
        if after.file_type().is_symlink()
            || meta.modified().ok() != after.modified().ok()
            || meta.len() != after.len()
        {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "git.fileChangedDuringRead",
                "文件读取期间发生变化",
            ));
        }
        Ok(diff_preview(&bytes, None, mode))
    }
    fn working_file_raw(root: &Path, path: &[u8]) -> Result<Option<(Vec<u8>, String)>> {
        let target = checked_path(root, path)?;
        let meta = match fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            return Ok(Some((
                raw(link_beneath(root, path)?.as_os_str()),
                "120000".into(),
            )));
        }
        if !meta.is_file() {
            return Err(AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "git.entryNotRegularFile",
                "该条目不是普通文件",
            ));
        }
        if meta.len() > MAX_BLOB as u64 {
            return Err(AppError::i18n(
                "CONTENT_LIMIT",
                "storage.fileExceedsReadLimit",
                "文件超过当前读取限制",
            ));
        }
        let bytes = read_beneath(root, path, MAX_BLOB)?;
        let after = fs::symlink_metadata(&target)?;
        if after.file_type().is_symlink()
            || meta.modified().ok() != after.modified().ok()
            || meta.len() != after.len()
        {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "git.fileChangedDuringRead",
                "文件读取期间发生变化",
            ));
        }
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            }
        };
        #[cfg(not(unix))]
        let mode = "100644";
        Ok(Some((bytes, mode.into())))
    }
    pub fn file_diff(
        &self,
        store: &Store,
        repo: &str,
        key: &str,
        group: &str,
        old_key: Option<&str>,
    ) -> Result<Diff> {
        // 只读路径不做仓库身份复核（与主流 Git 客户端一致：身份校验留给会写盘的操作），
        // 直接用登记时保存的路径，省掉一次 rev-parse。
        let paths = Git::paths(store, repo)?;
        let path = store.path(repo, key)?;
        safe_relative(&path)?;
        // 只对这一条路径做限定范围的 status：一次拿到两侧的 mode/oid 与重命名旧路径，
        // 不必整仓扫描，也不必 write-tree（旧实现为此起 11 个 git 进程，且随仓库规模变慢）。
        let mut args: Vec<OsString> = vec![
            "status".into(),
            "--porcelain=v2".into(),
            "-z".into(),
            "--untracked-files=all".into(),
            "--".into(),
        ];
        args.push(os(&path));
        // 单路径 pathspec 会让 git 不跨路径识别重命名；由调用方传入旧路径一并纳入 pathspec。
        if let Some(old) = old_key
            .map(|k| store.path(repo, k))
            .transpose()?
            .filter(|old| safe_relative(old).is_ok())
        {
            args.push(os(&old));
        }
        let scoped =
            parse_scoped_status(&self.bytes(&paths.root, &args)?, &path)?.ok_or_else(|| {
                AppError::i18n(
                    "STATE_CHANGED",
                    "git.fileStateChanged",
                    "文件状态已变化，请刷新",
                )
            })?;
        if group != "untracked" && scoped.conflict {
            return Err(AppError::i18n(
                "INDEX_CONFLICT",
                "git.conflictExternal",
                "冲突文件请在外部解决",
            ));
        }
        // status 行里给的是 blob oid（hH/hI），直接按 oid 读，不需要再拼 `<rev>:<path>`。
        let head_spec = scoped.head_oid.clone();
        let index_spec = scoped.index_oid.clone();
        // 两侧内容合并成一次 `cat-file --batch`，不再各起一个进程。
        let mut sides = self
            .read_sides(
                &paths.root,
                &[
                    (head_spec, scoped.head_mode.clone()),
                    (index_spec, scoped.index_mode.clone()),
                ],
            )?
            .into_iter();
        let head_content = sides.next().unwrap_or_else(Content::absent);
        let index_content = sides.next().unwrap_or_else(Content::absent);
        let before = if group == "index" {
            head_content
        } else if group == "untracked" {
            Content::absent()
        } else {
            index_content.clone()
        };
        let after = if group == "index" {
            index_content
        } else {
            // 预览读到的内容顺手记进 observed：用户看过的文件在暂存前可以补一次内容级复核。
            Self::working_file_diff_preview(&paths.root, &path)?
        };
        Ok(Diff {
            before,
            after,
            path: String::from_utf8_lossy(&path).into(),
            old_path: scoped
                .old
                .as_ref()
                .map(|p| String::from_utf8_lossy(p).into()),
        })
    }
    /// 先 `cat-file --batch-check` 检查对象大小，对超过 `DIFF_PREVIEW_BYTES` 的 blob 直接熔断短路，
    /// 仅对限额内的 blob 执行 `cat-file --batch` 读取 Diff 预览（不落盘）；缺失对象按 absent 处理。
    pub(crate) fn read_sides(
        &self,
        root: &Path,
        items: &[(Option<String>, String)],
    ) -> Result<Vec<Content>> {
        let mut oids: Vec<String> = Vec::new();
        for (oid, mode) in items {
            let Some(oid) = oid.as_ref().filter(|oid| {
                mode != "000000" && mode != "160000" && oid.bytes().any(|c| c != b'0')
            }) else {
                continue;
            };
            valid_oid(oid)?;
            if !oids.contains(oid) {
                oids.push(oid.clone());
            }
        }
        let mut readable: Vec<String> = Vec::new();
        let mut too_large: HashMap<String, u64> = HashMap::new();
        if !oids.is_empty() {
            let input = oids.join("\n") + "\n";
            let out = self.run(
                root,
                &["cat-file", "--batch-check"],
                Some(input.as_bytes()),
                false,
            )?;
            if !out.success {
                return Err(git_error(&out.stderr));
            }
            let lines: Vec<&[u8]> = out
                .stdout
                .split(|c| *c == b'\n')
                .filter(|line| !line.is_empty())
                .collect();
            if lines.len() != oids.len() {
                return Err(AppError::i18n(
                    "GIT_PARSE_ERROR",
                    "git.batchOutputTruncated",
                    "batch 输出截断",
                ));
            }
            for (oid, line) in oids.iter().zip(lines) {
                let header = String::from_utf8_lossy(line);
                let mut parts = header.split(' ');
                let _ = parts.next();
                let kind = parts.next().unwrap_or_default();
                if kind == "missing" {
                    continue;
                }
                let size: u64 = parts.next().unwrap_or_default().parse().map_err(|_| {
                    AppError::i18n("GIT_PARSE_ERROR", "git.invalidObjectSize", "无效对象大小")
                })?;
                if kind != "blob" {
                    return Err(AppError::i18n(
                        "SNAPSHOT_INCOMPLETE",
                        "git.objectNotBlob",
                        "对象不是 blob",
                    ));
                }
                if size > DIFF_PREVIEW_BYTES as u64 {
                    too_large.insert(oid.clone(), size);
                } else {
                    readable.push(oid.clone());
                }
            }
        }
        let mut by_oid: HashMap<String, Vec<u8>> = HashMap::new();
        if !readable.is_empty() {
            let input = readable.join("\n") + "\n";
            let out = self.run(
                root,
                &["cat-file", "--batch"],
                Some(input.as_bytes()),
                false,
            )?;
            if !out.success {
                return Err(git_error(&out.stderr));
            }
            let mut cursor = 0usize;
            for oid in &readable {
                let nl = out.stdout[cursor..]
                    .iter()
                    .position(|c| *c == b'\n')
                    .map(|p| cursor + p)
                    .ok_or_else(|| {
                        AppError::i18n(
                            "GIT_PARSE_ERROR",
                            "git.batchOutputTruncated",
                            "batch 输出截断",
                        )
                    })?;
                let header = String::from_utf8_lossy(&out.stdout[cursor..nl]).into_owned();
                let mut parts = header.split(' ');
                let _ = parts.next();
                let kind = parts.next().unwrap_or_default();
                // 对象不存在时 git 输出 `<oid> missing`，按 absent 处理。
                if kind == "missing" {
                    cursor = nl + 1;
                    continue;
                }
                let size: usize = parts.next().unwrap_or_default().parse().map_err(|_| {
                    AppError::i18n("GIT_PARSE_ERROR", "git.invalidObjectSize", "无效对象大小")
                })?;
                if kind != "blob" {
                    return Err(AppError::i18n(
                        "SNAPSHOT_INCOMPLETE",
                        "git.objectNotBlob",
                        "对象不是 blob",
                    ));
                }
                let body = nl + 1;
                let end = body + size;
                if end >= out.stdout.len() || out.stdout[end] != b'\n' {
                    return Err(AppError::i18n(
                        "GIT_PARSE_ERROR",
                        "git.batchContentTruncated",
                        "batch 内容截断",
                    ));
                }
                by_oid.insert(oid.clone(), out.stdout[body..end].to_vec());
                cursor = end + 1;
            }
        }
        Ok(items
            .iter()
            .map(|(oid, mode)| {
                if mode == "000000" {
                    return Content::absent();
                }
                if mode == "160000" {
                    return Content {
                        kind: "gitlink".into(),
                        git_oid: oid.clone(),
                        mode: mode.clone(),
                        ..Content::absent()
                    };
                }
                if let Some(&size) = oid.as_ref().and_then(|oid| too_large.get(oid)) {
                    return diff_preview_too_large(size, oid.clone(), mode);
                }
                match oid.as_ref().and_then(|oid| by_oid.get(oid)) {
                    Some(bytes) => diff_preview(bytes, oid.clone(), mode),
                    None => Content::absent(),
                }
            })
            .collect())
    }
    pub fn stage(
        &self,
        store: &Store,
        repo: &str,
        files: &[(String, Option<String>)],
        unstage: bool,
    ) -> Result<()> {
        let paths = self.validate_identity(store, repo)?;
        if files.is_empty() {
            return Err(AppError::i18n(
                "INVALID_ARGUMENT",
                "git.selectFiles",
                "请选择文件",
            ));
        }
        // 路径由调用方随变更清单一起给出（含重命名的旧路径），不再为解析 pathKey 重跑整仓 status。
        let mut input = Vec::new();
        for (key, old_key) in files {
            let path = store.path(repo, key)?;
            safe_relative(&path)?;
            input.extend_from_slice(&path);
            input.push(0);
            if let Some(old_key) = old_key {
                let old = store.path(repo, old_key)?;
                safe_relative(&old)?;
                input.extend_from_slice(&old);
                input.push(0);
            }
        }
        let args = if !unstage {
            vec!["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"]
        } else if self.head(&paths.root).is_some() {
            vec![
                "restore",
                "--staged",
                "--source=HEAD",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ]
        } else {
            vec!["update-index", "--force-remove", "-z", "--stdin"]
        };
        let out = self.run(&paths.root, &args, Some(&input), true)?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        Ok(())
    }
}

struct BlobChunkOutcome {
    bytes: HashMap<String, Vec<u8>>,
    errors: HashMap<String, &'static str>,
}

fn parse_ls_tree_z(bytes: &[u8]) -> HashMap<Vec<u8>, (String, String)> {
    parse_ls_tree_z_all(bytes)
        .into_iter()
        .filter_map(|(path, (oid, mode, kind))| (kind == "blob").then_some((path, (oid, mode))))
        .collect()
}

fn parse_ls_tree_z_all(bytes: &[u8]) -> HashMap<Vec<u8>, (String, String, String)> {
    let mut map = HashMap::new();
    for record in bytes.split(|c| *c == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|c| *c == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let mut fields = meta.split(' ');
        let mode = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        let oid = fields.next().unwrap_or_default();
        if kind.is_empty() || mode.is_empty() || oid.is_empty() {
            continue;
        }
        map.insert(
            record[tab + 1..].to_vec(),
            (oid.to_string(), mode.to_string(), kind.to_string()),
        );
    }
    map
}

pub fn valid_oid(oid: &str) -> Result<()> {
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::i18n(
            "INVALID_ARGUMENT",
            "git.invalidOid",
            "无效的完整 Git OID",
        ));
    }
    Ok(())
}
fn url_creds_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^\s/@'\x22]+)@").unwrap())
}

fn auth_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(\bAuthorization\s*:\s*)(?:Bearer|Basic|Token)\s+[^\s'\x22,;]+").unwrap()
    })
}

fn bearer_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(\bBearer\s+)[^\s'\x22,;]+").unwrap())
}

fn access_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(\b(?:x-access-token|access_token|oauth2|private_token|token)\s*[:=]\s*)[^\s&'\x22,;/@]+",
        )
        .unwrap()
    })
}

pub fn redact_git_stderr(stderr: &str) -> String {
    let s = url_creds_re().replace_all(stderr, "${1}[redacted]@");
    let s = auth_header_re().replace_all(&s, "${1}[redacted]");
    let s = bearer_token_re().replace_all(&s, "${1}[redacted]");
    let s = access_token_re().replace_all(&s, "${1}[redacted]");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn git_error(stderr: &str) -> AppError {
    let code = if stderr.contains("index.lock") {
        "LOCK_BUSY"
    } else if stderr.contains("unmerged") || stderr.contains("conflict") {
        "INDEX_CONFLICT"
    } else if stderr.contains("non-fast-forward") || stderr.contains("fetch first") {
        "NON_FAST_FORWARD"
    } else if stderr.contains("Authentication")
        || stderr.contains("could not read Username")
        || stderr.contains("Permission denied")
    {
        "AUTH_REQUIRED"
    } else if stderr.contains("gpg failed") {
        "SIGNING_FAILED"
    } else {
        "GIT_ERROR"
    };
    // 精准脱敏 URL 凭据与常见 Token/Header，不误伤 HEAD@{1}、@scope/pkg 或 hook 里的邮箱。
    let message = redact_git_stderr(stderr);
    if message.is_empty() {
        AppError::i18n(code, "git.commandFailed", "Git 操作失败")
    } else {
        AppError::new(code, message.chars().take(4000).collect::<String>())
    }
}
pub fn preview(bytes: &[u8], oid: Option<String>, mode: &str) -> Content {
    let binary = bytes.contains(&0) || std::str::from_utf8(bytes).is_err();
    let text = if binary {
        None
    } else {
        let s = std::str::from_utf8(bytes).unwrap();
        let mut end = s.len().min(PREVIEW_BYTES);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        Some(s[..end].into())
    };
    Content {
        kind: "stored".into(),
        blob_id: None,
        git_oid: oid,
        byte_length: bytes.len() as u32,
        binary,
        mode: mode.into(),
        text,
        truncated: bytes.len() > PREVIEW_BYTES,
    }
}
fn diff_preview_too_large(size: u64, oid: Option<String>, mode: &str) -> Content {
    Content {
        kind: "stored".into(),
        blob_id: None,
        git_oid: oid,
        byte_length: u32::try_from(size).unwrap_or(u32::MAX),
        binary: false,
        mode: mode.into(),
        text: None,
        truncated: true,
    }
}
/// UI 全文 Diff 预览：不超过 `DIFF_PREVIEW_BYTES` 时返回完整 UTF-8 文本；
/// 超过上限时返回 `text: None, truncated: true`，由前端熔断提示文件过大而非截断前部比对。
pub fn diff_preview(bytes: &[u8], oid: Option<String>, mode: &str) -> Content {
    let binary = bytes.contains(&0) || std::str::from_utf8(bytes).is_err();
    let truncated = !binary && bytes.len() > DIFF_PREVIEW_BYTES;
    let text = if binary || truncated {
        None
    } else {
        Some(std::str::from_utf8(bytes).unwrap().into())
    };
    Content {
        kind: "stored".into(),
        blob_id: None,
        git_oid: oid,
        byte_length: bytes.len() as u32,
        binary,
        mode: mode.into(),
        text,
        truncated,
    }
}
/// 路径限定 status 的单条记录：只保留 file_diff 需要的字段。
struct ScopedStatus {
    head_mode: String,
    index_mode: String,
    head_oid: Option<String>,
    index_oid: Option<String>,
    old: Option<Vec<u8>>,
    conflict: bool,
}

fn parse_scoped_status(bytes: &[u8], target_path: &[u8]) -> Result<Option<ScopedStatus>> {
    let parts: Vec<&[u8]> = bytes.split(|c| *c == 0).collect();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let oid = |b: &[u8]| {
        let value = text(b);
        value.bytes().any(|c| c != b'0').then_some(value)
    };
    let mut i = 0usize;
    let mut rename_fallback: Option<ScopedStatus> = None;
    while i < parts.len() {
        let line = parts[i];
        i += 1;
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if line.len() < 3 || line[1] != b' ' {
            continue;
        }
        let (path, status) = match line[0] {
            b'?' => (
                &line[2..],
                ScopedStatus {
                    head_mode: "000000".into(),
                    index_mode: "000000".into(),
                    head_oid: None,
                    index_oid: None,
                    old: None,
                    conflict: false,
                },
            ),
            b'1' => {
                let fields: Vec<&[u8]> = line.splitn(9, |c| *c == b' ').collect();
                if fields.len() != 9 {
                    continue;
                }
                (
                    fields[8],
                    ScopedStatus {
                        head_mode: text(fields[3]),
                        index_mode: text(fields[4]),
                        head_oid: oid(fields[6]),
                        index_oid: oid(fields[7]),
                        old: None,
                        conflict: false,
                    },
                )
            }
            b'2' => {
                let fields: Vec<&[u8]> = line.splitn(10, |c| *c == b' ').collect();
                let old = parts.get(i).copied();
                if old.is_some() {
                    i += 1;
                }
                if fields.len() != 10 {
                    continue;
                }
                (
                    fields[9],
                    ScopedStatus {
                        head_mode: text(fields[3]),
                        index_mode: text(fields[4]),
                        head_oid: oid(fields[6]),
                        index_oid: oid(fields[7]),
                        old: old.map(Vec::from),
                        conflict: false,
                    },
                )
            }
            b'u' => {
                let fields: Vec<&[u8]> = line.splitn(11, |c| *c == b' ').collect();
                if fields.len() != 11 {
                    continue;
                }
                (
                    fields[10],
                    ScopedStatus {
                        head_mode: "000000".into(),
                        index_mode: "000000".into(),
                        head_oid: None,
                        index_oid: None,
                        old: None,
                        conflict: true,
                    },
                )
            }
            _ => continue,
        };
        if path == target_path {
            return Ok(Some(status));
        }
        if rename_fallback.is_none() && status.old.as_deref() == Some(target_path) {
            rename_fallback = Some(status);
        }
    }
    Ok(rename_fallback)
}
pub fn parse_status(store: &Store, repo: &str, bytes: &[u8]) -> Result<Vec<ChangeEntry>> {
    let (_, entries) = parse_status_v2(store, repo, bytes)?;
    Ok(entries.into_iter().map(|(entry, _, _)| entry).collect())
}

fn parse_status_v2(
    store: &Store,
    repo: &str,
    bytes: &[u8],
) -> Result<(ParsedBranch, Vec<StatusEntry>)> {
    let parts: Vec<_> = bytes.split(|c| *c == 0).collect();
    let mut branch = ParsedBranch::default();
    struct RawEntry<'a> {
        path: &'a [u8],
        old: Option<&'a [u8]>,
        xy: &'a str,
        hm: &'a str,
        im: &'a str,
        conflict: bool,
    }
    let mut raw_entries = Vec::new();
    let mut token_paths: Vec<&[u8]> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let line = parts[i];
        i += 1;
        if line.is_empty() {
            continue;
        }
        if line[0] == b'#' {
            let header = String::from_utf8_lossy(line);
            if let Some(oid) = header.strip_prefix("# branch.oid ") {
                let oid = oid.trim();
                branch.head = if oid.is_empty() || oid == "(initial)" {
                    None
                } else {
                    Some(oid.to_string())
                };
            } else if let Some(head_name) = header.strip_prefix("# branch.head ") {
                let head_name = head_name.trim();
                branch.branch = if head_name.is_empty() || head_name == "(detached)" {
                    None
                } else {
                    Some(format!("refs/heads/{head_name}"))
                };
            } else if let Some(up) = header.strip_prefix("# branch.upstream ") {
                branch.has_upstream = !up.trim().is_empty();
            } else if let Some(ab) = header.strip_prefix("# branch.ab ") {
                let mut nums = ab.split_whitespace();
                if let Some(a) = nums.next().and_then(|s| s.strip_prefix('+')) {
                    branch.ahead = a.parse().unwrap_or(0);
                }
                if let Some(b) = nums.next().and_then(|s| s.strip_prefix('-')) {
                    branch.behind = b.parse().unwrap_or(0);
                }
            }
            continue;
        }
        if line.len() < 3 || line[1] != b' ' {
            return Err(AppError::i18n(
                "GIT_PARSE_ERROR",
                "git.invalidStatusRecord",
                "无效 status 记录",
            ));
        }
        let kind = line[0];
        let (path, xy, hm, im, old, conflict) = match kind {
            b'?' | b'!' => (
                &line[2..],
                if kind == b'?' { "??" } else { "!!" },
                "000000",
                "000000",
                None,
                false,
            ),
            b'1' | b'2' | b'u' => {
                let count = if kind == b'1' {
                    9
                } else if kind == b'2' {
                    10
                } else {
                    11
                };
                let fields: Vec<_> = line.splitn(count, |c| *c == b' ').collect();
                if fields.len() != count {
                    return Err(AppError::i18n(
                        "GIT_PARSE_ERROR",
                        "git.invalidStatusRecord",
                        "无效 status 记录",
                    ));
                }
                let xy = std::str::from_utf8(fields[1]).map_err(|_| {
                    AppError::i18n("GIT_PARSE_ERROR", "git.invalidStatusCode", "无效状态码")
                })?;
                let hm = std::str::from_utf8(fields[3]).unwrap_or("000000");
                let im = std::str::from_utf8(fields[4]).unwrap_or("000000");
                let old = if kind == b'2' {
                    let p = parts.get(i).ok_or_else(|| {
                        AppError::i18n("GIT_PARSE_ERROR", "git.missingRenamePath", "缺失重命名路径")
                    })?;
                    i += 1;
                    Some(*p)
                } else {
                    None
                };
                (fields[count - 1], xy, hm, im, old, kind == b'u')
            }
            _ => {
                return Err(AppError::i18n(
                    "GIT_PARSE_ERROR",
                    "git.unsupportedStatusRecord",
                    "不支持的 Git 状态记录",
                ));
            }
        };
        if xy.len() != 2 || !xy.is_ascii() {
            return Err(AppError::i18n(
                "GIT_PARSE_ERROR",
                "git.invalidStatusCode",
                "无效状态码",
            ));
        }
        token_paths.push(path);
        if let Some(old_path) = old {
            token_paths.push(old_path);
        }
        raw_entries.push(RawEntry {
            path,
            old,
            xy,
            hm,
            im,
            conflict,
        });
    }
    let tokens = store.tokens(repo, &token_paths)?;
    let mut token_iter = tokens.into_iter();
    let mut result = Vec::with_capacity(raw_entries.len());
    for raw_entry in raw_entries {
        let path_key = token_iter.next().ok_or_else(|| {
            AppError::i18n(
                "INTERNAL_ERROR",
                "git.tokenCountMismatch",
                "路径标识数量不匹配",
            )
        })?;
        let old_path_key = if raw_entry.old.is_some() {
            Some(token_iter.next().ok_or_else(|| {
                AppError::i18n(
                    "INTERNAL_ERROR",
                    "git.tokenCountMismatch",
                    "路径标识数量不匹配",
                )
            })?)
        } else {
            None
        };
        let old_bytes = raw_entry.old.map(Vec::from);
        result.push((
            ChangeEntry {
                path_key,
                display_path: String::from_utf8_lossy(raw_entry.path).into(),
                old_path_key,
                old_display_path: old_bytes
                    .as_ref()
                    .map(|p| String::from_utf8_lossy(p).into()),
                index_status: raw_entry.xy[..1].into(),
                worktree_status: raw_entry.xy[1..].into(),
                conflict: raw_entry.conflict,
                head_mode: raw_entry.hm.into(),
                index_mode: raw_entry.im.into(),
            },
            raw_entry.path.to_vec(),
            old_bytes,
        ));
    }
    Ok((branch, result))
}
pub fn parse_raw_diff(bytes: &[u8]) -> Result<Vec<RawChange>> {
    let parts: Vec<_> = bytes.split(|c| *c == 0).collect();
    let mut i = 0;
    let mut changes = Vec::new();
    while i < parts.len() && !parts[i].is_empty() {
        let meta = String::from_utf8_lossy(parts[i]);
        i += 1;
        let fields: Vec<_> = meta.split(' ').collect();
        if fields.len() != 5 || !fields[0].starts_with(':') {
            return Err(AppError::i18n(
                "GIT_PARSE_ERROR",
                "git.invalidDiffRecord",
                "无效 diff 记录",
            ));
        }
        let first = parts
            .get(i)
            .ok_or_else(|| {
                AppError::i18n("GIT_PARSE_ERROR", "git.missingDiffPath", "缺失 diff 路径")
            })?
            .to_vec();
        i += 1;
        let renamed = fields[4].starts_with('R') || fields[4].starts_with('C');
        let (path, old) = if renamed {
            let new = parts
                .get(i)
                .ok_or_else(|| {
                    AppError::i18n("GIT_PARSE_ERROR", "git.missingNewPath", "缺失新路径")
                })?
                .to_vec();
            i += 1;
            (new, Some(first))
        } else {
            (first, None)
        };
        let change = match fields[4].as_bytes()[0] {
            b'A' => "added",
            b'D' => "deleted",
            b'R' => "renamed",
            b'C' => "copied",
            b'T' => "typechanged",
            _ => "modified",
        };
        changes.push(RawChange {
            path,
            old_path: old,
            change: change.into(),
            before_oid: fields[2].into(),
            after_oid: fields[3].into(),
            before_mode: fields[0][1..].into(),
            after_mode: fields[1].into(),
        });
    }
    Ok(changes)
}

pub fn repository_names(store: &Store) -> Result<HashMap<String, String>> {
    let mut stmt = store
        .db
        .prepare("SELECT id,display_name FROM repositories")?;
    Ok(stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?)
}

#[cfg(test)]
mod regression_tests {
    use super::*;
    #[test]
    fn job_object_whitelist_protects_writes_and_network_commands() {
        for allowed in [
            &["rev-parse", "HEAD"][..],
            &["status", "--porcelain=v2"][..],
            &["write-tree"][..],
            &["config", "--get", "branch.main.remote"][..],
            &["cat-file", "--batch"][..],
            &["ls-tree", "-z", "HEAD"][..],
        ] {
            assert!(
                is_job_object_exempt_read(allowed, false),
                "expected read plumbing exempt: {allowed:?}"
            );
            assert!(
                !is_job_object_exempt_read(allowed, true),
                "write=true must never be exempt: {allowed:?}"
            );
        }
        for protected in [
            &["ls-remote", "origin"][..],
            &["diff", "--raw"][..],
            &["log", "-p"][..],
            &["show", "HEAD"][..],
            &["fetch", "origin"][..],
            &["push", "origin"][..],
            &["commit", "-m", "x"][..],
            &["add", "-A"][..],
            &["unknown-future-subcmd"][..],
        ] {
            assert!(
                !is_job_object_exempt_read(protected, false),
                "expected protected by JobObject: {protected:?}"
            );
        }
    }
    #[test]
    fn git_version_gate_accepts_supported_and_rejects_old() {
        assert_eq!(
            parse_git_version("git version 2.55.0.windows.3"),
            Some((2, 55))
        );
        assert_eq!(
            parse_git_version("git version 2.39.3 (Apple Git-145)"),
            Some((2, 39))
        );
        assert_eq!(parse_git_version("git version 3.0.0"), Some((3, 0)));
        assert_eq!(parse_git_version("nonsense"), None);
        assert!(git_version_supported("git version 2.31.0"));
        assert!(!git_version_supported("git version 2.30.9"));
        assert!(!git_version_supported("git version 1.8.3.1"));
    }
    #[test]
    fn parse_status_v2_extracts_branch_headers_and_ab() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();

        let normal = concat!(
            "# branch.oid 0123456789abcdef0123456789abcdef01234567\0",
            "# branch.head main\0",
            "# branch.upstream origin/main\0",
            "# branch.ab +3 -2\0",
            "? hello.txt\0"
        );
        let (branch, entries) = parse_status_v2(&store, "repo", normal.as_bytes()).unwrap();
        assert_eq!(
            branch,
            ParsedBranch {
                head: Some("0123456789abcdef0123456789abcdef01234567".into()),
                branch: Some("refs/heads/main".into()),
                has_upstream: true,
                ahead: 3,
                behind: 2,
            }
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1, b"hello.txt");

        let detached =
            "# branch.oid 0123456789abcdef0123456789abcdef01234567\0# branch.head (detached)\0";
        let (branch, _) = parse_status_v2(&store, "repo", detached.as_bytes()).unwrap();
        assert_eq!(branch.branch, None);
        assert!(!branch.has_upstream);

        let unborn = "# branch.oid (initial)\0# branch.head main\0";
        let (branch, _) = parse_status_v2(&store, "repo", unborn.as_bytes()).unwrap();
        assert_eq!(branch.head, None);
        assert_eq!(branch.branch.as_deref(), Some("refs/heads/main"));
    }
    #[test]
    fn malformed_status_never_panics() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        for bytes in [
            b"?".as_slice(),
            b"!",
            "1 é N... 100644 100644 100644 a b file\0".as_bytes(),
        ] {
            assert_eq!(
                parse_status(&store, "repo", bytes).unwrap_err().code,
                "GIT_PARSE_ERROR"
            );
        }
    }
    #[cfg(unix)]
    #[test]
    fn write_timeout_kills_hook_descendants_even_after_parent_exits() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        for tail in ["wait", "exit 0"] {
            let binary = temp.path().join("fake-git");
            fs::write(
                &binary,
                format!("#!/bin/sh\n(sleep 1; touch escaped) &\n{tail}\n"),
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            let git = Git {
                executable: binary,
                version: String::new(),
                index_file: None,
            };
            let started = Instant::now();
            let err = git
                .run_with_timeout(
                    temp.path(),
                    &["commit"],
                    None,
                    true,
                    Duration::from_millis(80),
                )
                .err()
                .unwrap();
            assert_eq!(err.code, "GIT_TIMEOUT");
            assert!(started.elapsed() < Duration::from_secs(1));
        }
        thread::sleep(Duration::from_millis(1200));
        assert!(!temp.path().join("escaped").exists());
    }

    #[test]
    fn parse_scoped_status_matches_exact_target_across_multiple_records() {
        // 旧路径 a.txt 字典序排在新路径 z.txt 之前（如低相似度重命名或旧路径重建）。
        let raw = concat!(
            "? a.txt\0",
            "1 A. N... 000000 100644 100644 0000000000000000000000000000000000000000 ",
            "1111111111111111111111111111111111111111 z.txt\0",
        );
        let scoped = parse_scoped_status(raw.as_bytes(), b"z.txt")
            .unwrap()
            .unwrap();
        assert_eq!(scoped.head_mode, "000000");
        assert_eq!(scoped.index_mode, "100644");
        assert_eq!(scoped.head_oid, None);
        assert_eq!(
            scoped.index_oid.as_deref(),
            Some("1111111111111111111111111111111111111111")
        );

        // 重命名且旧路径被重建为未跟踪文件时，仍应精确命中 z.txt 的重命名记录并保留 old 路径。
        let renamed = concat!(
            "? a.txt\0",
            "2 R. N... 100644 100644 100644 ",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb R100 dir/z file.txt\0",
            "a.txt\0",
        );
        let scoped2 = parse_scoped_status(renamed.as_bytes(), b"dir/z file.txt")
            .unwrap()
            .unwrap();
        assert_eq!(
            scoped2.head_oid.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            scoped2.index_oid.as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert_eq!(scoped2.old.as_deref(), Some(b"a.txt".as_slice()));
    }

    #[test]
    fn redact_git_stderr_protects_secrets_without_mangling_refs_or_scopes() {
        let msg = redact_git_stderr(
            "fatal: Authentication failed for 'https://alice:s3cr3t@github.com/org/repo.git' \
             Authorization: Bearer eyJabc.def.ghi x-access-token:ghs_secret123 \
             ref HEAD@{1} in @scope/pkg by dev@example.com",
        );
        assert!(!msg.contains("s3cr3t"), "{msg}");
        assert!(!msg.contains("eyJabc"), "{msg}");
        assert!(!msg.contains("ghs_secret123"), "{msg}");
        assert!(
            msg.contains("https://[redacted]@github.com/org/repo.git"),
            "{msg}"
        );
        assert!(msg.contains("HEAD@{1}"), "{msg}");
        assert!(msg.contains("@scope/pkg"), "{msg}");
        assert!(msg.contains("dev@example.com"), "{msg}");
    }
}
