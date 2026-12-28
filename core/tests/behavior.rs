use collate_core::{service::Service, util::id};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

struct Fixture {
    workspace: PathBuf,
    repo: PathBuf,
    data: PathBuf,
    service: Service,
    ws: String,
    rid: String,
    // 必须最后声明：字段按声明顺序析构，TempDir 要在 Service（SQLite 连接）关闭后再删目录，
    // 否则 Windows 上会因文件被占用而遗留临时目录。
    _tmp: TempDir,
}
fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root)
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
    String::from_utf8_lossy(&out.stdout).trim().into()
}
fn init(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-b", "main"]);
    for (k, v) in [
        ("user.name", "Collate Test"),
        ("user.email", "collate@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", ".git/hooks"),
    ] {
        git(root, &["config", k, v]);
    }
}
impl Fixture {
    fn new(initial: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("space");
        let repo = workspace.join("repo");
        let data = tmp.path().join("data");
        init(&repo);
        if initial {
            fs::write(repo.join("file.txt"), "v1\n").unwrap();
            git(&repo, &["add", "file.txt"]);
            git(&repo, &["commit", "-m", "initial"]);
        }
        let mut service = Service::open(&data).unwrap();
        let opened = service
            .handle("workspace.open", json!({"path":workspace}))
            .unwrap();
        let ws = opened["workspaceId"].as_str().unwrap().into();
        let repos = service
            .handle("repository.list", json!({"workspaceId":ws}))
            .unwrap();
        let rid = repos[0]["id"].as_str().unwrap().into();
        Self {
            workspace,
            repo,
            data,
            service,
            ws,
            rid,
            _tmp: tmp,
        }
    }
    fn call(&mut self, m: &str, p: Value) -> Value {
        self.service.handle(m, p).unwrap()
    }
    fn status(&mut self) -> Value {
        self.call("git.status", json!({"repoId":self.rid}))
    }
    fn staged(&mut self, text: &str) {
        fs::write(self.repo.join("file.txt"), text).unwrap();
        git(&self.repo, &["add", "file.txt"]);
    }
    fn capture(&mut self) -> Value {
        let status = self.status();
        let rid = self.rid.clone();
        let ws = self.ws.clone();
        self.call(
            "snapshot.captureBatch",
            json!({"workspaceId":ws,"repositories":[{"repoId":rid,"expected":status["expected"]}]}),
        )[0]
        .clone()
    }
    fn profile(&mut self) -> String {
        self.call("profiles.save",json!({"name":"fake","config":{"baseUrl":"http://127.0.0.1:1","model":"test","provider":"compatible"}}))["id"].as_str().unwrap().into()
    }
    fn review(&mut self, snapshot: &Value) -> Value {
        let profile = self.profile();
        self.call("reviews.create",json!({"workspaceId":self.ws,"snapshotIds":[snapshot["id"]],"profileId":profile,"intent":"test","policy":{"exclusions":[".env*"]}}))
    }
    fn commit_plan(&mut self) -> Value {
        self.call(
            "settings.set",
            json!({"key":"consistencyMode","value":"normal-verify"}),
        );
        let snap = self.capture();
        let existing = self.call("messages.getDraft", json!({"repoId":self.rid}));
        let draft=self.call("messages.saveDraft",json!({"repoId":self.rid,"snapshotId":snap["id"],"text":"feat: actual change","expectedEditVersion":existing["editVersion"].as_u64().unwrap_or(0)}));
        self.call("commits.prepare",json!({"repoId":self.rid,"snapshotId":snap["id"],"draftVersion":draft["editVersion"],"push":false}))
    }
}

/// 建一个本地 bare 远端并推一条新提交，让当前仓库处于"落后一个提交"的状态。
/// 全程不联网，避免测试依赖外部凭据或网络。
fn with_remote(f: &Fixture) -> PathBuf {
    let remote = f._tmp.path().join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"]);
    let url = remote.to_str().unwrap();
    git(&f.repo, &["remote", "add", "origin", url]);
    git(&f.repo, &["push", "-u", "origin", "main"]);

    let other = f._tmp.path().join("other");
    git(f._tmp.path(), &["clone", url, other.to_str().unwrap()]);
    for (key, value) in [
        ("user.name", "Collate Test"),
        ("user.email", "collate@example.invalid"),
        ("core.autocrlf", "false"),
    ] {
        git(&other, &["config", key, value]);
    }
    fs::write(other.join("remote.txt"), "remote\n").unwrap();
    git(&other, &["add", "remote.txt"]);
    git(&other, &["commit", "-m", "remote change"]);
    git(&other, &["push"]);
    remote
}

#[test]
fn pull_keeps_non_conflicting_staged_unstaged_and_untracked_changes() {
    let mut f = Fixture::new(true);
    with_remote(&f);
    // 已暂存（与远端 remote.txt 无冲突）+ 未暂存 + 未跟踪同时存在，均不应阻止 Pull。
    fs::write(f.repo.join("staged.txt"), "staged\n").unwrap();
    git(&f.repo, &["add", "staged.txt"]);
    fs::write(f.repo.join("file.txt"), "v2\n").unwrap(); // 未暂存
    fs::write(f.repo.join("note.txt"), "scratch\n").unwrap(); // 未跟踪
    let op = f.call(
        "git.pull",
        json!({"repoId":f.rid,"operationId":id(),"strategy":"ff-only"}),
    );
    assert!(op["error"].is_null(), "{op}");
    assert_eq!(op["state"], "completed");
    assert_eq!(
        fs::read_to_string(f.repo.join("remote.txt")).unwrap(),
        "remote\n"
    );
    assert_eq!(git(&f.repo, &["show", ":staged.txt"]), "staged");
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v2\n");
    assert_eq!(
        fs::read_to_string(f.repo.join("note.txt")).unwrap(),
        "scratch\n"
    );
}

#[test]
fn pull_lets_git_reject_conflicting_staged_changes_without_overwriting() {
    let mut f = Fixture::new(true);
    with_remote(&f);
    // 远端新增了 remote.txt；本地也暂存同名文件产生真实冲突，交给 Git 拒绝并保留本地暂存。
    fs::write(f.repo.join("remote.txt"), "local staged\n").unwrap();
    git(&f.repo, &["add", "remote.txt"]);
    let head_before = git(&f.repo, &["rev-parse", "HEAD"]);
    let op = f.call(
        "git.pull",
        json!({"repoId":f.rid,"operationId":id(),"strategy":"ff-only"}),
    );
    assert_eq!(op["state"], "failed");
    assert_eq!(op["error"]["code"], "GIT_ERROR");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&f.repo, &["show", ":remote.txt"]), "local staged");
}

#[test]
fn partial_staging_has_two_real_diffs_and_unstage_preserves_worktree() {
    let mut f = Fixture::new(true);
    f.staged("v2\n");
    fs::write(f.repo.join("file.txt"), "v3\n").unwrap();
    let s = f.status();
    let key = &s["entries"][0]["pathKey"];
    let staged = f.call(
        "git.diff",
        json!({"repoId":f.rid,"pathKey":key,"group":"index"}),
    );
    assert_eq!(staged["before"]["text"], "v1\n");
    assert_eq!(staged["after"]["text"], "v2\n");
    let working = f.call(
        "git.diff",
        json!({"repoId":f.rid,"pathKey":key,"group":"worktree"}),
    );
    assert_eq!(working["before"]["text"], "v2\n");
    assert_eq!(working["after"]["text"], "v3\n");
    let op = f.call(
        "git.unstage",
        json!({"repoId":f.rid,"files":[{"pathKey":key}],"expected":s["expected"],"operationId":id()}),
    );
    assert_eq!(op["state"], "completed");
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v3\n");
    assert_eq!(git(&f.repo, &["show", ":file.txt"]), "v1");
}
#[test]
fn unborn_empty_file_is_not_absent_and_unstage_does_not_delete() {
    let mut f = Fixture::new(false);
    f.staged("");
    let snapshot = f.capture();
    assert_eq!(snapshot["files"][0]["before"]["kind"], "absent");
    assert_eq!(snapshot["files"][0]["after"]["kind"], "stored");
    assert_eq!(snapshot["files"][0]["after"]["byteLength"], 0);
    let s = f.status();
    let op=f.call("git.unstage",json!({"repoId":f.rid,"files":[{"pathKey":s["entries"][0]["pathKey"]}],"expected":s["expected"],"operationId":id()}));
    assert_eq!(op["state"], "completed");
    assert!(f.repo.join("file.txt").exists());
    assert_eq!(f.status()["entries"][0]["indexStatus"], "?");
}
#[test]
fn selected_paths_are_literal_and_idempotent() {
    let mut f = Fixture::new(true);
    let special = if cfg!(windows) {
        "[glob].txt"
    } else {
        "[glob]*?.txt"
    };
    for name in [
        "中文 空格.txt",
        "-option",
        special,
        if cfg!(windows) {
            "line break"
        } else {
            "line\nbreak"
        },
    ] {
        fs::write(f.repo.join(name), name).unwrap();
    }
    let s = f.status();
    let selected = s["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == special)
        .unwrap();
    let p = json!({"repoId":f.rid,"files":[{"pathKey":selected["pathKey"]}],"expected":s["expected"],"operationId":id()});
    let result = f.call("git.stage", p.clone());
    assert_eq!(result["state"], "completed");
    assert_eq!(result, f.call("git.stage", p.clone()));
    let s = f.status();
    assert_eq!(
        s["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["indexStatus"] == "A")
            .count(),
        1
    );
    let mut changed = p;
    changed["files"] = json!([]);
    assert_eq!(
        f.service.handle("git.stage", changed).unwrap_err().code,
        "INVALID_ARGUMENT"
    );
}
#[test]
fn stage_after_external_edit_stages_current_content() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("file.txt"), "v2").unwrap();
    let s = f.status();
    // 主流语义：暂存以磁盘当前内容为准，不再拿“之前看到的状态”作拒绝理由。
    fs::write(f.repo.join("file.txt"), "v3").unwrap();
    let op = f.call(
        "git.stage",
        json!({"repoId":f.rid,"files":[{"pathKey":s["entries"][0]["pathKey"]}],"operationId":id()}),
    );
    assert_eq!(op["state"], "completed");
    assert_eq!(git(&f.repo, &["show", ":file.txt"]), "v3");
}
#[test]
fn snapshot_survives_repository_removal_and_detects_missing_blob() {
    let mut f = Fixture::new(true);
    f.staged("v2\n");
    let s = f.capture();
    let params = json!({"snapshotId":s["id"],"pathKey":s["files"][0]["pathKey"]});
    fs::rename(&f.repo, f.workspace.join("moved")).unwrap();
    let diff = f.call("snapshot.diff", params.clone());
    assert_eq!(diff["before"]["text"], "v1\n");
    assert_eq!(diff["after"]["text"], "v2\n");
    let hash = s["files"][0]["after"]["blobId"].as_str().unwrap();
    fs::remove_file(f.data.join("content/sha256").join(&hash[..2]).join(hash)).unwrap();
    assert_eq!(
        f.service.handle("snapshot.diff", params).unwrap_err().code,
        "SNAPSHOT_INCOMPLETE"
    );
}
#[test]
fn failed_batch_never_registers_partial_snapshot() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let second = f.workspace.join("second");
    init(&second);
    f.call("repository.discover", json!({"workspaceId":f.ws}));
    let repos = f.call("repository.list", json!({"workspaceId":f.ws}));
    let rid = repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != f.rid)
        .unwrap()["id"]
        .clone();
    let result = f.service.handle(
        "snapshot.captureBatch",
        json!({"workspaceId":f.ws,"repositories":[{"repoId":f.rid},{"repoId":rid}]}),
    );
    assert_eq!(result.unwrap_err().code, "EMPTY_INDEX");
    let count: u32 = f
        .service
        .store
        .db
        .query_row("SELECT count(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}
#[test]
fn skip_never_creates_a_report_and_report_terminal_state_is_atomic() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap = f.capture();
    f.call(
        "reviews.skip",
        json!({"workspaceId":f.ws,"snapshotIds":[snap["id"]]}),
    );
    assert_eq!(
        f.call("reports.list", json!({"workspaceId":f.ws}))["items"],
        json!([])
    );
    let task = f.review(&snap);
    f.call("reviews.cancel", json!({"reviewId":task["reviewId"]}));
    let error=f.service.handle("reviews.finish",json!({"reviewId":task["reviewId"],"expectedVersion":1,"rawMarkdown":"# report","coverage":{"complete":true,"provided":[{"snapshotId":snap["id"],"pathKey":snap["files"][0]["pathKey"]}],"omitted":[]},"metadata":{}})).unwrap_err();
    assert_eq!(error.code, "STATE_CHANGED");
    assert_eq!(
        f.call("reports.list", json!({"workspaceId":f.ws}))["items"],
        json!([])
    );
}
#[test]
fn archived_markdown_is_exact_and_report_deletion_retains_snapshot() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap = f.capture();
    let task = f.review(&snap);
    let markdown = "# 报告\n\n```mermaid\ngraph TD\n A-->B\n```\n";
    let task=f.call("reviews.finish",json!({"reviewId":task["reviewId"],"expectedVersion":1,"rawMarkdown":markdown,"coverage":{"complete":true,"provided":[{"snapshotId":snap["id"],"pathKey":snap["files"][0]["pathKey"]}],"omitted":[]},"metadata":{}}));
    let report = f.call("reports.get", json!({"reportId":task["reportId"]}));
    assert_eq!(report["rawMarkdown"], markdown);
    let cancelled = f.call("reviews.cancel", json!({"reviewId":task["taskId"]}));
    assert_eq!(cancelled["state"], "completed");
    f.call("reports.delete", json!({"reportId":task["reportId"]}));
    let review_id = task["taskId"].as_str().unwrap();
    let sessions: i64 = f
        .service
        .store
        .db
        .query_row(
            "SELECT COUNT(*) FROM review_sessions WHERE id=?1",
            [review_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sessions, 0, "删除报告后会话与证据应一并回收");
    assert_eq!(
        f.call("snapshot.get", json!({"snapshotId":snap["id"]}))["id"],
        snap["id"]
    );
}
#[test]
fn gc_reclaims_orphaned_snapshots_and_blobs_but_keeps_referenced_ones() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let orphan = f.capture();
    f.staged("v3");
    let kept = f.capture();
    f.call(
        "messages.saveDraft",
        json!({"repoId":f.rid,"snapshotId":kept["id"],"expectedEditVersion":0,"text":"draft"}),
    );

    // 把快照与内容对象拨到宽限期外，模拟历史数据（不可变触发器仅用于测试绕过）。
    f.service
        .store
        .db
        .execute_batch("DROP TRIGGER snapshot_immutable; DROP TRIGGER blob_metadata_immutable;")
        .unwrap();
    f.service
        .store
        .db
        .execute(
            "UPDATE snapshots SET captured_at='2020-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    f.service
        .store
        .db
        .execute("UPDATE blobs SET created_at='2020-01-01T00:00:00.000Z'", [])
        .unwrap();

    let stats = f.call("storage.gc", json!({}));
    assert!(stats["snapshots"].as_u64().unwrap() >= 1, "{stats}");
    assert!(stats["blobs"].as_u64().unwrap() >= 1, "{stats}");

    // 孤儿快照与内容被回收，草稿引用的快照仍然可读。
    assert!(
        f.service
            .handle("snapshot.get", json!({"snapshotId":orphan["id"]}))
            .is_err()
    );
    assert_eq!(
        f.call("snapshot.get", json!({"snapshotId":kept["id"]}))["id"],
        kept["id"]
    );
}
#[test]
fn draft_and_rules_use_compare_and_swap() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap = f.capture();
    let p = json!({"repoId":f.rid,"snapshotId":snap["id"],"expectedEditVersion":0,"text":"manual"});
    let saved = f.call("messages.saveDraft", p.clone());
    assert_eq!(saved["editVersion"], 1);
    assert_eq!(
        f.service.handle("messages.saveDraft", p).unwrap_err().code,
        "STATE_CHANGED"
    );
    let rule = f.call("rules.get", json!({"repoId":f.rid,"kind":"message"}));
    assert_eq!(rule["inherited"], true);
    let update =
        json!({"repoId":f.rid,"kind":"message","expectedVersion":0,"content":rule["content"]});
    f.call("rules.save", update.clone());
    assert_eq!(
        f.service.handle("rules.save", update).unwrap_err().code,
        "STATE_CHANGED"
    );
    assert!(!f.repo.join(".collate").exists());
}
#[test]
fn direct_commit_needs_no_review_and_repeated_operation_never_commits_twice() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let plan = f.commit_plan();
    let p = json!({"planId":plan["id"],"operationId":id()});
    let op = f.call("commits.execute", p.clone());
    assert_eq!(op["state"], "completed", "{op}");
    assert_eq!(op["actualTreeOid"], plan["expectedIndexTreeOid"]);
    assert_eq!(
        f.call("messages.getDraft", json!({"repoId":f.rid}))["text"],
        ""
    );
    assert_eq!(f.call("commits.execute", p), op);
    assert_eq!(git(&f.repo, &["rev-list", "--count", "HEAD"]), "2");
    let count: u32 = f
        .service
        .store
        .db
        .query_row("SELECT count(*) FROM scope_decisions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}
#[cfg(unix)]
fn hook(f: &Fixture, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = f.repo.join(".git/hooks").join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
#[test]
#[cfg(unix)]
fn hook_changed_index_is_committed_unverified_and_never_rolled_back() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let plan = f.commit_plan();
    hook(
        &f,
        "pre-commit",
        "printf 'hook data' > extra.txt\ngit add -- extra.txt",
    );
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "committed_unverified");
    assert_eq!(git(&f.repo, &["show", "HEAD:extra.txt"]), "hook data");
}
#[test]
#[cfg(unix)]
fn rejecting_hook_preserves_draft_and_real_worktree() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let plan = f.commit_plan();
    hook(&f, "pre-commit", "exit 1");
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "commit_failed");
    assert_eq!(git(&f.repo, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(
        f.call("messages.getDraft", json!({"repoId":f.rid}))["text"],
        "feat: actual change"
    );
}
#[test]
fn rename_diff_retains_old_side_and_first_parent_merge_is_consistent() {
    let mut f = Fixture::new(true);
    git(&f.repo, &["mv", "file.txt", "renamed.txt"]);
    let snap = f.capture();
    assert_eq!(snap["files"][0]["oldDisplayPath"], "file.txt");
    let diff = f.call(
        "snapshot.diff",
        json!({"snapshotId":snap["id"],"pathKey":snap["files"][0]["pathKey"]}),
    );
    assert_eq!(diff["before"]["text"], "v1\n");
    git(&f.repo, &["commit", "-m", "rename"]);
    git(&f.repo, &["checkout", "-b", "feature"]);
    fs::write(f.repo.join("feature.txt"), "feature").unwrap();
    git(&f.repo, &["add", "feature.txt"]);
    git(&f.repo, &["commit", "-m", "feature"]);
    git(&f.repo, &["checkout", "main"]);
    fs::write(f.repo.join("main.txt"), "main").unwrap();
    git(&f.repo, &["add", "main.txt"]);
    git(&f.repo, &["commit", "-m", "main"]);
    git(&f.repo, &["merge", "--no-ff", "feature", "-m", "merge"]);
    let oid = git(&f.repo, &["rev-parse", "HEAD"]);
    let files = f.call("git.commitFiles", json!({"repoId":f.rid,"commitOid":oid}));
    assert_eq!(files.as_array().unwrap().len(), 1);
    assert_eq!(files[0]["displayPath"], "feature.txt");
    let history = f.call(
        "git.history",
        json!({"repoId":f.rid,"scope":"current","generation":1}),
    );
    assert!(
        history["commits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["subject"] == "feature")
    );
}
#[test]
fn history_scope_all_reads_many_refs_from_stdin() {
    let mut f = Fixture::new(true);
    // 800 个 ref 拼进 argv 约 33KB，超过 Windows 32K 命令行上限；改走 --stdin 后应正常。
    let mut stream = String::new();
    for i in 0..800 {
        let msg = format!("root-{i:03}");
        stream.push_str(&format!(
            "commit refs/heads/b{i}\ncommitter Collate <c@e.invalid> {} +0000\ndata {}\n{msg}\n",
            1_700_000_000 + i,
            msg.len()
        ));
    }
    let mut child = Command::new("git")
        .current_dir(&f.repo)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());

    let history = f.call(
        "git.history",
        json!({"repoId":f.rid,"scope":"all","generation":1}),
    );
    assert_eq!(history["commits"].as_array().unwrap().len(), 100);
    assert!(history["nextCursor"].is_string());
}

#[test]
fn gc_keeps_blobs_referenced_by_executor_run_output() {
    let mut f = Fixture::new(true);
    let profile = f.profile();
    f.staged("v2");
    let snap = f.capture();
    let task = f.review(&snap);
    let review_id = task["reviewId"].as_str().unwrap();
    let run = f.call(
        "runs.create",
        json!({
            "kind":"review",
            "ownerId":review_id,
            "profileId":profile,
            "inputHash":"h",
            "profileSnapshot":{}
        }),
    );
    let run_id = run["runId"].as_str().unwrap();
    f.call(
        "runs.finish",
        json!({
            "runId":run_id,
            "state":"completed",
            "output":"run output",
            "usage":{},
            "error":null,
            "inputVersions":{}
        }),
    );

    // 把内容对象拨到宽限期外；运行记录仍引用它，GC 必须保留。
    f.service
        .store
        .db
        .execute_batch("DROP TRIGGER blob_metadata_immutable;")
        .unwrap();
    f.service
        .store
        .db
        .execute("UPDATE blobs SET created_at='2020-01-01T00:00:00.000Z'", [])
        .unwrap();

    let stats = f.call("storage.gc", json!({}));
    assert_eq!(stats["blobs"].as_u64().unwrap(), 0, "{stats}");
    let got = f.call("runs.get", json!({"runId":run_id}));
    assert_eq!(got["output"]["text"], "run output");
}

#[test]
fn linked_worktrees_have_independent_ids_and_shared_common_dir() {
    let mut f = Fixture::new(true);
    let linked = f.workspace.join("linked");
    git(
        &f.repo,
        &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
    );
    f.call("repository.discover", json!({"workspaceId":f.ws}));
    let repos = f.call("repository.list", json!({"workspaceId":f.ws}));
    assert_eq!(repos.as_array().unwrap().len(), 2);
    assert_ne!(repos[0]["id"], repos[1]["id"]);
    assert_eq!(
        repos[0]["commonDirectoryIdentity"],
        repos[1]["commonDirectoryIdentity"]
    );
}
#[test]
fn review_context_is_scoped_frozen_and_excluded_files_are_blocked() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap = f.capture();
    let task = f.review(&snap);
    fs::write(f.repo.join("context.txt"), "working context").unwrap();
    fs::write(f.repo.join(".env"), "secret").unwrap();
    let list = f.call(
        "context.list",
        json!({"reviewId":task["reviewId"],"repoId":f.rid,"source":"working"}),
    );
    assert!(
        !list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == ".env")
    );
    let key = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["path"] == "context.txt")
        .unwrap()["pathKey"]
        .clone();
    let p = json!({"reviewId":task["reviewId"],"repoId":f.rid,"source":"working","pathKey":key});
    let first = f.call("context.read", p.clone());
    fs::write(f.repo.join("context.txt"), "changed later").unwrap();
    let second = f.call("context.read", p.clone());
    assert_eq!(first["text"], second["text"]);
    assert_eq!(first["text"], "working context");
    let mut foreign = p;
    foreign["repoId"] = json!(id());
    assert_eq!(
        f.service.handle("context.read", foreign).unwrap_err().code,
        "FORBIDDEN_PATH"
    );
}
#[test]
fn legacy_frozen_evidence_without_mode_is_reported_as_unknown() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap = f.capture();
    let task = f.review(&snap);
    fs::write(f.repo.join("context.txt"), "working context").unwrap();
    let list = f.call(
        "context.list",
        json!({"reviewId":task["reviewId"],"repoId":f.rid,"source":"working"}),
    );
    let key = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["path"] == "context.txt")
        .unwrap()["pathKey"]
        .clone();
    let params =
        json!({"reviewId":task["reviewId"],"repoId":f.rid,"source":"working","pathKey":key});
    assert_eq!(
        f.call("context.read", params.clone())["text"],
        "working context"
    );
    // 模拟升级前抓取的证据：metadata_json 还没有 mode。
    f.service
        .store
        .db
        .execute(
            "UPDATE context_evidence SET metadata_json=json_remove(metadata_json,'$.mode') WHERE path_key=?1",
            [key.as_str().unwrap()],
        )
        .unwrap();
    let second = f.call("context.read", params);
    assert_eq!(second["text"], "working context");
    assert_eq!(second["mode"], "unknown");
}
#[test]
fn restart_marks_running_review_interrupted_and_keeps_saved_state() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap = f.capture();
    let task = f.review(&snap);
    let data = f.data.clone();
    drop(f.service);
    let mut service = Service::open(&data).unwrap();
    let task = service
        .handle("reviews.inspect", json!({"reviewId":task["reviewId"]}))
        .unwrap();
    assert_eq!(task["state"], "interrupted");
    assert!(
        service
            .handle("snapshot.get", json!({"snapshotId":snap["id"]}))
            .is_ok()
    );
}
#[test]
#[cfg(unix)]
fn explorer_does_not_follow_links_and_hides_ignored_but_not_tracked() {
    use std::os::unix::fs::symlink;
    let mut f = Fixture::new(true);
    fs::write(f.repo.join(".gitignore"), "ignored.txt\nfile.txt\n").unwrap();
    fs::write(f.repo.join("ignored.txt"), "ignored").unwrap();
    symlink("/etc", f.repo.join("outside")).unwrap();
    let top = f.call(
        "files.list",
        json!({"workspaceId":f.ws,"showIgnored":false}),
    );
    let key = top
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "repo")
        .unwrap()["pathKey"]
        .clone();
    let list = f.call(
        "files.list",
        json!({"workspaceId":f.ws,"pathKey":key,"showIgnored":false}),
    );
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "file.txt")
    );
    assert!(
        !list
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "ignored.txt")
    );
    let link = list
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "outside")
        .unwrap()["pathKey"]
        .clone();
    assert_eq!(
        f.service
            .handle(
                "files.list",
                json!({"workspaceId":f.ws,"pathKey":link,"showIgnored":true})
            )
            .unwrap_err()
            .code,
        "FORBIDDEN_PATH"
    );
}

#[test]
fn d05_external_index_change_after_plan_rejects_before_commit() {
    let mut f = Fixture::new(true);
    f.staged("planned");
    let plan = f.commit_plan();
    f.staged("external change");
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "rejected_before_commit");
    assert_eq!(op["error"]["code"], "STATE_CHANGED");
    assert_eq!(git(&f.repo, &["rev-list", "--count", "HEAD"]), "1");
}
#[test]
#[cfg(unix)]
fn d05_commit_message_hook_is_recorded_without_code_mismatch() {
    let mut f = Fixture::new(true);
    f.staged("planned");
    let plan = f.commit_plan();
    hook(
        &f,
        "commit-msg",
        "printf 'chore: hook-approved message\\n' > \"$1\"",
    );
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "completed");
    assert_eq!(op["actualMessage"], "chore: hook-approved message");
    assert_eq!(op["actualTreeOid"], plan["expectedIndexTreeOid"]);
}
#[test]
#[cfg(unix)]
fn d05_post_commit_external_ref_move_is_not_mistaken_for_this_commit() {
    let mut f = Fixture::new(true);
    f.staged("planned");
    let plan = f.commit_plan();
    hook(
        &f,
        "post-commit",
        "oid=$(printf 'external commit' | git commit-tree HEAD^{tree} -p HEAD)\ngit update-ref refs/heads/main \"$oid\"",
    );
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "committed_unverified");
    assert_eq!(git(&f.repo, &["rev-list", "--count", "HEAD"]), "3");
}
#[test]
fn d05_first_commit_has_no_parent_and_uses_exact_tree() {
    let mut f = Fixture::new(false);
    f.staged("first");
    let plan = f.commit_plan();
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "completed");
    assert_eq!(git(&f.repo, &["show", "-s", "--format=%P", "HEAD"]), "");
    assert_eq!(op["actualTreeOid"], plan["expectedIndexTreeOid"]);
}
#[test]
#[cfg(unix)]
fn d05_failed_push_retry_pins_original_oid_after_external_head_advance() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new(true);
    let remote = f._tmp.path().join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare"]);
    git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-u", "origin", "main"]);
    let hook = remote.join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    f.staged("planned");
    let mut plan = f.commit_plan();
    plan=f.call("commits.prepare",json!({"repoId":f.rid,"snapshotId":plan["snapshotId"],"draftVersion":plan["draftVersion"],"push":true}));
    let op = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    assert_eq!(op["state"], "committed_push_failed", "{op}");
    let verified = op["actualCommitOid"].as_str().unwrap().to_owned();
    fs::remove_file(hook).unwrap();
    fs::write(f.repo.join("external.txt"), "external").unwrap();
    git(&f.repo, &["add", "external.txt"]);
    git(&f.repo, &["commit", "-m", "external advance"]);
    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    assert_ne!(head, verified);
    let retry = f.call(
        "git.push",
        json!({"repoId":f.rid,"operationId":id(),"retryOperationId":op["id"]}),
    );
    assert_eq!(retry["state"], "completed", "{retry}");
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), verified);
    assert_eq!(git(&f.repo, &["rev-list", "--count", "HEAD"]), "3");
}
#[test]
fn non_fast_forward_is_rejected_without_force() {
    let mut f = Fixture::new(true);
    let remote = f._tmp.path().join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare"]);
    git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-u", "origin", "main"]);
    let clone = f._tmp.path().join("clone");
    git(
        f._tmp.path(),
        &[
            "clone",
            "-b",
            "main",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["config", "user.name", "Collate Test"]);
    git(&clone, &["config", "user.email", "collate@example.invalid"]);
    git(&clone, &["config", "commit.gpgsign", "false"]);
    fs::write(clone.join("remote.txt"), "remote").unwrap();
    git(&clone, &["add", "remote.txt"]);
    git(&clone, &["commit", "-m", "remote"]);
    git(&clone, &["push"]);
    let remote_oid = git(&clone, &["rev-parse", "HEAD"]);
    f.staged("local");
    git(&f.repo, &["commit", "-m", "local"]);
    let op = f.call("git.push", json!({"repoId":f.rid,"operationId":id()}));
    assert_eq!(op["state"], "failed");
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), remote_oid);
}
#[test]
fn fresh_database_creates_baseline_schema_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let store = collate_core::store::Store::open(&root).unwrap();
    // 基线一次建全，原先靠增量迁移补上的表必须已经存在。
    let tables: i32 = store
        .db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' \
             AND name IN ('path_tokens','commit_plans','context_evidence')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 3);
    store.set_setting("probe", &json!("kept")).unwrap();
    drop(store);
    // 重复打开同一数据库直接复用，不重复执行建表脚本，已有数据保持原样。
    let store = collate_core::store::Store::open(&root).unwrap();
    assert_eq!(store.setting("probe").unwrap(), json!("kept"));
}

#[test]
fn missing_configured_git_keeps_archived_evidence_available_and_can_recover() {
    let mut f = Fixture::new(true);
    f.staged("snapshot text");
    let snap = f.capture();
    let unavailable = f.call(
        "git.configure",
        json!({"path":f.data.join("not-a-git-binary")}),
    );
    assert!(unavailable["git"].is_null());
    assert!(
        f.service
            .handle("git.status", json!({"repoId":f.rid}))
            .is_err()
    );
    let diff = f.call(
        "snapshot.diff",
        json!({"snapshotId":snap["id"],"pathKey":snap["files"][0]["pathKey"]}),
    );
    assert_eq!(diff["after"]["text"], "snapshot text");
    assert!(f.call("git.configure", json!({"path":null}))["git"].is_object());
    assert_eq!(f.status()["entries"].as_array().unwrap().len(), 1);
}

#[test]
#[cfg(all(unix, not(target_os = "macos")))]
fn non_utf8_path_token_preserves_original_bytes_for_stage_and_diff() {
    use std::os::unix::ffi::OsStringExt;
    let mut f = Fixture::new(true);
    let name = std::ffi::OsString::from_vec(vec![b'r', 0xff, b'.', b't', b'x', b't']);
    fs::write(f.repo.join(&name), "raw-path").unwrap();
    let s = f.status();
    let result = f.call("git.stage", json!({"repoId":f.rid,"files":[{"pathKey":s["entries"][0]["pathKey"]}],"expected":s["expected"],"operationId":id()}));
    assert_eq!(result["state"], "completed");
    let snap = f.capture();
    let diff = f.call(
        "snapshot.diff",
        json!({"snapshotId":snap["id"],"pathKey":snap["files"][0]["pathKey"]}),
    );
    assert_eq!(diff["after"]["text"], "raw-path");
    assert!(f.repo.join(name).exists());
}

#[test]
fn sha256_repository_root_diff_uses_the_correct_empty_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("sha256");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--object-format=sha256", "-b", "main"]);
    git(&repo, &["config", "user.name", "Collate Test"]);
    git(&repo, &["config", "user.email", "collate@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("empty.txt"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "root"]);
    let oid = git(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(oid.len(), 64);
    let mut service = Service::open(&tmp.path().join("data")).unwrap();
    let opened = service
        .handle("workspace.open", json!({"path":repo}))
        .unwrap();
    let repos = service
        .handle(
            "repository.list",
            json!({"workspaceId":opened["workspaceId"]}),
        )
        .unwrap();
    let files = service
        .handle(
            "git.commitFiles",
            json!({"repoId":repos[0]["id"],"commitOid":oid}),
        )
        .unwrap();
    let diff = service
        .handle(
            "git.commitDiff",
            json!({"repoId":repos[0]["id"],"commitOid":oid,"pathKey":files[0]["pathKey"]}),
        )
        .unwrap();
    assert_eq!(diff["before"]["kind"], "absent");
    assert_eq!(diff["after"]["text"], "");
}

#[test]
fn restart_preserves_commit_vs_push_uncertainty_without_replaying() {
    let mut f = Fixture::new(true);
    f.staged("first");
    let plan = f.commit_plan();
    let first = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    f.staged("second");
    let plan = f.commit_plan();
    let second = f.call(
        "commits.execute",
        json!({"planId":plan["id"],"operationId":id()}),
    );
    f.service
        .store
        .db
        .execute(
            "UPDATE git_operations SET state='committing',actual_commit_oid=NULL WHERE id=?1",
            [first["id"].as_str().unwrap()],
        )
        .unwrap();
    f.service
        .store
        .db
        .execute(
            "UPDATE git_operations SET state='pushing' WHERE id=?1",
            [second["id"].as_str().unwrap()],
        )
        .unwrap();
    drop(f.service);
    let mut service = Service::open(&f.data).unwrap();
    assert_eq!(
        service
            .handle("operations.inspect", json!({"operationId":first["id"]}))
            .unwrap()["state"],
        "commit_outcome_unknown"
    );
    let recovered = service
        .handle("operations.inspect", json!({"operationId":second["id"]}))
        .unwrap();
    assert_eq!(recovered["state"], "push_outcome_unknown");
    assert_eq!(recovered["actualCommitOid"], second["actualCommitOid"]);
    assert_eq!(git(&f.repo, &["rev-list", "--count", "HEAD"]), "3");
}

#[test]
fn profile_key_can_be_preserved_cleared_and_disabled() {
    let mut f = Fixture::new(false);
    let profile = f.call(
        "profiles.save",
        json!({"name":"test","config":{},"secretRef":"key"}),
    );
    let pid = &profile["id"];
    f.call("profiles.save", json!({"id":pid,"name":"test","config":{}}));
    assert_eq!(f.call("profiles.list", json!({}))[0]["hasKey"], true);
    f.call(
        "profiles.save",
        json!({"id":pid,"name":"test","config":{},"secretRef":null}),
    );
    assert_eq!(f.call("profiles.list", json!({}))[0]["hasKey"], false);
    f.call(
        "profiles.save",
        json!({"id":pid,"name":"test","config":{},"secretRef":"key"}),
    );
    f.call("profiles.disable", json!({"id":pid}));
    f.call("profiles.save", json!({"id":pid,"name":"test","config":{}}));
    assert_eq!(f.call("profiles.list", json!({}))[0]["hasKey"], false);
}
#[test]
fn snapshot_manifest_tampering_is_rejected() {
    let mut f = Fixture::new(true);
    f.staged("new content");
    let snapshot = f.capture();
    let db = rusqlite::Connection::open(f.data.join("state.sqlite3")).unwrap();
    db.execute("DROP TRIGGER snapshot_immutable", []).unwrap();
    db.execute(
        "UPDATE snapshots SET manifest_json='{}' WHERE id=?1",
        [snapshot["id"].as_str().unwrap()],
    )
    .unwrap();
    let err = f
        .service
        .handle(
            "snapshot.diff",
            json!({"snapshotId":snapshot["id"],"pathKey":snapshot["files"][0]["pathKey"]}),
        )
        .unwrap_err();
    assert_eq!(err.code, "STORAGE_ERROR");
}
#[test]
fn working_context_search_lines_match_frozen_evidence() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("other.txt"), "unrelated content\n").unwrap();
    git(&f.repo, &["add", "other.txt"]);
    f.staged("needle first version\n");
    let snapshot = f.capture();
    let review = f.review(&snapshot);
    let input =
        json!({"reviewId":review["reviewId"],"repoId":f.rid,"source":"working","query":"needle"});
    let found = f.call("context.search", input.clone());
    assert_eq!(found["matches"].as_array().unwrap().len(), 1);
    assert_eq!(
        found["matches"][0]["lines"][0]["text"],
        "needle first version"
    );
    // 未命中文件不得写入 context_evidence 污染证据表。
    let evidence_count: i64 = f
        .service
        .store
        .db
        .query_row(
            "SELECT count(*) FROM context_evidence WHERE review_id=?1",
            [review["reviewId"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(evidence_count, 1);

    fs::write(f.repo.join("file.txt"), "changed after search").unwrap();
    let read = f.call("context.read", json!({"reviewId":review["reviewId"],"repoId":f.rid,"source":"working","pathKey":found["matches"][0]["pathKey"]}));
    assert_eq!(read["blobId"], found["matches"][0]["digest"]);
    assert_eq!(read["text"], "needle first version\n");

    // index 源通过批量读取执行搜索，同样只冻结命中文件。
    let idx_found = f.call(
        "context.search",
        json!({"reviewId":review["reviewId"],"repoId":f.rid,"source":"index","query":"needle"}),
    );
    assert_eq!(idx_found["matches"].as_array().unwrap().len(), 1);
    assert_eq!(
        idx_found["matches"][0]["lines"][0]["text"],
        "needle first version"
    );
    let idx_evidence_count: i64 = f
        .service
        .store
        .db
        .query_row(
            "SELECT count(*) FROM context_evidence WHERE review_id=?1 AND source='index'",
            [review["reviewId"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(idx_evidence_count, 1);
}

#[test]
fn status_does_not_read_large_files_and_never_blocks_on_them() {
    let mut f = Fixture::new(true);
    // 20 MiB 改动文件超过单文件读取上限：状态读取不读内容，也不应报 CONTENT_LIMIT。
    fs::write(f.repo.join("big.bin"), vec![7u8; 20 * 1024 * 1024]).unwrap();
    let s = f.status();
    let entries = s["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["displayPath"], "big.bin");
    assert_eq!(s["expected"]["fingerprint"].as_str().unwrap().len(), 64);
}

#[test]
fn stage_staged_rename_without_old_pathspec() {
    let mut f = Fixture::new(true);
    // 重命名已经落在 index：旧路径既不在 index 也不在工作区，暂存时不能把它写进 pathspec。
    git(&f.repo, &["mv", "file.txt", "renamed.txt"]);
    fs::write(f.repo.join("renamed.txt"), "v2\n").unwrap();
    let s = f.status();
    let entry = s["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "renamed.txt")
        .unwrap()
        .clone();
    let op = f.call(
        "git.stage",
        json!({"repoId":f.rid,"files":[{"pathKey":entry["pathKey"]}],"operationId":id()}),
    );
    assert_eq!(op["state"], "completed");
    assert_eq!(git(&f.repo, &["show", ":renamed.txt"]), "v2");
}
#[test]
fn status_fingerprint_tracks_entry_stat_changes() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("file.txt"), "aaa\n").unwrap();
    let s1 = f.status();
    // 尺寸/mtime 变化仍然会反映到指纹上（UI 据此判断是否需要刷新）。
    fs::write(f.repo.join("file.txt"), "bbb-longer\n").unwrap();
    let s2 = f.status();
    assert_ne!(s1["expected"]["fingerprint"], s2["expected"]["fingerprint"]);
}
#[cfg(unix)]
#[test]
fn status_avoids_ls_files_and_rev_list_and_preserves_upstream_target_ref() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new(true);
    with_remote(&f);
    // with_remote 在另一份克隆里推送了新提交，需先 fetch 更新本地远端跟踪引用，status 才会看到 behind=1。
    git(&f.repo, &["fetch", "origin"]);

    let real_git = f.service.git().unwrap().executable.clone();
    let log_file = f._tmp.path().join("git-argv.log");
    let wrapper = f._tmp.path().join("git-spy");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            log_file.display(),
            real_git.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    f.call("git.configure", json!({"path": wrapper}));
    fs::write(&log_file, "").unwrap();

    let s = f.status();
    assert_eq!(s["upstream"]["remote"], "origin");
    assert_eq!(s["upstream"]["targetRef"], "refs/heads/main");
    assert_eq!(s["upstream"]["ahead"], 0);
    assert_eq!(s["upstream"]["behind"], 1);

    let logged = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    assert!(
        lines.iter().all(|l| !l.contains("ls-files")),
        "status 不应再调用 ls-files: {lines:?}"
    );
    assert!(
        lines.iter().all(|l| !l.contains("rev-list")),
        "status 不应再调用 rev-list: {lines:?}"
    );
    assert!(
        lines.len() <= 6,
        "有上游时单次 status 命令数应 <= 6，实际 {}: {lines:?}",
        lines.len()
    );
}

#[test]
fn commit_detail_returns_full_message_stat_and_full_refs() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("file.txt"), "v1\nv2\nv3\n").unwrap();
    git(&f.repo, &["add", "file.txt"]);
    git(
        &f.repo,
        &[
            "commit",
            "-m",
            "feat: expand file\n\n- add line two\n- add line three",
        ],
    );
    let oid = git(&f.repo, &["rev-parse", "HEAD"]);
    let detail = f.call(
        "git.commitDetail",
        json!({"repoId": f.rid, "commitOid": oid}),
    );
    assert_eq!(detail["oid"], oid);
    assert_eq!(detail["author"], "Collate Test");
    assert_eq!(detail["email"], "collate@example.invalid");
    assert_eq!(detail["subject"], "feat: expand file");
    assert!(
        detail["message"]
            .as_str()
            .unwrap()
            .contains("- add line two")
    );
    assert!(detail["stat"].as_str().unwrap().contains("1 file changed"));
    assert!(detail["refs"].as_str().unwrap().contains("refs/heads/main"));
}

#[test]
fn commit_snapshot_locks_diff_and_context_to_commit_tree_and_blocks_working() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("file.txt"), "v2 commit\n").unwrap();
    git(&f.repo, &["add", "file.txt"]);
    git(&f.repo, &["commit", "-m", "feat: historical change"]);
    let commit_oid = git(&f.repo, &["rev-parse", "HEAD"]);

    // 之后继续修改工作区与暂存区，不应污染历史提交快照或历史上下文树。
    fs::write(f.repo.join("file.txt"), "v3 newer staged\n").unwrap();
    git(&f.repo, &["add", "file.txt"]);
    fs::write(f.repo.join("file.txt"), "v4 unstaged\n").unwrap();

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({"workspaceId": f.ws, "repositories": [{"repoId": f.rid, "commitOid": commit_oid}]}),
    );
    let snap = &snaps[0];
    assert_eq!(snap["targetKind"], "commit");
    assert_eq!(snap["commitOid"], commit_oid);
    assert_eq!(snap["commitSubject"], "feat: historical change");

    let diff = f.call(
        "snapshot.diff",
        json!({"snapshotId": snap["id"], "pathKey": snap["files"][0]["pathKey"]}),
    );
    assert_eq!(diff["before"]["text"], "v1\n");
    assert_eq!(diff["after"]["text"], "v2 commit\n");

    let review = f.review(snap);
    let listed = f.call(
        "context.list",
        json!({"reviewId": review["reviewId"], "repoId": f.rid, "source": "index"}),
    );
    let key = listed["items"][0]["pathKey"].as_str().unwrap();
    let read_index = f.call(
        "context.read",
        json!({"reviewId": review["reviewId"], "repoId": f.rid, "source": "index", "pathKey": key}),
    );
    assert_eq!(read_index["text"], "v2 commit\n");

    let err = f
        .service
        .handle(
            "context.read",
            json!({"reviewId": review["reviewId"], "repoId": f.rid, "source": "working", "pathKey": key}),
        )
        .unwrap_err();
    assert_eq!(err.code, "FORBIDDEN_PATH");
}

#[test]
fn batch_report_deletion_removes_selected_reports_and_retains_snapshots() {
    let mut f = Fixture::new(true);
    f.staged("v2");
    let snap1 = f.capture();
    let task1 = f.review(&snap1);
    let r1 = f.call(
        "reviews.finish",
        json!({"reviewId":task1["reviewId"],"expectedVersion":1,"rawMarkdown":"# r1","coverage":{"complete":true,"provided":[{"snapshotId":snap1["id"],"pathKey":snap1["files"][0]["pathKey"]}],"omitted":[]},"metadata":{}}),
    );
    f.staged("v3");
    let snap2 = f.capture();
    let task2 = f.review(&snap2);
    let r2 = f.call(
        "reviews.finish",
        json!({"reviewId":task2["reviewId"],"expectedVersion":1,"rawMarkdown":"# r2","coverage":{"complete":true,"provided":[{"snapshotId":snap2["id"],"pathKey":snap2["files"][0]["pathKey"]}],"omitted":[]},"metadata":{}}),
    );
    assert_eq!(
        f.call("reports.list", json!({"workspaceId": f.ws}))["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let deleted = f.call(
        "reports.deleteBatch",
        json!({"reportIds": [r1["reportId"], r2["reportId"]]}),
    );
    assert_eq!(deleted["deleted"], 2);
    assert_eq!(
        f.call("reports.list", json!({"workspaceId": f.ws}))["items"],
        json!([])
    );
    assert_eq!(
        f.call("snapshot.get", json!({"snapshotId": snap1["id"]}))["id"],
        snap1["id"]
    );
}

#[test]
fn profile_save_accepts_multi_model_and_preset_fields() {
    let mut f = Fixture::new(false);
    let saved = f.call(
        "profiles.save",
        json!({
            "name": "DeepSeek",
            "config": {
                "provider": "deepseek",
                "presetId": "deepseek",
                "baseUrl": "https://api.deepseek.com",
                "model": "deepseek-flash",
                "models": ["deepseek-flash", "deepseek-v4-pro"],
                "maxInputBytes": 4000000,
                "maxOutputTokens": 32768,
                "maxToolCalls": 48,
                "timeoutSeconds": 240,
                "exclusions": [".env*"],
                "thinking": "default"
            }
        }),
    );
    let listed = f.call("profiles.list", json!({}));
    assert_eq!(listed[0]["id"], saved["id"]);
    assert_eq!(
        listed[0]["config"]["models"],
        json!(["deepseek-flash", "deepseek-v4-pro"])
    );
    assert_eq!(listed[0]["config"]["presetId"], "deepseek");
}

#[test]
fn profile_save_persists_auth_mode_and_rejects_secret_fields() {
    let mut f = Fixture::new(false);
    let saved = f.call(
        "profiles.save",
        json!({
            "name": "Env Provider",
            "config": {
                "provider": "deepseek",
                "baseUrl": "https://api.deepseek.com",
                "model": "deepseek-flash",
                "authMode": "env",
                "envVar": "DEEPSEEK_API_KEY",
                "maxInputBytes": 2000000,
                "maxOutputTokens": 16384,
                "maxToolCalls": 48,
                "timeoutSeconds": 240,
                "exclusions": [".env*"],
                "thinking": "default"
            }
        }),
    );
    let listed = f.call("profiles.list", json!({}));
    assert_eq!(listed[0]["id"], saved["id"]);
    assert_eq!(listed[0]["config"]["authMode"], "env");
    assert_eq!(listed[0]["config"]["envVar"], "DEEPSEEK_API_KEY");

    // 纵深防御：config 白名单严禁接受 apiKey 等明文字段落入 SQLite。
    let err = f
        .service
        .handle(
            "profiles.save",
            json!({
                "name": "Bad Provider",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "m",
                    "apiKey": "should-never-be-stored"
                }
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "INVALID_ARGUMENT");

    // secretMap 与 credential 单条查询仅返回活跃 profile 的配置与引用；重复或未知 id 禁用报错 NOT_FOUND。
    let stored = f.call(
        "profiles.save",
        json!({
            "name": "Stored",
            "config": {
                "provider": "deepseek",
                "baseUrl": "https://api.deepseek.com",
                "model": "deepseek-flash",
                "authMode": "stored"
            },
            "secretRef": "ref-1"
        }),
    );
    let sid = stored["id"].as_str().unwrap();
    assert_eq!(f.call("profiles.secretMap", json!({}))[sid], "ref-1");
    let cred = f.call("profiles.credential", json!({"id": sid}));
    assert_eq!(cred["secretRef"], "ref-1");
    assert_eq!(cred["config"]["authMode"], "stored");
    f.call("profiles.disable", json!({"id": sid}));
    assert!(f.call("profiles.credential", json!({"id": sid})).is_null());
    let dup = f
        .service
        .handle("profiles.disable", json!({"id": sid}))
        .unwrap_err();
    assert_eq!(dup.code, "NOT_FOUND");

    // modelSettings 持久化往返与嵌套白名单校验。
    let with_ms = f.call(
        "profiles.save",
        json!({
            "name": "Multi Model Provider",
            "config": {
                "provider": "compatible",
                "baseUrl": "https://openrouter.ai/api/v1",
                "model": "google/gemini-4-neon",
                "models": ["google/gemini-4-neon", "deepseek/deepseek-chat"],
                "modelSettings": {
                    "google/gemini-4-neon": {
                        "thinking": "xhigh",
                        "maxConcurrency": 2
                    },
                    "openai/gpt-6.2-sol": {
                        "thinking": "max",
                        "maxConcurrency": 0
                    },
                    "deepseek/deepseek-chat": {
                        "contextTokens": 128000,
                        "contextSource": "remote",
                        "maxOutputTokens": 8192,
                        "thinking": "disabled",
                        "toolsEnabled": false
                    }
                },
                "maxInputBytes": 4000000,
                "maxOutputTokens": 32768,
                "maxToolCalls": 48,
                "maxConcurrency": 3,
                "timeoutSeconds": 240,
                "exclusions": [],
                "thinking": "default"
            }
        }),
    );
    let ms_cred = f.call("profiles.credential", json!({"id": with_ms["id"]}));
    assert_eq!(ms_cred["config"]["maxConcurrency"], 3);
    assert_eq!(
        ms_cred["config"]["modelSettings"]["google/gemini-4-neon"]["thinking"],
        "xhigh"
    );
    assert_eq!(
        ms_cred["config"]["modelSettings"]["google/gemini-4-neon"]["maxConcurrency"],
        2
    );
    assert_eq!(
        ms_cred["config"]["modelSettings"]["openai/gpt-6.2-sol"]["thinking"],
        "max"
    );
    assert_eq!(
        ms_cred["config"]["modelSettings"]["openai/gpt-6.2-sol"]["maxConcurrency"],
        0
    );
    assert_eq!(
        ms_cred["config"]["modelSettings"]["deepseek/deepseek-chat"]["contextTokens"],
        128000
    );
    assert_eq!(
        ms_cred["config"]["modelSettings"]["deepseek/deepseek-chat"]["toolsEnabled"],
        false
    );

    let bad_top_conc = f
        .service
        .handle(
            "profiles.save",
            json!({
                "name": "Bad Top Concurrency",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "m",
                    "maxConcurrency": 9
                }
            }),
        )
        .unwrap_err();
    assert_eq!(bad_top_conc.code, "INVALID_ARGUMENT");

    let bad_model_conc = f
        .service
        .handle(
            "profiles.save",
            json!({
                "name": "Bad Model Concurrency",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "m",
                    "modelSettings": {
                        "m": { "maxConcurrency": 12 }
                    }
                }
            }),
        )
        .unwrap_err();
    assert_eq!(bad_model_conc.code, "INVALID_ARGUMENT");

    let bad_thinking = f
        .service
        .handle(
            "profiles.save",
            json!({
                "name": "Bad Thinking",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "m",
                    "modelSettings": {
                        "m": { "thinking": "turbo" }
                    }
                }
            }),
        )
        .unwrap_err();
    assert_eq!(bad_thinking.code, "INVALID_ARGUMENT");

    let bad_top_thinking = f
        .service
        .handle(
            "profiles.save",
            json!({
                "name": "Bad Top Thinking",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "m",
                    "thinking": "turbo"
                }
            }),
        )
        .unwrap_err();
    assert_eq!(bad_top_thinking.code, "INVALID_ARGUMENT");

    let bad_ms = f
        .service
        .handle(
            "profiles.save",
            json!({
                "name": "Bad Nested",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "m",
                    "modelSettings": {
                        "m": { "apiKey": "secret-leak" }
                    }
                }
            }),
        )
        .unwrap_err();
    assert_eq!(bad_ms.code, "INVALID_ARGUMENT");
}

#[test]
fn reset_soft_undoes_last_commit_keeps_staged_changes_and_is_idempotent() {
    let mut f = Fixture::new(true);
    let initial_head = git(&f.repo, &["rev-parse", "HEAD"]);
    f.staged("v2\n");
    git(&f.repo, &["commit", "-m", "second"]);
    let second_head = git(&f.repo, &["rev-parse", "HEAD"]);
    assert_ne!(second_head, initial_head);

    let params = json!({
        "repoId": f.rid,
        "operationId": id(),
        "mode": "soft",
        "expectedHeadOid": second_head,
    });
    let op = f.call("git.reset", params.clone());
    assert_eq!(op["state"], "completed", "{op}");
    assert_eq!(op["actualCommitOid"], initial_head);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), initial_head);
    // 改动退回暂存区且工作区完整保留。
    assert_eq!(git(&f.repo, &["show", ":file.txt"]), "v2");
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v2\n");
    // 同一 operationId 重放幂等，不会再次回退。
    assert_eq!(f.call("git.reset", params), op);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), initial_head);
}

#[test]
fn reset_hard_undoes_last_commit_and_discards_changes() {
    let mut f = Fixture::new(true);
    let initial_head = git(&f.repo, &["rev-parse", "HEAD"]);
    f.staged("v2\n");
    git(&f.repo, &["commit", "-m", "second"]);
    let second_head = git(&f.repo, &["rev-parse", "HEAD"]);

    let op = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": second_head,
        }),
    );
    assert_eq!(op["state"], "completed", "{op}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), initial_head);
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v1\n");
    assert_eq!(git(&f.repo, &["status", "--short"]), "");
}

#[test]
fn reset_hard_requires_confirmation_before_discarding_tracked_changes() {
    let mut f = Fixture::new(true);
    let initial_head = git(&f.repo, &["rev-parse", "HEAD"]);
    f.staged("v2\n");
    git(&f.repo, &["commit", "-m", "second"]);
    let second_head = git(&f.repo, &["rev-parse", "HEAD"]);
    // 提交后继续修改同一个已跟踪文件（未暂存），Hard Reset 会一并丢弃。
    fs::write(f.repo.join("file.txt"), "v3\n").unwrap();

    let refused = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": second_head,
        }),
    );
    assert_eq!(refused["state"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "WORKTREE_DIRTY");
    assert_eq!(refused["error"]["params"]["count"], "1");
    // 未确认时 HEAD 与工作区都保持原样。
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), second_head);
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v3\n");

    // 只确认了 0 个文件（打开弹窗后又有文件变脏）时仍拒绝，避免丢弃用户没看到的改动。
    let stale = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": second_head,
            "confirmDiscard": true,
            "confirmDiscardCount": 0,
        }),
    );
    assert_eq!(stale["state"], "failed", "{stale}");
    assert_eq!(stale["error"]["code"], "WORKTREE_DIRTY");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), second_head);
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v3\n");

    // 显式确认后才执行，未提交修改随提交一起被丢弃。
    let op = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": second_head,
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(op["state"], "completed", "{op}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), initial_head);
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v1\n");
}

#[test]
fn hard_reset_rename_counts_match_status_when_diff_renames_disabled() {
    let mut f = Fixture::new(true);
    let initial_head = git(&f.repo, &["rev-parse", "HEAD"]);
    f.staged("v2\n");
    git(&f.repo, &["commit", "-m", "second"]);
    let second_head = git(&f.repo, &["rev-parse", "HEAD"]);
    // 复现 status.renames=true + diff.renames=false：diff HEAD 把重命名算成两条，
    // status 仍是一条。
    git(&f.repo, &["config", "diff.renames", "false"]);
    git(&f.repo, &["config", "status.renames", "true"]);
    git(&f.repo, &["mv", "file.txt", "renamed.txt"]);

    let op = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": second_head,
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(op["state"], "completed", "{op}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), initial_head);
    assert_eq!(fs::read_to_string(f.repo.join("file.txt")).unwrap(), "v1\n");
    assert!(!f.repo.join("renamed.txt").exists());
}

#[test]
fn reset_rejects_stale_expected_head_oid_and_root_commit() {
    let mut f = Fixture::new(true);
    let initial_head = git(&f.repo, &["rev-parse", "HEAD"]);
    // 仓库首个提交没有 HEAD~1，应明确返回 NO_PARENT_COMMIT。
    let root_op = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "soft",
            "expectedHeadOid": initial_head,
        }),
    );
    assert_eq!(root_op["state"], "failed");
    assert_eq!(root_op["error"]["code"], "NO_PARENT_COMMIT");

    // HEAD 已前移时，旧 expectedHeadOid 必须被拒绝以免误撤新提交。
    f.staged("v2\n");
    git(&f.repo, &["commit", "-m", "second"]);
    let second_head = git(&f.repo, &["rev-parse", "HEAD"]);
    f.staged("v3\n");
    git(&f.repo, &["commit", "-m", "third"]);
    let third_head = git(&f.repo, &["rev-parse", "HEAD"]);
    let stale_op = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "soft",
            "expectedHeadOid": second_head,
        }),
    );
    assert_eq!(stale_op["state"], "failed");
    assert_eq!(stale_op["error"]["code"], "STATE_CHANGED");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), third_head);
}

#[test]
fn repository_tree_and_codebase_review_filter_directories_slice_lines_and_freeze_evidence() {
    let mut f = Fixture::new(true);
    fs::create_dir_all(f.repo.join("src/auth")).unwrap();
    fs::create_dir_all(f.repo.join("docs")).unwrap();
    fs::write(
        f.repo.join("src/auth/guard.ts"),
        "line1\nline2\nline3\nline4\nline5\n",
    )
    .unwrap();
    fs::write(f.repo.join("docs/guide.md"), "# Guide\n").unwrap();
    fs::write(f.repo.join(".env"), "SECRET=123\n").unwrap();

    // working 模式包含未提交文件，并按 exclusions 排除 .env。
    let working_tree = f.call(
        "repository.tree",
        json!({"repoId": f.rid, "source": "working", "exclusions": [".env*"]}),
    );
    assert_eq!(working_tree["totalFiles"], 3);
    assert_eq!(working_tree["excludedCount"], 1);
    let dirs = working_tree["directories"].as_array().unwrap();
    assert!(
        dirs.iter()
            .any(|d| d["path"] == "src" && d["fileCount"] == 1)
    );
    assert!(
        dirs.iter()
            .any(|d| d["path"] == "src/auth" && d["fileCount"] == 1)
    );
    assert!(
        dirs.iter()
            .any(|d| d["path"] == "docs" && d["fileCount"] == 1)
    );

    // head 模式仅包含已提交文件（file.txt）。
    let head_tree = f.call(
        "repository.tree",
        json!({"repoId": f.rid, "source": "head", "exclusions": [".env*"]}),
    );
    assert_eq!(head_tree["totalFiles"], 1);
    assert_eq!(head_tree["directories"].as_array().unwrap().len(), 0);

    // 发起带目录过滤（仅 src/auth）的 codebase 审查，并验证客户端预分配的 UUID reviewId 被原样持久化。
    let profile = f.profile();
    let bad_id_err = f
        .service
        .handle(
            "reviews.create",
            json!({
                "reviewId": "not-a-uuid",
                "workspaceId": f.ws,
                "mode": "codebase",
                "targets": [{"repoId": f.rid, "source": "working", "paths": ["src/auth"]}],
                "intent": "检查认证模块",
                "profileId": profile,
                "policy": {"exclusions": [".env*"]},
            }),
        )
        .unwrap_err();
    assert_eq!(bad_id_err.code, "INVALID_ARGUMENT");

    let custom_review_id = "22222222-2222-4222-8222-222222222222";
    let review = f.call(
        "reviews.create",
        json!({
            "reviewId": custom_review_id,
            "workspaceId": f.ws,
            "mode": "codebase",
            "targets": [{"repoId": f.rid, "source": "working", "paths": ["src/auth"]}],
            "intent": "检查认证模块",
            "profileId": profile,
            "policy": {"exclusions": [".env*"]},
        }),
    );
    assert_eq!(review["taskId"], custom_review_id);
    assert_eq!(review["reviewId"], custom_review_id);
    assert_eq!(review["manifest"][0]["totalFiles"], 1);

    let listed = f.call(
        "context.list",
        json!({"reviewId": review["reviewId"], "repoId": f.rid}),
    );
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["path"], "src/auth/guard.ts");

    // 按行号切片读取，并冻结证据 blob。
    let key = items[0]["pathKey"].as_str().unwrap();
    let sliced = f.call(
        "context.read",
        json!({"reviewId": review["reviewId"], "repoId": f.rid, "pathKey": key, "startLine": 2, "endLine": 4}),
    );
    assert_eq!(sliced["text"], "line2\nline3\nline4");
    assert_eq!(sliced["totalLines"], 5);
    assert_eq!(sliced["startLine"], 2);
    assert_eq!(sliced["endLine"], 4);
    assert_eq!(sliced["nextStartLine"], 5);

    // 修改磁盘文件后，报告归档并通过 reports.readFile 读取时应命中冻结证据。
    fs::write(f.repo.join("src/auth/guard.ts"), "mutated later\n").unwrap();
    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": review["reviewId"],
            "expectedVersion": 1,
            "rawMarkdown": "# 仓库代码审查\n\n见 [src/auth/guard.ts](src/auth/guard.ts#L2)。\n",
            "coverage": {"complete": false, "provided": [], "omitted": [], "limitations": []},
            "metadata": {"reviewTarget": {"kind": "codebase", "items": [{"repoId": f.rid, "repoName": "repo", "commitOid": null, "commitSubject": null, "fileCount": 1, "source": "working", "paths": ["src/auth"]}]}},
        }),
    );
    let report_id = finished["reportId"].as_str().unwrap();
    let evidence = f.call(
        "reports.readFile",
        json!({"reportId": report_id, "repoId": f.rid, "path": "src/auth/guard.ts"}),
    );
    assert_eq!(evidence["text"], "line1\nline2\nline3\nline4\nline5\n");

    // 排除规则中的敏感文件仍不可通过 reports.readFile 读取。
    let denied = f
        .service
        .handle(
            "reports.readFile",
            json!({"reportId": report_id, "repoId": f.rid, "path": ".env"}),
        )
        .unwrap_err();
    assert_eq!(denied.code, "EXCLUDED_CONTENT");

    // 目录范围外文件同样不可通过 reports.readFile 读取（与 context.read 保持同一范围语义）。
    let out_of_scope = f
        .service
        .handle(
            "reports.readFile",
            json!({"reportId": report_id, "repoId": f.rid, "path": "docs/readme.md"}),
        )
        .unwrap_err();
    assert_eq!(out_of_scope.code, "FORBIDDEN_PATH");

    // Core 侧同样禁止通过 settings.set 直接覆盖内部键 gitPath。
    let forbidden_setting = f
        .service
        .handle(
            "settings.set",
            json!({"key": "gitPath", "value": "/tmp/evil.sh"}),
        )
        .unwrap_err();
    assert_eq!(forbidden_setting.code, "FORBIDDEN_IPC");
}

#[test]
fn message_rules_migrate_legacy_formats_and_sample_commits() {
    let mut f = Fixture::new(true);

    // 1. 默认提交规则为简化自然语言文本并自带输出示例。
    let default_rule = f.call("rules.get", json!({"repoId": null, "kind": "message"}));
    let prompt = default_rule["content"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Conventional Commits"));
    assert!(prompt.contains("输出示例"));

    // 2. 空白提交规则必须被拒绝。
    let empty_err = f
        .service
        .handle(
            "rules.save",
            json!({"repoId": f.rid, "kind": "message", "expectedVersion": 0, "content": {"prompt": "   \n"}}),
        )
        .unwrap_err();
    assert_eq!(empty_err.code, "INVALID_ARGUMENT");

    // 3. 模拟老数据库里未修改的旧版 7 字段全局默认规则，重新打开服务时自动升级为新版默认规则。
    let legacy_default = json!({
        "format": "conventional",
        "language": "zh-CN",
        "scopeStrategy": "infer",
        "fixedScope": "",
        "subjectGuidance": "说明实际变化，简洁准确",
        "bodyGuidance": "必要时解释动机，不编造验证结果",
        "customInstructions": ""
    })
    .to_string();
    let legacy_global_ver = id();
    f.service
        .store
        .db
        .execute(
            "INSERT INTO rule_versions (id,kind,content_json,content_hash,parent_id,source,created_at) VALUES (?1,'message',?2,'legacy-default-hash',NULL,'manual','2026-01-01T00:00:00Z')",
            rusqlite::params![&legacy_global_ver, &legacy_default],
        )
        .unwrap();
    f.service
        .store
        .db
        .execute(
            "UPDATE rule_bindings SET rule_version_id=?1 WHERE scope_kind='global' AND rule_kind='message'",
            [&legacy_global_ver],
        )
        .unwrap();
    let reopened = Service::open(&f.data).unwrap();
    let upgraded = reopened.rule(None, "message").unwrap();
    assert!(
        upgraded.content["prompt"]
            .as_str()
            .unwrap()
            .contains("输出示例")
    );

    // 4. 模拟仓库自定义的旧版 7 字段规则，读取时应无损迁移为可读自然语言。
    let legacy_custom = json!({
        "format": "custom",
        "language": "zh-CN",
        "scopeStrategy": "fixed",
        "fixedScope": "order",
        "subjectGuidance": "标题写清业务动作",
        "bodyGuidance": "列明接口变化",
        "customInstructions": "附上对应中文模块名"
    })
    .to_string();
    let ver_id = id();
    let bind_id = id();
    f.service
        .store
        .db
        .execute(
            "INSERT INTO rule_versions (id,kind,content_json,content_hash,parent_id,source,created_at) VALUES (?1,'message',?2,'hash',NULL,'manual','2026-01-01T00:00:00Z')",
            rusqlite::params![&ver_id, &legacy_custom],
        )
        .unwrap();
    f.service
        .store
        .db
        .execute(
            "INSERT INTO rule_bindings VALUES (?1,'repository',?2,'message',?3,1,'2026-01-01T00:00:00Z')",
            rusqlite::params![&bind_id, &f.rid, &ver_id],
        )
        .unwrap();
    let migrated = f.call("rules.get", json!({"repoId": f.rid, "kind": "message"}));
    let migrated_prompt = migrated["content"]["prompt"].as_str().unwrap();
    assert!(migrated_prompt.contains("固定使用 scope：order"));
    assert!(migrated_prompt.contains("标题写清业务动作"));
    assert!(migrated_prompt.contains("附上对应中文模块名"));

    // 5. git.commitSamples 应跳过合并提交，并保留完整多行提交消息与改动文件路径。
    fs::create_dir_all(f.repo.join("src/order")).unwrap();
    fs::write(f.repo.join("src/order/service.ts"), "export const v = 1;\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(
        &f.repo,
        &[
            "commit",
            "-m",
            "feat(order): 支持订单超时取消\n\n- 新增超时扫描任务\n- 记录取消原因",
        ],
    );
    git(&f.repo, &["checkout", "-b", "topic"]);
    fs::write(f.repo.join("topic.txt"), "topic\n").unwrap();
    git(&f.repo, &["add", "topic.txt"]);
    git(&f.repo, &["commit", "-m", "chore: 分支临时改动"]);
    git(&f.repo, &["checkout", "main"]);
    fs::write(f.repo.join("main.txt"), "main\n").unwrap();
    git(&f.repo, &["add", "main.txt"]);
    git(&f.repo, &["commit", "-m", "fix(core): 修复主干边界问题"]);
    git(
        &f.repo,
        &["merge", "--no-ff", "topic", "-m", "Merge branch 'topic'"],
    );

    let sampled = f.call("git.commitSamples", json!({"repoId": f.rid, "limit": 10}));
    assert_eq!(sampled["repoName"], "repo");
    let list = sampled["samples"].as_array().unwrap();
    assert!(
        list.iter()
            .all(|item| item["subject"].as_str().unwrap() != "Merge branch 'topic'")
    );
    let order_commit = list
        .iter()
        .find(|item| item["subject"] == "feat(order): 支持订单超时取消")
        .unwrap();
    assert!(
        order_commit["message"]
            .as_str()
            .unwrap()
            .contains("- 新增超时扫描任务")
    );
    assert_eq!(order_commit["fileCount"], 1);
    assert_eq!(order_commit["files"][0], "src/order/service.ts");
}

#[test]
fn deleted_repository_is_pruned_automatically_and_preserves_archived_reports() {
    let mut f = Fixture::new(true);
    let second = f.workspace.join("second");
    init(&second);
    fs::write(second.join("hello.txt"), "v1\n").unwrap();
    git(&second, &["add", "hello.txt"]);
    git(&second, &["commit", "-m", "init second"]);

    // 刷新列表时应自动发现新创建的第二层仓库，无需先手动重扫。
    let repos = f.call("repository.list", json!({"workspaceId": f.ws}));
    assert_eq!(repos.as_array().unwrap().len(), 2);

    // 对首个仓库发起并完成审查（或审查进行到一半时仓库被删除，也仍能基于冻结快照完成归档）。
    f.staged("v2\n");
    let snap = f.capture();
    let task = f.review(&snap);

    // 手动从磁盘删除首个仓库文件夹。
    fs::remove_dir_all(&f.repo).unwrap();

    // 调用 repository.list（刷新仓库）应自动移除已删除仓库，只保留 second。
    let remaining = f.call("repository.list", json!({"workspaceId": f.ws}));
    let list = remaining.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["displayName"], "second");

    // workspace.list 的 repositoryIds 也已同步清理。
    let workspaces = f.call("workspace.list", json!({}));
    let ws_item = workspaces
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == f.ws)
        .unwrap();
    assert_eq!(ws_item["repositoryIds"].as_array().unwrap().len(), 1);

    // 进行中的审查任务仍可基于冻结快照归档报告，历史快照完整可读。
    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": task["reviewId"],
            "expectedVersion": 1,
            "rawMarkdown": "# 已删除仓库的归档报告",
            "coverage": {
                "complete": true,
                "provided": [{"snapshotId": snap["id"], "pathKey": snap["files"][0]["pathKey"]}],
                "omitted": []
            },
            "metadata": {}
        }),
    );
    let report = f.call("reports.get", json!({"reportId": finished["reportId"]}));
    assert_eq!(report["rawMarkdown"], "# 已删除仓库的归档报告");
    let diff = f.call(
        "snapshot.diff",
        json!({"snapshotId": snap["id"], "pathKey": snap["files"][0]["pathKey"]}),
    );
    assert_eq!(diff["after"]["text"], "v2\n");

    // 仅删除 .git 目录（目录本身保留但不再是 Git 仓库）同样应自动移出列表。
    fs::remove_dir_all(second.join(".git")).unwrap();
    let empty = f.call("repository.list", json!({"workspaceId": f.ws}));
    assert_eq!(empty.as_array().unwrap().len(), 0);
}

#[test]
fn discovery_defaults_to_two_levels_and_strips_legacy_verbatim_display_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_root = tmp.path().join("ws");
    let data = tmp.path().join("data");

    // 构造两层布局（根仓库 + 直接子目录 alpha / beta）以及第三层嵌套与跳过目录。
    init(&ws_root);
    init(&ws_root.join("alpha"));
    init(&ws_root.join("beta"));
    init(&ws_root.join("work").join("upstream").join("inner"));
    init(&ws_root.join(".hidden-repo"));
    init(&ws_root.join("node_modules").join("dep-repo"));

    let mut service = Service::open(&data).unwrap();
    let opened = service
        .handle("workspace.open", json!({"path": ws_root}))
        .unwrap();
    let ws = opened["workspaceId"].as_str().unwrap().to_string();
    assert_eq!(opened["discovery"]["complete"], true);
    assert_eq!(opened["discovery"]["limitations"], json!([]));

    let repos = service
        .handle("repository.list", json!({"workspaceId": ws}))
        .unwrap();
    let mut names: Vec<String> = repos
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["displayName"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["alpha", "beta", "ws"]);

    // 磁盘新增直接子目录仓库 gamma 与第三层仓库 deep/nested/extra：
    // 直接 repository.list 应自动发现 gamma，且不发现第三层 extra。
    init(&ws_root.join("gamma"));
    init(&ws_root.join("deep").join("nested").join("extra"));
    let synced = service
        .handle("repository.list", json!({"workspaceId": ws}))
        .unwrap();
    let mut synced_names: Vec<String> = synced
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["displayName"].as_str().unwrap().to_string())
        .collect();
    synced_names.sort();
    assert_eq!(synced_names, vec!["alpha", "beta", "gamma", "ws"]);

    // 模拟老数据库里已写入的 Windows verbatim 展示路径（\\?\D:\...），读取接口应自动清洗。
    service
        .store
        .db
        .execute(
            "UPDATE workspaces SET root_display_path=?1 WHERE id=?2",
            rusqlite::params![r"\\?\D:\MySpace\ws", &ws],
        )
        .unwrap();
    service
        .store
        .db
        .execute(
            "UPDATE repositories SET root_display_path=?1 WHERE display_name='alpha'",
            [r"\\?\D:\MySpace\ws\alpha"],
        )
        .unwrap();
    let workspaces = service.handle("workspace.list", json!({})).unwrap();
    assert_eq!(workspaces[0]["rootDisplayPath"], r"D:\MySpace\ws");
    let cleaned_repos = service
        .handle("repository.list", json!({"workspaceId": ws}))
        .unwrap();
    let alpha = cleaned_repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["displayName"] == "alpha")
        .unwrap();
    assert_eq!(alpha["rootDisplayPath"], r"D:\MySpace\ws\alpha");
}

#[test]
fn codebase_review_enforces_dir_scope_coverage_evidence_and_preferred_source() {
    let mut f = Fixture::new(true);
    fs::create_dir_all(f.repo.join("src/auth")).unwrap();
    fs::create_dir_all(f.repo.join("src/billing")).unwrap();
    fs::write(f.repo.join("src/auth/guard.ts"), "committed-version\n").unwrap();
    fs::write(f.repo.join("src/billing/pay.ts"), "billing-secret\n").unwrap();
    git(&f.repo, &["add", "src/auth/guard.ts", "src/billing/pay.ts"]);
    git(&f.repo, &["commit", "-m", "feat: add auth and billing"]);
    // 工作区修改 src/auth/guard.ts，使 index 与 working 版本不同。
    fs::write(f.repo.join("src/auth/guard.ts"), "working-version\n").unwrap();

    // 预先为范围外文件生成合法 pathKey（模拟同一仓库其他流程已登记过的 token）。
    let out_of_scope_key = f
        .service
        .store
        .token(&f.rid, b"src/billing/pay.ts")
        .unwrap();

    let profile = f.profile();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "mode": "codebase",
            "targets": [{"repoId": f.rid, "source": "working", "paths": ["src/auth"]}],
            "intent": "仅审查认证目录",
            "profileId": profile,
            "policy": {"exclusions": [".env*"]},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    // 1. context.read 必须强制目录范围前缀，拒绝范围外已存在的合法 pathKey。
    let err = f
        .service
        .handle(
            "context.read",
            json!({"reviewId": review_id, "repoId": f.rid, "pathKey": out_of_scope_key}),
        )
        .unwrap_err();
    assert_eq!(err.code, "FORBIDDEN_PATH");

    let listed = f.call(
        "context.list",
        json!({"reviewId": review_id, "repoId": f.rid}),
    );
    let guard_key = listed["items"][0]["pathKey"].as_str().unwrap().to_string();

    // 2. 尚未冻结读取证据前，伪造 provided 声明 complete=true 必须被拒绝。
    let fake_err = f
        .service
        .handle(
            "reviews.finish",
            json!({
                "reviewId": review_id,
                "expectedVersion": 1,
                "rawMarkdown": "# forged",
                "coverage": {
                    "complete": true,
                    "provided": [{"repoId": f.rid, "pathKey": guard_key}],
                    "omitted": []
                },
                "metadata": {}
            }),
        )
        .unwrap_err();
    assert_eq!(fake_err.code, "INVALID_ARGUMENT");
    assert_eq!(
        fake_err.i18n_key.as_deref(),
        Some("reviews.coverageMismatch")
    );

    // 3. 先冻结 index 版本，再冻结主基准 working 版本；随后再修改磁盘文件。
    let idx_read = f.call(
        "context.read",
        json!({"reviewId": review_id, "repoId": f.rid, "pathKey": guard_key, "source": "index"}),
    );
    assert_eq!(idx_read["text"], "committed-version");
    let work_read = f.call(
        "context.read",
        json!({"reviewId": review_id, "repoId": f.rid, "pathKey": guard_key, "source": "working"}),
    );
    assert_eq!(work_read["text"], "working-version");
    fs::write(f.repo.join("src/auth/guard.ts"), "after-review-edit\n").unwrap();

    // 4. 有真实冻结证据后，complete=true 归档通过；reports.readFile 优先命中报告主基准 working 版本。
    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": review_id,
            "expectedVersion": 1,
            "rawMarkdown": "# ok",
            "coverage": {
                "complete": true,
                "provided": [{"repoId": f.rid, "pathKey": guard_key}],
                "omitted": []
            },
            "metadata": {}
        }),
    );
    let report_id = finished["reportId"].as_str().unwrap();
    let evidence = f.call(
        "reports.readFile",
        json!({"reportId": report_id, "repoId": f.rid, "path": "src/auth/guard.ts"}),
    );
    assert_eq!(evidence["text"], "working-version\n");
}

#[test]
fn stage_operation_marks_failed_when_git_is_unavailable() {
    let mut f = Fixture::new(true);
    let status = f.call("git.status", json!({"repoId": f.rid}));
    assert_eq!(status["repoId"], f.rid);
    fs::write(f.repo.join("file.txt"), "dirty\n").unwrap();
    let status = f.call("git.status", json!({"repoId": f.rid}));
    let path_key = status["entries"][0]["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    // 指向不存在的 Git 路径使 Service::git() 返回 GIT_NOT_FOUND。
    let cap = f.call(
        "git.configure",
        json!({"path": "/nonexistent-collate-git-binary"}),
    );
    assert!(cap["git"].is_null());

    let op_id = id();
    let req = json!({
        "repoId": f.rid,
        "operationId": op_id,
        "files": [{"pathKey": path_key}],
    });
    let op = f.call("git.stage", req.clone());
    assert_eq!(op["state"], "failed");
    assert_eq!(op["error"]["code"], "GIT_NOT_FOUND");

    // 相同 operationId 重试与 inspect 均应拿到终态 failed，而不是卡在 executing。
    let retry = f.call("git.stage", req);
    assert_eq!(retry["state"], "failed");
    assert_eq!(retry["error"]["code"], "GIT_NOT_FOUND");
    let inspected = f.call("operations.inspect", json!({"operationId": op_id}));
    assert_eq!(inspected["state"], "failed");
}

#[test]
fn unreachable_workspace_root_preserves_repository_bindings() {
    let mut f = Fixture::new(true);
    let detached = f.workspace.parent().unwrap().join("workspace-detached");
    fs::rename(&f.workspace, &detached).unwrap();

    // 工作空间根暂时不可达（如外接盘未挂载）时，workspace.list 仅标记 missing，不得清空仓库绑定。
    let workspaces = f.call("workspace.list", json!({}));
    let ws_item = workspaces
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == f.ws)
        .unwrap();
    assert_eq!(ws_item["availability"], "missing");
    assert_eq!(ws_item["repositoryIds"], json!([f.rid]));

    // repository.list 同样应保留既有仓库绑定。
    let repos = f.call("repository.list", json!({"workspaceId": f.ws}));
    assert_eq!(repos.as_array().unwrap().len(), 1);
    assert_eq!(repos[0]["id"], f.rid);

    // 目录重新挂载回来后应无缝恢复为 available。
    fs::rename(&detached, &f.workspace).unwrap();
    let restored = f.call("workspace.list", json!({}));
    let restored_ws = restored
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == f.ws)
        .unwrap();
    assert_eq!(restored_ws["availability"], "available");
    assert_eq!(restored_ws["repositoryIds"], json!([f.rid]));
}

#[test]
fn staged_review_freezes_snapshot_tree_and_report_reads_snapshot_blob() {
    let mut f = Fixture::new(true);
    f.staged("v2 frozen\n");
    let snap = f.capture();
    let frozen_tree = snap["indexTreeOid"].as_str().unwrap().to_string();

    // 在 captureBatch 与 reviews.create 之间修改暂存区，验证 reviews.create 严格复用快照树而非现场 write-tree。
    f.staged("v3 mutated after capture\n");
    let task = f.review(&snap);
    let repo_ctx = task["context"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["repoId"] == f.rid)
        .unwrap();
    assert_eq!(repo_ctx["treeOid"], frozen_tree);

    let listed = f.call(
        "context.list",
        json!({"reviewId": task["reviewId"], "repoId": f.rid, "source": "index"}),
    );
    let key = listed["items"][0]["pathKey"].as_str().unwrap();
    let read_ctx = f.call(
        "context.read",
        json!({"reviewId": task["reviewId"], "repoId": f.rid, "source": "index", "pathKey": key}),
    );
    assert_eq!(read_ctx["text"], "v2 frozen\n");

    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": task["reviewId"],
            "expectedVersion": 1,
            "rawMarkdown": "# staged report",
            "coverage": {
                "complete": true,
                "provided": [{"snapshotId": snap["id"], "pathKey": snap["files"][0]["pathKey"]}],
                "omitted": []
            },
            "metadata": {}
        }),
    );
    let report_id = finished["reportId"].as_str().unwrap();

    // 模拟模型未读取该文件（无 context_evidence）且原始悬空 tree 已被 git gc 回收的场景，
    // reports.readFile 仍应从冻结快照的 after_blob 读回 v2。
    f.service
        .store
        .db
        .execute(
            "DELETE FROM context_evidence WHERE review_id=?1",
            [task["reviewId"].as_str().unwrap()],
        )
        .unwrap();
    f.service
        .store
        .db
        .execute(
            "UPDATE review_sessions SET context_manifest_json = replace(context_manifest_json, ?1, '0000000000000000000000000000000000000000') WHERE id=?2",
            rusqlite::params![frozen_tree, task["reviewId"].as_str().unwrap()],
        )
        .unwrap();

    let fallback = f.call(
        "reports.readFile",
        json!({"reportId": report_id, "repoId": f.rid, "path": "file.txt"}),
    );
    assert_eq!(fallback["text"], "v2 frozen\n");
}

#[test]
fn staged_review_labels_sibling_head_source_and_requires_git_at_create() {
    let mut f = Fixture::new(true);
    let sibling = f.workspace.join("sibling");
    init(&sibling);
    fs::write(sibling.join("base.txt"), "committed\n").unwrap();
    git(&sibling, &["add", "base.txt"]);
    git(&sibling, &["commit", "-m", "init sibling"]);
    // 兄弟仓库存在仅暂存未提交的新文件。
    fs::write(sibling.join("staged_only.txt"), "not committed\n").unwrap();
    git(&sibling, &["add", "staged_only.txt"]);

    let repos = f.call("repository.list", json!({"workspaceId": f.ws}));
    let sibling_id = repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["displayName"] == "sibling")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    f.staged("v2\n");
    let snap = f.capture();
    let task = f.review(&snap);

    let ctx_repos = task["context"]["repositories"].as_array().unwrap();
    let main_ctx = ctx_repos.iter().find(|r| r["repoId"] == f.rid).unwrap();
    let sib_ctx = ctx_repos
        .iter()
        .find(|r| r["repoId"] == sibling_id)
        .unwrap();
    assert_eq!(main_ctx["treeSource"], "index");
    assert_eq!(sib_ctx["treeSource"], "head");

    let sib_list = f.call(
        "context.list",
        json!({"reviewId": task["reviewId"], "repoId": sibling_id}),
    );
    assert_eq!(sib_list["source"], "head");
    let sib_paths: Vec<&str> = sib_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert!(sib_paths.contains(&"base.txt"));
    assert!(!sib_paths.contains(&"staged_only.txt"));

    // Git 不可用时，reviews.create 必须直接报 GIT_NOT_FOUND 而非吞错写入 treeOid: null。
    let profile_id = f.profile();
    f.call(
        "git.configure",
        json!({"path": "/nonexistent-collate-git-binary"}),
    );
    let err = f
        .service
        .handle(
            "reviews.create",
            json!({
                "workspaceId": f.ws,
                "snapshotIds": [snap["id"]],
                "intent": "check",
                "profileId": profile_id,
                "policy": {"exclusions": []}
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "GIT_NOT_FOUND");
}

#[test]
fn context_search_finds_case_insensitive_matches_beyond_500_files_and_respects_exclusions() {
    let mut f = Fixture::new(true);
    let pad_dir = f.repo.join("a_pad");
    fs::create_dir_all(&pad_dir).unwrap();
    for i in 0..520 {
        fs::write(pad_dir.join(format!("pad_{i:04}.txt")), "filler line\n").unwrap();
    }
    let src_dir = f.repo.join("z_src");
    fs::create_dir_all(src_dir.join("[id]")).unwrap();
    fs::write(src_dir.join("auth.rs"), "pub fn verifyAuthToken() {}\n").unwrap();
    fs::write(
        src_dir.join("[id]/route.ts"),
        "export function routeParamLookup() {}\n",
    )
    .unwrap();
    fs::write(src_dir.join(".env"), "verifyAuthToken=supersecret\n").unwrap();
    git(&f.repo, &["add", "."]);
    let snap = f.capture();
    let profile_id = f.profile();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap["id"]],
            "intent": "check search",
            "profileId": profile_id,
            "policy": {"exclusions": ["**/*.env"]}
        }),
    );

    // index 源通过 git grep 检索：应越过前 500 个字母序文件、忽略大小写命中 z_src/auth.rs，且绝不泄露 .env。
    let idx_res = f.call(
        "context.search",
        json!({
            "reviewId": review["reviewId"],
            "repoId": f.rid,
            "source": "index",
            "query": "VERIFYAUTHTOKEN"
        }),
    );
    let idx_paths: Vec<&str> = idx_res["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["path"].as_str())
        .collect();
    assert_eq!(idx_paths, vec!["z_src/auth.rs"]);
    assert_eq!(idx_res["complete"], json!(true));

    // working 源同样越过 500 文件限制并忽略大小写，且遵守 exclusions。
    let work_res = f.call(
        "context.search",
        json!({
            "reviewId": review["reviewId"],
            "repoId": f.rid,
            "source": "working",
            "query": "verifyauthtoken"
        }),
    );
    let work_paths: Vec<&str> = work_res["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["path"].as_str())
        .collect();
    assert_eq!(work_paths, vec!["z_src/auth.rs"]);

    // 以 `-` 开头的字面量查询不得被 git grep 误解释为命令行选项。
    let dash_res = f.call(
        "context.search",
        json!({
            "reviewId": review["reviewId"],
            "repoId": f.rid,
            "source": "index",
            "query": "--not-a-flag"
        }),
    );
    assert_eq!(dash_res["matches"].as_array().unwrap().len(), 0);

    // 含通配元字符（如 Next.js `[id]`）的目录前缀依托全局 `--literal-pathspecs` 应按字面路径命中。
    let bracket_res = f.call(
        "context.search",
        json!({
            "reviewId": review["reviewId"],
            "repoId": f.rid,
            "source": "index",
            "prefix": "z_src/[id]",
            "query": "routeparamlookup"
        }),
    );
    let bracket_paths: Vec<&str> = bracket_res["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["path"].as_str())
        .collect();
    assert_eq!(bracket_paths, vec!["z_src/[id]/route.ts"]);
    assert_eq!(bracket_res["complete"], json!(true));
}

#[test]
fn file_diff_reads_target_when_old_rename_path_is_recreated_and_sorts_first() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("a.txt"), "original line 1\noriginal line 2\n").unwrap();
    git(&f.repo, &["add", "a.txt"]);
    git(&f.repo, &["commit", "-m", "add a.txt"]);

    // 重命名 a.txt -> z.txt，并在旧路径 a.txt 新建未跟踪文件，使 `git status -- z.txt a.txt` 返回两条且 a.txt 在前。
    git(&f.repo, &["mv", "a.txt", "z.txt"]);
    fs::write(
        f.repo.join("z.txt"),
        "original line 1\noriginal line 2\nadded line 3\n",
    )
    .unwrap();
    git(&f.repo, &["add", "z.txt"]);
    fs::write(f.repo.join("a.txt"), "brand new untracked at old path\n").unwrap();

    let status = f.status();
    let z_entry = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "z.txt")
        .unwrap();
    let diff = f.call(
        "git.diff",
        json!({
            "repoId": f.rid,
            "pathKey": z_entry["pathKey"],
            "oldPathKey": z_entry["oldPathKey"],
            "group": "index"
        }),
    );
    assert_eq!(diff["path"], "z.txt");
    assert_eq!(diff["oldPath"], "a.txt");
    assert_eq!(diff["before"]["text"], "original line 1\noriginal line 2\n");
    assert_eq!(
        diff["after"]["text"],
        "original line 1\noriginal line 2\nadded line 3\n"
    );
}

#[test]
fn file_diff_and_commit_diff_return_full_text_above_preview_bytes() {
    let mut f = Fixture::new(true);
    let prefix = "a".repeat(250 * 1024);
    let before_body = format!("{prefix}\nfn tail() {{ 1 }}\n");
    let after_body = format!("{prefix}\nfn tail() {{ 2 }}\n");
    fs::write(f.repo.join("large.rs"), &before_body).unwrap();
    git(&f.repo, &["add", "large.rs"]);
    git(&f.repo, &["commit", "-m", "add large.rs"]);

    fs::write(f.repo.join("large.rs"), &after_body).unwrap();
    git(&f.repo, &["add", "large.rs"]);

    let status = f.status();
    let entry = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "large.rs")
        .unwrap();
    let diff = f.call(
        "git.diff",
        json!({
            "repoId": f.rid,
            "pathKey": entry["pathKey"],
            "group": "index"
        }),
    );
    assert_eq!(diff["before"]["truncated"], false);
    assert_eq!(diff["after"]["truncated"], false);
    assert_eq!(diff["before"]["text"], before_body);
    assert_eq!(diff["after"]["text"], after_body);

    git(&f.repo, &["commit", "-m", "update tail"]);
    let head_oid = git(&f.repo, &["rev-parse", "HEAD"]).trim().to_string();
    let commit_files = f.call(
        "git.commitFiles",
        json!({ "repoId": f.rid, "commitOid": head_oid }),
    );
    let cf = commit_files
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "large.rs")
        .unwrap();
    let cdiff = f.call(
        "git.commitDiff",
        json!({
            "repoId": f.rid,
            "commitOid": head_oid,
            "pathKey": cf["pathKey"]
        }),
    );
    assert_eq!(cdiff["before"]["truncated"], false);
    assert_eq!(cdiff["after"]["truncated"], false);
    assert_eq!(cdiff["before"]["text"], before_body);
    assert_eq!(cdiff["after"]["text"], after_body);
}

#[test]
fn file_diff_omits_text_and_marks_truncated_when_exceeding_diff_preview_bytes() {
    let mut f = Fixture::new(true);
    let prefix = "x".repeat(5 * 1024 * 1024 + 1024);
    let before_body = format!("{prefix}\nold_tail\n");
    let after_body = format!("{prefix}\nnew_tail\n");
    fs::write(f.repo.join("huge.txt"), &before_body).unwrap();
    git(&f.repo, &["add", "huge.txt"]);
    git(&f.repo, &["commit", "-m", "add huge.txt"]);

    fs::write(f.repo.join("huge.txt"), &after_body).unwrap();
    git(&f.repo, &["add", "huge.txt"]);

    let status = f.status();
    let entry = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "huge.txt")
        .unwrap();
    let diff = f.call(
        "git.diff",
        json!({
            "repoId": f.rid,
            "pathKey": entry["pathKey"],
            "group": "index"
        }),
    );
    assert_eq!(diff["before"]["truncated"], true);
    assert!(diff["before"]["text"].is_null());
    assert_eq!(diff["before"]["byteLength"], before_body.len() as u64);
    assert_eq!(diff["after"]["truncated"], true);
    assert!(diff["after"]["text"].is_null());
    assert_eq!(diff["after"]["byteLength"], after_body.len() as u64);
}

#[test]
fn file_diff_worktree_and_read_sides_short_circuit_above_5mib_and_16mib() {
    let mut f = Fixture::new(true);
    let medium_prefix = "m".repeat(250 * 1024);
    let medium_before = format!("{medium_prefix}\nold_line\n");
    let medium_after = format!("{medium_prefix}\nnew_line\n");
    fs::write(f.repo.join("medium.rs"), &medium_before).unwrap();
    git(&f.repo, &["add", "medium.rs"]);
    git(&f.repo, &["commit", "-m", "add medium.rs"]);
    fs::write(f.repo.join("medium.rs"), &medium_after).unwrap();

    let status = f.status();
    let medium_entry = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "medium.rs")
        .unwrap();
    let medium_diff = f.call(
        "git.diff",
        json!({
            "repoId": f.rid,
            "pathKey": medium_entry["pathKey"],
            "group": "worktree"
        }),
    );
    assert_eq!(medium_diff["before"]["truncated"], false);
    assert_eq!(medium_diff["after"]["truncated"], false);
    assert_eq!(medium_diff["before"]["text"], medium_before);
    assert_eq!(medium_diff["after"]["text"], medium_after);

    // > 16 MiB (exceeding MAX_BLOB) in both index and worktree must short-circuit cleanly
    // instead of returning a CONTENT_LIMIT error.
    let over_max_len = 16 * 1024 * 1024 + 1024;
    let over_max_before = vec![b'a'; over_max_len];
    let mut over_max_after = vec![b'a'; over_max_len];
    over_max_after[over_max_len - 1] = b'b';
    fs::write(f.repo.join("giant.txt"), &over_max_before).unwrap();
    git(&f.repo, &["add", "giant.txt"]);
    git(&f.repo, &["commit", "-m", "add giant.txt"]);
    fs::write(f.repo.join("giant.txt"), &over_max_after).unwrap();

    let status = f.status();
    let giant_entry = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["displayPath"] == "giant.txt")
        .unwrap();
    let giant_diff = f.call(
        "git.diff",
        json!({
            "repoId": f.rid,
            "pathKey": giant_entry["pathKey"],
            "group": "worktree"
        }),
    );
    assert_eq!(giant_diff["before"]["truncated"], true);
    assert!(giant_diff["before"]["text"].is_null());
    assert_eq!(giant_diff["before"]["byteLength"], over_max_len as u64);
    assert_eq!(giant_diff["after"]["truncated"], true);
    assert!(giant_diff["after"]["text"].is_null());
    assert_eq!(giant_diff["after"]["byteLength"], over_max_len as u64);
}

#[test]
fn snapshot_diff_hydrates_full_text_and_short_circuits_above_diff_preview_bytes() {
    let mut f = Fixture::new(true);
    let medium_prefix = "s".repeat(250 * 1024);
    let medium_before = format!("{medium_prefix}\nold_tail\n");
    let medium_after = format!("{medium_prefix}\nnew_tail\n");
    let small_before = "small before\n";
    let huge_after = format!("{}\ntail\n", "h".repeat(5 * 1024 * 1024 + 1024));
    let huge_both_before = format!("{}\nold\n", "b".repeat(5 * 1024 * 1024 + 512));
    let huge_both_after = format!("{}\nnew\n", "b".repeat(5 * 1024 * 1024 + 512));

    fs::write(f.repo.join("medium.rs"), &medium_before).unwrap();
    fs::write(f.repo.join("one_side_huge.txt"), small_before).unwrap();
    fs::write(f.repo.join("both_huge.txt"), &huge_both_before).unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "base files"]);

    fs::write(f.repo.join("medium.rs"), &medium_after).unwrap();
    fs::write(f.repo.join("one_side_huge.txt"), &huge_after).unwrap();
    fs::write(f.repo.join("both_huge.txt"), &huge_both_after).unwrap();
    git(&f.repo, &["add", "."]);

    let batch = f.call(
        "snapshot.captureBatch",
        json!({ "workspaceId": f.ws, "repositories": [{ "repoId": f.rid }] }),
    );
    let snap = &batch[0];
    let snap_id = snap["id"].as_str().unwrap();
    let files = snap["files"].as_array().unwrap();

    let key_of = |name: &str| {
        files
            .iter()
            .find(|item| item["displayPath"] == name)
            .unwrap()["pathKey"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let medium_diff = f.call(
        "snapshot.diff",
        json!({ "snapshotId": snap_id, "pathKey": key_of("medium.rs") }),
    );
    assert_eq!(medium_diff["before"]["truncated"], false);
    assert_eq!(medium_diff["after"]["truncated"], false);
    assert_eq!(medium_diff["before"]["text"], medium_before);
    assert_eq!(medium_diff["after"]["text"], medium_after);

    let one_side = f.call(
        "snapshot.diff",
        json!({ "snapshotId": snap_id, "pathKey": key_of("one_side_huge.txt") }),
    );
    assert_eq!(one_side["before"]["truncated"], false);
    assert_eq!(one_side["before"]["text"], small_before);
    assert_eq!(one_side["after"]["truncated"], true);
    assert!(one_side["after"]["text"].is_null());
    assert_eq!(one_side["after"]["byteLength"], huge_after.len() as u64);

    let both_huge = f.call(
        "snapshot.diff",
        json!({ "snapshotId": snap_id, "pathKey": key_of("both_huge.txt") }),
    );
    assert_eq!(both_huge["before"]["truncated"], true);
    assert!(both_huge["before"]["text"].is_null());
    assert_eq!(both_huge["after"]["truncated"], true);
    assert!(both_huge["after"]["text"].is_null());
}

#[test]
fn concurrent_workers_share_wal_and_state_without_sqlite_busy() {
    let mut f = Fixture::new(true);
    f.staged("concurrent content\n");
    let shared = f.service.shared();
    let rid = f.rid.clone();
    let ws = f.ws.clone();

    let handles: Vec<_> = (0..6)
        .map(|i| {
            let shared = std::sync::Arc::clone(&shared);
            let rid = rid.clone();
            let ws = ws.clone();
            std::thread::spawn(move || {
                let mut worker = Service::from_shared(shared).unwrap();
                let st = worker.handle("git.status", json!({"repoId": rid})).unwrap();
                let rev = st["revision"].as_u64().unwrap();
                assert!(rev >= 1);
                let _ = worker
                    .handle("repository.list", json!({"workspaceId": ws}))
                    .unwrap();
                if i == 0 {
                    let _ = worker.handle("storage.gc", json!({})).unwrap();
                }
                rev
            })
        })
        .collect();

    let mut revs: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    revs.sort_unstable();
    revs.dedup();
    assert_eq!(
        revs.len(),
        6,
        "each concurrent status call must get a unique revision"
    );
}

#[test]
fn files_search_finds_nested_files_respects_gitignore_and_mixed_file_dir_scope_works() {
    let mut f = Fixture::new(true);
    fs::create_dir_all(f.repo.join("src/components")).unwrap();
    fs::create_dir_all(f.repo.join("src/utils")).unwrap();
    fs::create_dir_all(f.repo.join(".github/workflows")).unwrap();
    fs::create_dir_all(f.repo.join("dist")).unwrap();
    fs::write(f.repo.join(".gitignore"), "dist/\n*.log\n").unwrap();
    fs::write(
        f.repo.join("src/App.tsx"),
        "export const App = () => null;\n",
    )
    .unwrap();
    fs::write(
        f.repo.join("src/components/Button.tsx"),
        "export const Button = () => null;\n",
    )
    .unwrap();
    fs::write(f.repo.join("src/utils/secret.ts"), "export const x = 1;\n").unwrap();
    fs::write(f.repo.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
    fs::write(f.repo.join("dist/bundle.tsx"), "ignored bundle\n").unwrap();
    git(&f.repo, &["add", ".gitignore", "src", ".github"]);
    git(&f.repo, &["commit", "-m", "feat: seed explorer fixtures"]);

    // 1. files.search 默认跳过被 .gitignore 忽略的目录与文件，命中折叠深层文件、目录与受跟踪点目录（如 .github）。
    let norm = |p: &str| p.replace('\\', "/");
    let hidden = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "tsx", "showIgnored": false}),
    );
    let hidden_paths: Vec<&str> = hidden["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["displayPath"].as_str())
        .collect();
    assert!(
        hidden_paths
            .iter()
            .any(|p| norm(p).ends_with("src/App.tsx"))
    );
    assert!(
        hidden_paths
            .iter()
            .any(|p| norm(p).ends_with("src/components/Button.tsx"))
    );
    assert!(
        !hidden_paths
            .iter()
            .any(|p| norm(p).ends_with("dist/bundle.tsx"))
    );

    let ci_hits = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "workflows/ci.yml", "showIgnored": false}),
    );
    assert!(
        ci_hits["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["displayPath"]
                .as_str()
                .is_some_and(|p| norm(p).ends_with(".github/workflows/ci.yml"))),
        "tracked dotfiles/dotdirs such as .github must remain searchable"
    );

    let dir_hits = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "components", "showIgnored": false}),
    );
    assert!(
        dir_hits["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["directory"] == true
                && item["displayPath"]
                    .as_str()
                    .is_some_and(|p| norm(p).ends_with("src/components"))),
        "parent directories of git-listed files must be searchable"
    );

    // 开启 showIgnored 后可搜索到被忽略文件且带有 ignored=true 标记。
    let shown = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "bundle", "showIgnored": true}),
    );
    let shown_items = shown["items"].as_array().unwrap();
    assert_eq!(shown_items.len(), 1);
    assert_eq!(shown_items[0]["ignored"], true);

    // 非 Git 侧目录不可读时，files.search 必须将 truncated 置为 true，不得静默吞掉错误。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let blocked = f.workspace.join("unreadable_dir");
        fs::create_dir_all(&blocked).unwrap();
        fs::write(blocked.join("hidden.txt"), "secret\n").unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
        let res = f.call(
            "files.search",
            json!({"workspaceId": f.ws, "query": "hidden", "showIgnored": false}),
        );
        let _ = fs::set_permissions(&blocked, fs::Permissions::from_mode(0o755));
        assert_eq!(
            res["truncated"], true,
            "unreadable directory during search must mark truncated=true"
        );
    }

    // 2. 代码库审查支持混合指定“单个文件 + 文件夹”，并严格限制 context.list / context.read 边界。
    let profile = f.profile();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "mode": "codebase",
            "targets": [{
                "repoId": f.rid,
                "source": "working",
                "paths": ["src/App.tsx", "src/components", "src/components/Button.tsx"]
            }],
            "intent": "仅审查 App 与组件目录",
            "profileId": profile,
            "policy": {"exclusions": [".env*"]},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();
    let listed = f.call(
        "context.list",
        json!({"reviewId": review_id, "repoId": f.rid}),
    );
    let listed_paths: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["path"].as_str())
        .collect();
    assert_eq!(
        listed_paths,
        vec!["src/App.tsx", "src/components/Button.tsx"]
    );

    // 范围外文件即使拥有有效 pathKey 也必须拒绝读取。
    let outside_key = f
        .service
        .store
        .token(&f.rid, b"src/utils/secret.ts")
        .unwrap();
    let err = f
        .service
        .handle(
            "context.read",
            json!({"reviewId": review_id, "repoId": f.rid, "pathKey": outside_key}),
        )
        .unwrap_err();
    assert_eq!(err.code, "FORBIDDEN_PATH");
}

#[test]
fn files_search_show_ignored_prunes_heavy_cache_dirs_and_single_repo_limit_truncates() {
    let mut f = Fixture::new(true);
    let norm = |p: &str| p.replace('\\', "/");
    fs::create_dir_all(f.repo.join("src/components")).unwrap();
    fs::create_dir_all(f.repo.join("dist")).unwrap();
    fs::create_dir_all(f.repo.join("node_modules/pkg")).unwrap();
    fs::write(f.repo.join(".gitignore"), "dist/\nnode_modules/\n").unwrap();
    fs::write(
        f.repo.join("src/App.tsx"),
        "export const App = () => null;\n",
    )
    .unwrap();
    fs::write(
        f.repo.join("src/components/Button.tsx"),
        "export const Button = () => null;\n",
    )
    .unwrap();
    fs::write(f.repo.join("dist/bundle.tsx"), "ignored bundle\n").unwrap();
    for idx in 0..20 {
        fs::write(
            f.repo.join(format!("node_modules/pkg/mod_{idx}.tsx")),
            "export const dep = true;\n",
        )
        .unwrap();
    }
    git(&f.repo, &["add", ".gitignore", "src"]);
    git(
        &f.repo,
        &["commit", "-m", "feat: seed ignored and cache dirs"],
    );

    // 1. 开启 showIgnored 时：快路径确保源码永不被重目录饿死；普通忽略目录（dist）仍被搜到；
    //    node_modules 本身可命中，但不深入展开内部文件并显式标记 truncated=true。
    let shown = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "tsx", "showIgnored": true}),
    );
    let items = shown["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| item["displayPath"]
            .as_str()
            .is_some_and(|p| norm(p).ends_with("src/App.tsx"))
            && item["ignored"] == false),
        "source files must still be returned as non-ignored when showIgnored=true"
    );
    assert!(
        items.iter().any(|item| item["displayPath"]
            .as_str()
            .is_some_and(|p| norm(p).ends_with("dist/bundle.tsx"))
            && item["ignored"] == true),
        "non-cache ignored files like dist/bundle.tsx must still be found"
    );
    assert!(
        !items.iter().any(|item| item["displayPath"]
            .as_str()
            .is_some_and(|p| norm(p).contains("node_modules/pkg/"))),
        "heavy dependency cache directories must not be descended into"
    );
    assert_eq!(shown["truncated"], true);

    let nm_hits = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "node_modules", "showIgnored": true}),
    );
    assert!(
        nm_hits["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["directory"] == true
                && item["ignored"] == true
                && item["displayPath"]
                    .as_str()
                    .is_some_and(|p| norm(p).ends_with("node_modules"))),
        "heavy ignored cache directory itself should remain searchable"
    );

    // 2. 单仓库直接作为工作区根打开时，支持 limit 截断与无前缀路径匹配。
    let single_ws = f.call("workspace.open", json!({"path": f.repo}))["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let limited = f.call(
        "files.search",
        json!({"workspaceId": single_ws, "query": "tsx", "showIgnored": false, "limit": 1}),
    );
    assert_eq!(limited["items"].as_array().unwrap().len(), 1);
    assert_eq!(limited["truncated"], true);

    let full = f.call(
        "files.search",
        json!({"workspaceId": single_ws, "query": "tsx", "showIgnored": false, "limit": 50}),
    );
    let full_paths: Vec<String> = full["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["displayPath"].as_str().map(norm))
        .collect();
    assert!(full_paths.iter().any(|p| p == "src/App.tsx"));
    assert!(full_paths.iter().any(|p| p == "src/components/Button.tsx"));
    assert!(!full_paths.iter().any(|p| p == "dist/bundle.tsx"));
    assert_eq!(full["truncated"], false);
}

#[test]
fn reviews_create_rejects_more_than_200_codebase_scope_paths_with_i18n_error() {
    let mut f = Fixture::new(true);
    let profile = f.profile();
    let paths: Vec<String> = (0..201).map(|i| format!("src/file_{i}.ts")).collect();
    let err = f
        .service
        .handle(
            "reviews.create",
            json!({
                "workspaceId": f.ws,
                "mode": "codebase",
                "targets": [{
                    "repoId": f.rid,
                    "source": "working",
                    "paths": paths
                }],
                "intent": "测试范围条目数上限",
                "profileId": profile,
                "policy": {"exclusions": []},
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "INVALID_ARGUMENT");
    assert_eq!(err.i18n_key.as_deref(), Some("reviews.tooManyScopePaths"));
    assert_eq!(
        err.params
            .as_ref()
            .and_then(|p| p.get("limit"))
            .map(String::as_str),
        Some("200")
    );
}

#[test]
#[cfg(all(unix, not(target_os = "macos")))]
fn files_search_non_utf8_path_token_matches_files_list_and_is_readable() {
    use std::os::unix::ffi::OsStringExt;
    let mut f = Fixture::new(true);
    let name = std::ffi::OsString::from_vec(vec![
        b'l', b'a', b't', b'i', b'n', b'-', 0xff, b'.', b't', b'x', b't',
    ]);
    fs::write(f.repo.join(&name), "raw-bytes-ok\n").unwrap();

    let root_items = f.call(
        "files.list",
        json!({"workspaceId": f.ws, "showIgnored": false}),
    );
    let repo_key = root_items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "repo")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let repo_items = f.call(
        "files.list",
        json!({"workspaceId": f.ws, "pathKey": repo_key, "showIgnored": false}),
    );
    let list_key = repo_items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| {
            item["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("latin-"))
        })
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    let search = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "latin-", "showIgnored": false}),
    );
    let search_key = search["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| {
            item["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("latin-"))
        })
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(search_key, list_key);
    let content = f.call(
        "files.read",
        json!({"workspaceId": f.ws, "pathKey": search_key}),
    );
    assert_eq!(content["text"], "raw-bytes-ok\n");
}

#[test]
fn files_search_show_ignored_is_superset_and_keeps_non_repo_dirs_searchable() {
    let mut f = Fixture::new(true);
    let norm = |p: &str| p.replace('\\', "/");
    fs::create_dir_all(f.repo.join("src")).unwrap();
    fs::create_dir_all(f.repo.join("dist/nested")).unwrap();
    fs::create_dir_all(f.repo.join("logs")).unwrap();
    fs::create_dir_all(f.workspace.join("zzz_docs")).unwrap();
    fs::write(f.repo.join(".gitignore"), "dist/\n*.log\n").unwrap();
    fs::write(f.repo.join("src/App.tsx"), "export const App = 1;\n").unwrap();
    fs::write(f.repo.join("dist/nested/chunk.js"), "ignored chunk\n").unwrap();
    fs::write(f.repo.join("logs/app.log"), "ignored log\n").unwrap();
    fs::write(f.workspace.join("zzz_docs/guide.md"), "# Guide\n").unwrap();
    git(&f.repo, &["add", ".gitignore", "src"]);
    git(&f.repo, &["commit", "-m", "feat: seed superset fixture"]);

    let non_repo_hidden = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "guide", "showIgnored": false}),
    );
    let non_repo_shown = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "guide", "showIgnored": true}),
    );
    for res in [&non_repo_hidden, &non_repo_shown] {
        assert!(
            res["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["displayPath"]
                    .as_str()
                    .is_some_and(|p| norm(p) == "zzz_docs/guide.md")
                    && item["ignored"] == false),
            "non-repo directory files must remain searchable regardless of showIgnored"
        );
    }

    let log_hits = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "logs", "showIgnored": true}),
    );
    let log_items = log_hits["items"].as_array().unwrap();
    assert!(
        log_items.iter().any(|item| item["directory"] == true
            && item["ignored"] == false
            && item["displayPath"]
                .as_str()
                .is_some_and(|p| norm(p).ends_with("logs"))),
        "non-ignored parent directory of ignored file should be derived as ignored=false"
    );
    assert!(
        log_items.iter().any(|item| item["directory"] == false
            && item["ignored"] == true
            && item["displayPath"]
                .as_str()
                .is_some_and(|p| norm(p).ends_with("logs/app.log"))),
        "ignored file under non-ignored directory must be returned with ignored=true"
    );

    let chunk_hits = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "chunk", "showIgnored": true}),
    );
    assert!(
        chunk_hits["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["ignored"] == true
                && item["displayPath"]
                    .as_str()
                    .is_some_and(|p| norm(p).ends_with("dist/nested/chunk.js"))),
        "nested files inside ordinary ignored directories must remain searchable"
    );
    assert_eq!(chunk_hits["truncated"], false);
}

#[test]
fn files_list_and_search_degrade_safely_when_repo_git_is_broken() {
    let mut f = Fixture::new(true);
    let norm = |p: &str| p.replace('\\', "/");
    fs::create_dir_all(f.repo.join("src")).unwrap();
    fs::create_dir_all(f.repo.join("dist")).unwrap();
    fs::create_dir_all(f.workspace.join("notes")).unwrap();
    fs::write(f.repo.join(".gitignore"), "dist/\n").unwrap();
    fs::write(f.repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(f.repo.join("dist/secret.txt"), "should not leak\n").unwrap();
    fs::write(f.workspace.join("notes/readme.md"), "plain doc\n").unwrap();
    git(&f.repo, &["add", ".gitignore", "src"]);
    git(&f.repo, &["commit", "-m", "feat: seed repo"]);

    // 破坏已登记仓库的 .git/config（保留 .git 目录使其仍保留在工作区仓库登记表中），
    // 模拟 git ls-files / git check-ignore 运行时报错。
    fs::write(f.repo.join(".git/config"), "[core\n  broken = \n").unwrap();

    // 1. files.list 降级容错：单仓 check-ignore 失败不阻断目录浏览。
    let root_items = f.call(
        "files.list",
        json!({"workspaceId": f.ws, "showIgnored": false}),
    );
    let repo_key = root_items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "repo")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let repo_items = f.call(
        "files.list",
        json!({"workspaceId": f.ws, "pathKey": repo_key, "showIgnored": false}),
    );
    assert!(
        repo_items
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "src"),
        "files.list must degrade gracefully instead of failing when git check-ignore errors"
    );

    // 2. files.search 不得将快路径失败的仓库降级为裸 BFS 泄漏被忽略文件，且须标记 truncated=true；
    //    同时同级非仓库目录仍可正常被搜索到。
    let leaked = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "secret", "showIgnored": false}),
    );
    assert_eq!(leaked["truncated"], true);
    assert!(
        !leaked["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["displayPath"]
                .as_str()
                .is_some_and(|p| norm(p).ends_with("dist/secret.txt"))),
        "failed git fast path must not fall back to unignored BFS leaking ignored files"
    );

    let plain = f.call(
        "files.search",
        json!({"workspaceId": f.ws, "query": "readme", "showIgnored": false}),
    );
    assert_eq!(plain["truncated"], true);
    assert!(
        plain["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["displayPath"]
                .as_str()
                .is_some_and(|p| norm(p) == "notes/readme.md")),
        "non-repo files should still be searchable when a sibling repo fails git ls-files"
    );
}

#[test]
fn non_git_workspace_review_works_end_to_end_without_git_binary() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let plain_ws = dir.path().join("plain-project");
    fs::create_dir_all(plain_ws.join("src/utils")).unwrap();
    fs::create_dir_all(plain_ws.join("docs")).unwrap();
    fs::create_dir_all(plain_ws.join("node_modules/pkg")).unwrap();
    fs::write(
        plain_ws.join("src/app.ts"),
        "export function greet(name: string) {\n  return `hi ${name}`;\n}\n",
    )
    .unwrap();
    fs::write(
        plain_ws.join("src/utils/math.ts"),
        "export const add = (a: number, b: number) => a + b;\n",
    )
    .unwrap();
    fs::write(plain_ws.join("docs/guide.md"), "# Plain Guide\n").unwrap();
    fs::write(plain_ws.join(".env"), "API_KEY=top-secret\n").unwrap();
    fs::write(
        plain_ws.join("node_modules/pkg/dep.js"),
        "module.exports = 'dep';\n",
    )
    .unwrap();

    let mut service = Service::open(&data).unwrap();
    // 模拟系统完全未安装 Git。
    service
        .handle(
            "git.configure",
            json!({"path": "/nonexistent-collate-git-binary"}),
        )
        .unwrap();

    let opened = service
        .handle("workspace.open", json!({"path": plain_ws}))
        .unwrap();
    let ws = opened["workspaceId"].as_str().unwrap().to_string();
    assert_eq!(
        service
            .handle("repository.list", json!({"workspaceId": &ws}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // 1. files.list 在无 Git 模式下默认隐藏 node_modules，开启 showIgnored 时标注为 ignored=true。
    let visible = service
        .handle(
            "files.list",
            json!({"workspaceId": &ws, "showIgnored": false}),
        )
        .unwrap();
    let visible_names: Vec<&str> = visible
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["name"].as_str())
        .collect();
    assert!(visible_names.contains(&"src"));
    assert!(visible_names.contains(&"docs"));
    assert!(!visible_names.contains(&"node_modules"));

    let with_ignored = service
        .handle(
            "files.list",
            json!({"workspaceId": &ws, "showIgnored": true}),
        )
        .unwrap();
    let nm_entry = with_ignored
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "node_modules")
        .expect("node_modules should appear when showIgnored=true");
    assert_eq!(nm_entry["ignored"], true);

    // 2. repository.tree 支持 targetKind="workspace" 且不依赖 Git；拒绝 head 源。
    let tree = service
        .handle(
            "repository.tree",
            json!({
                "repoId": &ws,
                "targetKind": "workspace",
                "source": "working",
                "exclusions": [".env*"]
            }),
        )
        .unwrap();
    assert_eq!(tree["totalFiles"], 3);
    assert_eq!(tree["excludedCount"], 1);
    let head_err = service
        .handle(
            "repository.tree",
            json!({"repoId": &ws, "targetKind": "workspace", "source": "head"}),
        )
        .unwrap_err();
    assert_eq!(
        head_err.i18n_key.as_deref(),
        Some("reviews.workspaceNoHead")
    );

    // 3. 创建无 Git 工作空间代码审查（限定 paths: ["src"]）。
    let profile = service
        .handle(
            "profiles.save",
            json!({"name": "mock", "config": {"model": "m"}}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let created = service
        .handle(
            "reviews.create",
            json!({
                "workspaceId": &ws,
                "mode": "codebase",
                "targets": [{
                    "repoId": &ws,
                    "targetKind": "workspace",
                    "source": "working",
                    "paths": ["src"]
                }],
                "intent": "无 Git 文件夹审查",
                "profileId": &profile,
                "policy": {"exclusions": [".env*"]},
            }),
        )
        .unwrap();
    let review_id = created["reviewId"].as_str().unwrap().to_string();
    let manifest = &created["manifest"][0];
    assert_eq!(manifest["targetKind"], "workspace");
    assert_eq!(manifest["totalFiles"], 2);

    // 4. context.list / context.search / context.read 均脱离 Git 运行并持久化证据。
    let listed = service
        .handle(
            "context.list",
            json!({"reviewId": &review_id, "repoId": &ws, "source": "working"}),
        )
        .unwrap();
    let listed_items = listed["items"].as_array().unwrap();
    assert_eq!(listed_items.len(), 2);
    let app_key = listed_items
        .iter()
        .find(|i| i["path"] == "src/app.ts")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    let searched = service
        .handle(
            "context.search",
            json!({"reviewId": &review_id, "repoId": &ws, "source": "working", "query": "greet"}),
        )
        .unwrap();
    assert_eq!(searched["matches"].as_array().unwrap().len(), 1);
    assert_eq!(searched["matches"][0]["path"], "src/app.ts");

    let read = service
        .handle(
            "context.read",
            json!({"reviewId": &review_id, "repoId": &ws, "source": "working", "pathKey": &app_key}),
        )
        .unwrap();
    assert!(
        read["text"]
            .as_str()
            .unwrap()
            .contains("export function greet")
    );

    // 越界防护：尝试复用 files.list 生成的 docs/guide.md 或 node_modules token 必须被拒绝。
    let docs_key = visible
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "docs")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let guide_key = service
        .handle(
            "files.list",
            json!({"workspaceId": &ws, "pathKey": docs_key, "showIgnored": false}),
        )
        .unwrap()
        .as_array()
        .unwrap()[0]["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let outside_err = service
        .handle(
            "context.read",
            json!({"reviewId": &review_id, "repoId": &ws, "source": "working", "pathKey": guide_key}),
        )
        .unwrap_err();
    assert_eq!(outside_err.code, "FORBIDDEN_PATH");

    // 5. 归档报告并通过 reports.readFile 回读（已冻结证据 + 磁盘只读回退），同时拦截重型缓存目录。
    let finished = service
        .handle(
            "reviews.finish",
            json!({
                "reviewId": &review_id,
                "expectedVersion": 1,
                "rawMarkdown": "# Code Review\n- Looks clean.\n",
                "coverage": {
                    "complete": false,
                    "provided": [{"repoId": &ws, "pathKey": &app_key}],
                    "omitted": [],
                    "limitations": []
                },
                "metadata": {
                    "reviewTarget": {
                        "kind": "codebase",
                        "items": [{
                            "repoId": &ws,
                            "repoName": "plain-project",
                            "targetKind": "workspace",
                            "commitOid": null,
                            "commitSubject": null,
                            "fileCount": 2,
                            "source": "working",
                            "paths": ["src"]
                        }]
                    }
                }
            }),
        )
        .unwrap();
    let report_id = finished["reportId"].as_str().unwrap().to_string();

    // 删除磁盘上的 src/app.ts，确认 reports.readFile 优先命中持久化在 context_evidence 的冻结副本。
    fs::remove_file(plain_ws.join("src/app.ts")).unwrap();
    let frozen_read = service
        .handle(
            "reports.readFile",
            json!({"reportId": &report_id, "repoId": &ws, "path": "src/app.ts"}),
        )
        .unwrap();
    assert!(
        frozen_read["text"]
            .as_str()
            .unwrap()
            .contains("export function greet")
    );
    let live_read = service
        .handle(
            "reports.readFile",
            json!({"reportId": &report_id, "repoId": &ws, "path": "src/utils/math.ts"}),
        )
        .unwrap();
    assert!(
        live_read["text"]
            .as_str()
            .unwrap()
            .contains("export const add")
    );

    let nm_read_err = service
        .handle(
            "reports.readFile",
            json!({"reportId": &report_id, "repoId": &ws, "path": "node_modules/pkg/dep.js"}),
        )
        .unwrap_err();
    assert_eq!(nm_read_err.code, "FORBIDDEN_PATH");
}

#[test]
fn hybrid_workspace_isolates_workspace_target_from_registered_git_repos() {
    let mut f = Fixture::new(true);
    fs::create_dir_all(f.repo.join("src")).unwrap();
    fs::create_dir_all(f.workspace.join("notes")).unwrap();
    fs::write(f.repo.join(".gitignore"), "secret.txt\n").unwrap();
    fs::write(f.repo.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(f.repo.join("secret.txt"), "gitignored secret\n").unwrap();
    fs::write(f.workspace.join("notes/design.md"), "# Hybrid Design\n").unwrap();
    git(&f.repo, &["add", ".gitignore", "src"]);
    git(&f.repo, &["commit", "-m", "feat: seed hybrid repo"]);

    // 混合工作区中 targetKind="workspace" 只遍历非 Git 区域，不穿透已登记子仓库绕过 .gitignore。
    let ws_tree = f.call(
        "repository.tree",
        json!({"repoId": &f.ws, "targetKind": "workspace", "source": "working"}),
    );
    assert_eq!(ws_tree["totalFiles"], 1);
    let dirs = ws_tree["directories"].as_array().unwrap();
    assert!(dirs.iter().any(|d| d["path"] == "notes"));
    assert!(!dirs.iter().any(|d| d["path"] == "repo"));

    // 同一次代码审查可同时包含 Git 仓库目标与同级普通目录目标。
    let profile = f.profile();
    let created = f.call(
        "reviews.create",
        json!({
            "workspaceId": &f.ws,
            "mode": "codebase",
            "targets": [
                {"repoId": &f.rid, "targetKind": "repository", "source": "working"},
                {"repoId": &f.ws, "targetKind": "workspace", "source": "working", "paths": ["notes"]}
            ],
            "intent": "混合工作区联合审查",
            "profileId": profile,
            "policy": {"exclusions": []}
        }),
    );
    let manifest = created["manifest"].as_array().unwrap();
    assert_eq!(manifest.len(), 2);
    assert_eq!(manifest[0]["targetKind"], "repository");
    assert_eq!(manifest[1]["targetKind"], "workspace");
    assert_eq!(manifest[1]["totalFiles"], 1);
}

#[test]
fn non_git_search_skips_build_dirs_by_default_and_list_hides_all_vcs_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let plain_ws = dir.path().join("plain-search");
    fs::create_dir_all(plain_ws.join("src")).unwrap();
    fs::create_dir_all(plain_ws.join("dist")).unwrap();
    fs::create_dir_all(plain_ws.join(".hidden")).unwrap();
    fs::create_dir_all(plain_ws.join(".git")).unwrap();
    fs::create_dir_all(plain_ws.join(".hg")).unwrap();
    fs::create_dir_all(plain_ws.join(".svn")).unwrap();
    fs::write(
        plain_ws.join("src/App.tsx"),
        "export const App = () => null;\n",
    )
    .unwrap();
    fs::write(
        plain_ws.join("dist/App.bundle.js"),
        "console.log('bundle');\n",
    )
    .unwrap();
    fs::write(plain_ws.join(".hidden/App.txt"), "hidden\n").unwrap();
    fs::write(plain_ws.join(".git/config"), "[core]\n").unwrap();
    fs::write(plain_ws.join(".hg/dirstate"), "hg\n").unwrap();
    fs::write(plain_ws.join(".svn/entries"), "svn\n").unwrap();

    let mut service = Service::open(&data).unwrap();
    let ws = service
        .handle("workspace.open", json!({"path": plain_ws}))
        .unwrap()["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. files.list 无论是否开启 showIgnored，都隐藏 .git / .hg / .svn 元数据目录。
    for show_ignored in [false, true] {
        let entries = service
            .handle(
                "files.list",
                json!({"workspaceId": &ws, "showIgnored": show_ignored}),
            )
            .unwrap();
        let names: Vec<&str> = entries
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["name"].as_str())
            .collect();
        assert!(!names.contains(&".git"));
        assert!(!names.contains(&".hg"));
        assert!(!names.contains(&".svn"));
    }

    let norm = |p: &str| p.replace('\\', "/");

    // 2. files.search 默认（showIgnored=false）跳过 dist/ 与点目录，直接命中真实源码。
    let default_search = service
        .handle(
            "files.search",
            json!({"workspaceId": &ws, "query": "App", "showIgnored": false}),
        )
        .unwrap();
    let default_paths: Vec<String> = default_search["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["displayPath"].as_str().map(norm))
        .collect();
    assert!(default_paths.contains(&"src/App.tsx".to_string()));
    assert!(!default_paths.contains(&"dist/App.bundle.js".to_string()));
    assert!(!default_paths.contains(&".hidden/App.txt".to_string()));

    // 3. 开启 showIgnored=true 后，普通构建产物与点目录恢复可搜。
    let full_search = service
        .handle(
            "files.search",
            json!({"workspaceId": &ws, "query": "App", "showIgnored": true}),
        )
        .unwrap();
    let full_paths: Vec<String> = full_search["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["displayPath"].as_str().map(norm))
        .collect();
    assert!(full_paths.contains(&"src/App.tsx".to_string()));
    assert!(full_paths.contains(&"dist/App.bundle.js".to_string()));
    assert!(full_paths.contains(&".hidden/App.txt".to_string()));
}

#[test]
fn workspace_review_allows_cache_named_regular_files_and_freezes_excluded_subdirs() {
    let mut f = Fixture::new(true);
    fs::create_dir_all(f.repo.join("src")).unwrap();
    fs::create_dir_all(f.workspace.join("notes/sub")).unwrap();
    fs::create_dir_all(f.workspace.join("node_modules/pkg")).unwrap();
    fs::write(f.repo.join(".gitignore"), "secret.txt\n").unwrap();
    fs::write(f.repo.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(f.repo.join("secret.txt"), "top-secret-in-child-repo\n").unwrap();
    fs::write(f.workspace.join("target"), "plain-file-named-target\n").unwrap();
    fs::write(
        f.workspace.join("notes/sub/venv"),
        "plain-file-named-venv\n",
    )
    .unwrap();
    fs::write(f.workspace.join("node_modules/pkg/index.js"), "dep\n").unwrap();
    git(&f.repo, &["add", ".gitignore", "src"]);
    git(
        &f.repo,
        &["commit", "-m", "feat: seed repo for frozen isolation"],
    );

    // 预先获取 repo/secret.txt 的 workspace pathKey，用于测试跨子仓库越界读取。
    let repo_entries = f.call(
        "files.list",
        json!({"workspaceId": &f.ws, "showIgnored": true}),
    );
    let repo_dir_key = repo_entries
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "repo")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let secret_key = f
        .call(
            "files.list",
            json!({"workspaceId": &f.ws, "pathKey": &repo_dir_key, "showIgnored": true}),
        )
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "secret.txt")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    let profile = f.profile();
    let created = f.call(
        "reviews.create",
        json!({
            "workspaceId": &f.ws,
            "mode": "codebase",
            "targets": [{
                "repoId": &f.ws,
                "targetKind": "workspace",
                "source": "working"
            }],
            "intent": "验证同名普通文件与冻结隔离清单",
            "profileId": profile,
            "policy": {"exclusions": []}
        }),
    );
    let review_id = created["reviewId"].as_str().unwrap().to_string();
    assert_eq!(
        created["context"]["repositories"][0]["excludedSubdirs"],
        json!(["repo"])
    );
    assert_eq!(created["manifest"][0]["totalFiles"], 2);
    assert_eq!(created["manifest"][0]["truncated"], false);

    // 1. 与重型缓存目录同名的普通文件（target、notes/sub/venv）均可被列出和读取。
    let listed = f.call(
        "context.list",
        json!({"reviewId": &review_id, "repoId": &f.ws, "source": "working"}),
    );
    assert_eq!(listed["truncated"], false);
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let target_key = items
        .iter()
        .find(|i| i["path"] == "target")
        .expect("regular file named target should be listed")["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let venv_key = items
        .iter()
        .find(|i| i["path"] == "notes/sub/venv")
        .expect("regular file named venv should be listed")["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    let target_read = f.call(
        "context.read",
        json!({"reviewId": &review_id, "repoId": &f.ws, "source": "working", "pathKey": &target_key}),
    );
    assert!(
        target_read["text"]
            .as_str()
            .unwrap()
            .contains("plain-file-named-target")
    );
    let venv_read = f.call(
        "context.read",
        json!({"reviewId": &review_id, "repoId": &f.ws, "source": "working", "pathKey": &venv_key}),
    );
    assert!(
        venv_read["text"]
            .as_str()
            .unwrap()
            .contains("plain-file-named-venv")
    );

    // 2. 审查中途破坏本机 Git，已冻结的 excludedSubdirs 隔离边界仍必须严格生效。
    f.service
        .handle(
            "git.configure",
            json!({"path": "/nonexistent-collate-git-binary"}),
        )
        .unwrap();
    let listed_after_git_lost = f.call(
        "context.list",
        json!({"reviewId": &review_id, "repoId": &f.ws, "source": "working"}),
    );
    let after_paths: Vec<&str> = listed_after_git_lost["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert_eq!(after_paths, vec!["notes/sub/venv", "target"]);

    let secret_read_err = f
        .service
        .handle(
            "context.read",
            json!({"reviewId": &review_id, "repoId": &f.ws, "source": "working", "pathKey": &secret_key}),
        )
        .unwrap_err();
    assert_eq!(secret_read_err.code, "FORBIDDEN_PATH");

    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": &review_id,
            "expectedVersion": 1,
            "rawMarkdown": "# Report\n- ok\n",
            "coverage": {
                "complete": true,
                "provided": [
                    {"repoId": &f.ws, "pathKey": &target_key},
                    {"repoId": &f.ws, "pathKey": &venv_key}
                ],
                "omitted": [],
                "limitations": []
            },
            "metadata": {}
        }),
    );
    let report_id = finished["reportId"].as_str().unwrap().to_string();

    // 报告归档后，即使 Git 仍不可用，reports.readFile 仍放行同名普通文件且拦住被冻结隔离的子仓库。
    let report_target = f.call(
        "reports.readFile",
        json!({"reportId": &report_id, "repoId": &f.ws, "path": "target"}),
    );
    assert!(
        report_target["text"]
            .as_str()
            .unwrap()
            .contains("plain-file-named-target")
    );
    let report_secret_err = f
        .service
        .handle(
            "reports.readFile",
            json!({"reportId": &report_id, "repoId": &f.ws, "path": "repo/secret.txt"}),
        )
        .unwrap_err();
    assert_eq!(report_secret_err.code, "FORBIDDEN_PATH");
}

#[cfg(unix)]
#[test]
fn workspace_traversal_reports_truncation_prunes_prefixes_and_blocks_complete_coverage() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let plain_ws = dir.path().join("trunc-ws");
    let locked_dir = plain_ws.join("locked_sibling");
    fs::create_dir_all(plain_ws.join("src")).unwrap();
    fs::create_dir_all(&locked_dir).unwrap();
    fs::write(
        plain_ws.join("src/main.rs"),
        "fn main() { println!(\"ok\"); }\n",
    )
    .unwrap();
    fs::write(locked_dir.join("hidden.rs"), "fn hidden() {}\n").unwrap();
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();

    // 若当前测试进程以 root 身份运行且不受 0o000 权限限制，跳过权限触发断言并清理。
    if fs::read_dir(&locked_dir).is_ok() {
        let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755));
        return;
    }

    let mut service = Service::open(&data).unwrap();
    let ws = service
        .handle("workspace.open", json!({"path": plain_ws}))
        .unwrap()["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let profile = service
        .handle(
            "profiles.save",
            json!({"name": "mock", "config": {"model": "m"}}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 0. repository.tree 必须把遍历截断标志透传给准备页。
    let trunc_tree = service
        .handle(
            "repository.tree",
            json!({"repoId": &ws, "targetKind": "workspace", "source": "working"}),
        )
        .unwrap();
    assert_eq!(trunc_tree["truncated"], true);

    // 1. 全目录审查遇到不可读子目录必须标记 truncated=true，且禁止声明 coverage.complete=true。
    let full_review = service
        .handle(
            "reviews.create",
            json!({
                "workspaceId": &ws,
                "mode": "codebase",
                "targets": [{"repoId": &ws, "targetKind": "workspace", "source": "working"}],
                "intent": "截断传播验证",
                "profileId": &profile,
                "policy": {"exclusions": []}
            }),
        )
        .unwrap();
    let full_review_id = full_review["reviewId"].as_str().unwrap().to_string();
    assert_eq!(full_review["manifest"][0]["truncated"], true);
    assert_eq!(full_review["context"]["repositories"][0]["truncated"], true);

    let full_list = service
        .handle(
            "context.list",
            json!({"reviewId": &full_review_id, "repoId": &ws, "source": "working"}),
        )
        .unwrap();
    assert_eq!(full_list["truncated"], true);
    let main_key = full_list["items"][0]["pathKey"]
        .as_str()
        .unwrap()
        .to_string();

    let full_search = service
        .handle(
            "context.search",
            json!({"reviewId": &full_review_id, "repoId": &ws, "source": "working", "query": "main"}),
        )
        .unwrap();
    assert_eq!(full_search["complete"], false);

    // 即便已读完所有可见文件，清单截断时 reviews.finish 也必须拒绝 complete=true。
    service
        .handle(
            "context.read",
            json!({"reviewId": &full_review_id, "repoId": &ws, "source": "working", "pathKey": &main_key}),
        )
        .unwrap();
    let finish_err = service
        .handle(
            "reviews.finish",
            json!({
                "reviewId": &full_review_id,
                "expectedVersion": 1,
                "rawMarkdown": "# Report\n- partial\n",
                "coverage": {
                    "complete": true,
                    "provided": [{"repoId": &ws, "pathKey": &main_key}],
                    "omitted": [],
                    "limitations": []
                },
                "metadata": {}
            }),
        )
        .unwrap_err();
    assert_eq!(
        finish_err.i18n_key.as_deref(),
        Some("reviews.completeCoverageMismatch")
    );

    // 2. 限定 paths: ["src"] 时，BFS 按前缀剪枝不进入 locked_sibling，不触发误截断。
    let scoped_review = service
        .handle(
            "reviews.create",
            json!({
                "workspaceId": &ws,
                "mode": "codebase",
                "targets": [{
                    "repoId": &ws,
                    "targetKind": "workspace",
                    "source": "working",
                    "paths": ["src"]
                }],
                "intent": "前缀剪枝验证",
                "profileId": &profile,
                "policy": {"exclusions": []}
            }),
        )
        .unwrap();
    let scoped_review_id = scoped_review["reviewId"].as_str().unwrap().to_string();
    assert_eq!(scoped_review["manifest"][0]["truncated"], false);
    let scoped_list = service
        .handle(
            "context.list",
            json!({"reviewId": &scoped_review_id, "repoId": &ws, "source": "working"}),
        )
        .unwrap();
    assert_eq!(scoped_list["truncated"], false);
    let scoped_search = service
        .handle(
            "context.search",
            json!({"reviewId": &scoped_review_id, "repoId": &ws, "source": "working", "query": "main"}),
        )
        .unwrap();
    assert_eq!(scoped_search["complete"], true);

    let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755));

    // 恢复权限后，repository.tree 不应再误报截断。
    let clean_tree = service
        .handle(
            "repository.tree",
            json!({"repoId": &ws, "targetKind": "workspace", "source": "working"}),
        )
        .unwrap();
    assert_eq!(clean_tree["truncated"], false);
}

#[test]
fn workspace_guardrails_block_case_variants_symlinks_root_git_repo_and_ignored_vcs_dirs() {
    // 1. 混合工作区：验证大小写变体护栏、reports.readFile 不写脏 path_tokens、symlink 拦截与阶段 3 忽略目录跳过 .hg/.svn。
    let mut f = Fixture::new(true);
    fs::write(f.repo.join(".gitignore"), "ignored_dir/\nsecret.txt\n").unwrap();
    fs::write(f.repo.join("secret.txt"), "repo-ignored-secret\n").unwrap();
    fs::create_dir_all(f.repo.join("ignored_dir/.hg")).unwrap();
    fs::create_dir_all(f.repo.join("ignored_dir/.svn")).unwrap();
    fs::write(f.repo.join("ignored_dir/.hg/hg_meta_marker.txt"), "hg\n").unwrap();
    fs::write(f.repo.join("ignored_dir/.svn/svn_meta_marker.txt"), "svn\n").unwrap();
    fs::write(
        f.repo.join("ignored_dir/visible_ignored_marker.txt"),
        "ok\n",
    )
    .unwrap();
    git(&f.repo, &["add", ".gitignore"]);
    git(&f.repo, &["commit", "-m", "chore: add gitignore"]);

    // 在工作区非仓库区域准备混合大小写缓存目录、VCS 元数据目录与正常源码。
    fs::create_dir_all(f.workspace.join("src")).unwrap();
    fs::create_dir_all(f.workspace.join("Node_Modules/pkg")).unwrap();
    fs::create_dir_all(f.workspace.join("Target/debug")).unwrap();
    fs::create_dir_all(f.workspace.join("pods")).unwrap();
    fs::create_dir_all(f.workspace.join(".git")).unwrap();
    fs::write(f.workspace.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        f.workspace.join("Node_Modules/pkg/index.js"),
        "module.exports = 1;\n",
    )
    .unwrap();
    fs::write(f.workspace.join("Target/debug/out.txt"), "artifact\n").unwrap();
    fs::write(f.workspace.join("pods/dep.swift"), "let x = 1\n").unwrap();
    fs::write(f.workspace.join(".git/config"), "[core]\n").unwrap();

    #[cfg(unix)]
    let outside_secret = {
        let secret = f._tmp.path().join("outside_secret.txt");
        fs::write(&secret, "TOP_SECRET_OUTSIDE\n").unwrap();
        std::os::unix::fs::symlink(&secret, f.workspace.join("leak_link")).unwrap();
        secret
    };
    #[cfg(unix)]
    let _ = &outside_secret;

    // 1a. files.search 开启 showIgnored 后，被忽略目录内部嵌套的 .hg/.svn 也必须被跳过，仅返回正常忽略文件。
    let search_hg = f.call(
        "files.search",
        json!({"workspaceId": &f.ws, "query": "hg_meta_marker", "showIgnored": true}),
    );
    assert!(search_hg["items"].as_array().unwrap().is_empty());
    let search_svn = f.call(
        "files.search",
        json!({"workspaceId": &f.ws, "query": "svn_meta_marker", "showIgnored": true}),
    );
    assert!(search_svn["items"].as_array().unwrap().is_empty());
    let search_visible = f.call(
        "files.search",
        json!({"workspaceId": &f.ws, "query": "visible_ignored_marker", "showIgnored": true}),
    );
    assert_eq!(search_visible["items"].as_array().unwrap().len(), 1);

    // 1b. repository.tree 跳过混合大小写缓存目录、VCS 元数据、子仓库与符号链接。
    let tree = f.call(
        "repository.tree",
        json!({"repoId": &f.ws, "targetKind": "workspace", "source": "working"}),
    );
    assert_eq!(tree["totalFiles"], 1);
    assert_eq!(tree["truncated"], false);

    let profile = f.call(
        "profiles.save",
        json!({"name": "mock", "config": {"model": "m"}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let created = f.call(
        "reviews.create",
        json!({
            "workspaceId": &f.ws,
            "mode": "codebase",
            "targets": [{"repoId": &f.ws, "targetKind": "workspace", "source": "working"}],
            "intent": "工作区纵深护栏回归测试",
            "profileId": &profile,
            "policy": {"exclusions": []}
        }),
    );
    let review_id = created["reviewId"].as_str().unwrap().to_string();

    // 1c. 即使先通过 files.list 拿到符号链接的 pathKey，工作区模式 context.read 也必须拦截。
    #[cfg(unix)]
    {
        let root_entries = f.call(
            "files.list",
            json!({"workspaceId": &f.ws, "showIgnored": true}),
        );
        let link_key = root_entries
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "leak_link")
            .and_then(|n| n["pathKey"].as_str())
            .expect("files.list should return leak_link entry")
            .to_string();
        let link_read_err = f
            .service
            .handle(
                "context.read",
                json!({
                    "reviewId": &review_id,
                    "repoId": &f.ws,
                    "source": "working",
                    "pathKey": &link_key
                }),
            )
            .unwrap_err();
        assert_eq!(link_read_err.code, "FORBIDDEN_PATH");
    }

    // 归档报告以便验证 reports.readFile 的路径护栏与 path_tokens 隔离。
    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": &review_id,
            "expectedVersion": 1,
            "rawMarkdown": "# Report\n- ok\n",
            "coverage": {
                "complete": false,
                "provided": [],
                "omitted": [],
                "limitations": []
            },
            "metadata": {}
        }),
    );
    let report_id = finished["reportId"].as_str().unwrap().to_string();

    // 1d. reports.readFile 必须拒绝大小写变体路径（.GIT/config、Node_Modules、Target、PODS）、symlink 及不写脏 path_tokens。
    let mut forbidden_paths = vec![
        ".GIT/config",
        "Node_Modules/pkg/index.js",
        "Target/debug/out.txt",
        "PODS/dep.swift",
    ];
    #[cfg(unix)]
    forbidden_paths.push("leak_link");
    #[cfg(any(windows, target_os = "macos"))]
    forbidden_paths.push("Repo/secret.txt");

    for bad_path in &forbidden_paths {
        let err = f
            .service
            .handle(
                "reports.readFile",
                json!({
                    "reportId": &report_id,
                    "repoId": &f.ws,
                    "path": bad_path
                }),
            )
            .unwrap_err();
        assert_eq!(
            err.code, "FORBIDDEN_PATH",
            "expected FORBIDDEN_PATH for {bad_path}"
        );
    }

    // 验证 reports.readFile 在拒绝非法路径前未向 path_tokens 写入脏记录（leak_link 已由 files.list 生成，跳过）。
    let conn = rusqlite::Connection::open(f.data.join("state.sqlite3")).unwrap();
    for bad_path in [".GIT/config", "Node_Modules/pkg/index.js", "PODS/dep.swift"] {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM path_tokens WHERE owner_id=?1 AND raw_path=?2",
                rusqlite::params![&f.ws, bad_path.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 0,
            "forbidden path {bad_path} must not create path_tokens row"
        );
    }

    // 2. 工作空间根目录本身是 Git 仓库：Git 可用时禁止 targetKind="workspace"；无 Git 时仍允许降级审查。
    let root_tmp = tempfile::tempdir().unwrap();
    let root_ws = root_tmp.path().join("root-git-repo");
    let root_data = root_tmp.path().join("data");
    init(&root_ws);
    fs::write(root_ws.join(".gitignore"), "local_ignored.txt\n").unwrap();
    fs::write(root_ws.join("tracked.rs"), "fn tracked() {}\n").unwrap();
    fs::write(root_ws.join("local_ignored.txt"), "secret\n").unwrap();
    git(&root_ws, &["add", ".gitignore", "tracked.rs"]);
    git(&root_ws, &["commit", "-m", "initial"]);

    let mut svc = Service::open(&root_data).unwrap();
    let root_ws_id = svc
        .handle("workspace.open", json!({"path": &root_ws}))
        .unwrap()["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let root_profile = svc
        .handle(
            "profiles.save",
            json!({"name": "mock", "config": {"model": "m"}}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let tree_err = svc
        .handle(
            "repository.tree",
            json!({"repoId": &root_ws_id, "targetKind": "workspace", "source": "working"}),
        )
        .unwrap_err();
    assert_eq!(
        tree_err.i18n_key.as_deref(),
        Some("reviews.workspaceRootIsGitRepo")
    );

    let create_err = svc
        .handle(
            "reviews.create",
            json!({
                "workspaceId": &root_ws_id,
                "mode": "codebase",
                "targets": [{"repoId": &root_ws_id, "targetKind": "workspace", "source": "working"}],
                "intent": "根仓库不得绕过 gitignore",
                "profileId": &root_profile,
                "policy": {"exclusions": []}
            }),
        )
        .unwrap_err();
    assert_eq!(
        create_err.i18n_key.as_deref(),
        Some("reviews.workspaceRootIsGitRepo")
    );

    // 模拟本机无可用 Git：同一目录应允许按普通文件夹降级。
    svc.handle(
        "git.configure",
        json!({"path": "/nonexistent-collate-git-binary"}),
    )
    .unwrap();
    let fallback_tree = svc
        .handle(
            "repository.tree",
            json!({"repoId": &root_ws_id, "targetKind": "workspace", "source": "working"}),
        )
        .unwrap();
    assert!(fallback_tree["totalFiles"].as_u64().unwrap() >= 2);
}

#[test]
fn resolve_workspace_for_path_handles_user_multi_workspace_cli_and_forgotten_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let parent_a = dir.path().join("parent-a");
    let repo = parent_a.join("repo-x");
    init(&repo);
    fs::write(repo.join("a.txt"), "v1\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let mut svc = Service::open(&data).unwrap();

    // 1. 尚未在任何工作空间登记的仓库：创建 origin='cli' 的隐式工作空间。
    let resolved = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": repo.join("a.txt").to_string_lossy() }),
        )
        .unwrap();
    let cli_ws_id = resolved["workspaceId"].as_str().unwrap().to_string();
    assert_eq!(resolved["origin"], "cli");
    assert_eq!(resolved["created"], true);
    let common_id = resolved["commonDirIdentity"].as_str().unwrap().to_string();

    // 信任 CRUD 校验。
    assert_eq!(
        svc.handle("trust.check", json!({ "commonDirIdentity": &common_id }))
            .unwrap()["trusted"],
        false
    );
    svc.handle(
        "trust.add",
        json!({
            "commonDirIdentity": &common_id,
            "displayPath": repo.to_string_lossy(),
            "source": "cli-trust",
        }),
    )
    .unwrap();
    assert_eq!(
        svc.handle("trust.check", json!({ "commonDirIdentity": &common_id }))
            .unwrap()["trusted"],
        true
    );
    assert_eq!(
        svc.handle("trust.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    svc.handle("trust.revoke", json!({ "commonDirIdentity": &common_id }))
        .unwrap();
    assert_eq!(
        svc.handle("trust.check", json!({ "commonDirIdentity": &common_id }))
            .unwrap()["trusted"],
        false
    );

    // 2. 一键固定（workspace.pin）升格为 origin='user'。
    svc.handle("workspace.pin", json!({ "workspaceId": &cli_ws_id }))
        .unwrap();
    let ws_list = svc.handle("workspace.list", json!({})).unwrap();
    let pinned = ws_list
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == cli_ws_id)
        .unwrap();
    assert_eq!(pinned["origin"], "user");

    // 3. 遗忘该工作空间后再次通过 CLI 解析：必须恢复为 origin='cli'，不得强行复活回用户主侧栏。
    svc.handle("workspace.forget", json!({ "workspaceId": &cli_ws_id }))
        .unwrap();
    let after_forget = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": repo.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(after_forget["workspaceId"], cli_ws_id);
    assert_eq!(after_forget["origin"], "cli");

    // 4. 在多个活跃用户工作空间同时包含该仓库时，选择 updated_at 最新的一条。
    let ws_parent = svc
        .handle(
            "workspace.open",
            json!({ "path": parent_a.to_string_lossy() }),
        )
        .unwrap()["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let ws_direct = svc
        .handle("workspace.open", json!({ "path": repo.to_string_lossy() }))
        .unwrap()["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    // 人为将 ws_parent 的 updated_at 设得更新，验证 resolveForPath 命中最新一条。
    svc.store
        .db
        .execute(
            "UPDATE workspaces SET updated_at='2099-01-01T00:00:00.000Z' WHERE id=?1",
            [&ws_parent],
        )
        .unwrap();
    let picked = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": repo.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(picked["workspaceId"], ws_parent);
    assert_ne!(ws_parent, ws_direct);
}

#[test]
fn resolve_workspace_for_path_supports_plain_folder_multi_repo_and_skip_empty_capture() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut svc = Service::open(&data).unwrap();

    // 1. 普通无 Git 文件夹：自动创建 origin='cli' 工作空间，再次解析复用且 created=false。
    let plain = dir.path().join("plain-folder");
    fs::create_dir_all(plain.join("src")).unwrap();
    fs::write(plain.join("src/index.ts"), "export const x = 1;\n").unwrap();

    let first_plain = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": plain.to_string_lossy() }),
        )
        .unwrap();
    let plain_ws_id = first_plain["workspaceId"].as_str().unwrap().to_string();
    assert_eq!(first_plain["origin"], "cli");
    assert_eq!(first_plain["created"], true);
    assert_eq!(first_plain["kind"], "folder");
    assert!(first_plain["repoId"].is_null());
    assert_eq!(first_plain["repositories"].as_array().unwrap().len(), 0);

    let second_plain = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": plain.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(second_plain["workspaceId"], plain_ws_id);
    assert_eq!(second_plain["created"], false);

    // 固定为用户工作空间后，传入内部子目录 src 应命中该工作空间并返回 subpath="src"。
    svc.handle("workspace.pin", json!({ "workspaceId": &plain_ws_id }))
        .unwrap();
    let sub_plain = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": plain.join("src").to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(sub_plain["workspaceId"], plain_ws_id);
    assert_eq!(sub_plain["origin"], "user");
    assert_eq!(sub_plain["subpath"], "src");

    // 2. 多仓父目录（包含两个 Git 子仓库）：自动发现两个仓库，子仓解析自动归并到父工作空间。
    let multi = dir.path().join("multi-ws");
    let repo_a = multi.join("repo-a");
    let repo_b = multi.join("repo-b");
    init(&repo_a);
    init(&repo_b);
    fs::write(repo_a.join("a.rs"), "pub fn a() {}\n").unwrap();
    git(&repo_a, &["add", "."]);
    git(&repo_a, &["commit", "-m", "init a"]);
    fs::write(repo_b.join("b.rs"), "pub fn b() {}\n").unwrap();
    git(&repo_b, &["add", "."]);
    git(&repo_b, &["commit", "-m", "init b"]);

    let multi_res = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": multi.to_string_lossy() }),
        )
        .unwrap();
    let multi_ws_id = multi_res["workspaceId"].as_str().unwrap().to_string();
    assert_eq!(multi_res["origin"], "cli");
    assert_eq!(multi_res["created"], true);
    assert_eq!(multi_res["kind"], "multi-repo");
    assert!(multi_res["repoId"].is_null());
    let multi_repos = multi_res["repositories"].as_array().unwrap();
    assert_eq!(multi_repos.len(), 2);

    // 传入其中一个子仓库 repo-a，应自动复用多仓父工作空间，并聚焦 repo-a。
    let focused_a = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": repo_a.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(focused_a["workspaceId"], multi_ws_id);
    assert_eq!(focused_a["created"], false);
    assert_eq!(focused_a["kind"], "repository");
    assert!(focused_a["repoId"].as_str().is_some());

    // 3. 在活跃用户多仓工作空间内新建第三个子仓库 repo-c（未手动刷新），解析 repo-c 应直接并入该父工作空间。
    svc.handle("workspace.pin", json!({ "workspaceId": &multi_ws_id }))
        .unwrap();
    let repo_c = multi.join("repo-c");
    init(&repo_c);
    fs::write(repo_c.join("c.rs"), "pub fn c() {}\n").unwrap();
    git(&repo_c, &["add", "."]);
    git(&repo_c, &["commit", "-m", "init c"]);
    let focused_c = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": repo_c.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(focused_c["workspaceId"], multi_ws_id);
    assert_eq!(focused_c["origin"], "user");
    assert_eq!(focused_c["repositories"].as_array().unwrap().len(), 3);

    // 3b. 多仓用户工作空间内的非 Git 普通子目录 docs 应命中父工作空间，kind="folder" 且 subpath="docs"。
    let docs_dir = multi.join("docs");
    fs::create_dir_all(&docs_dir).unwrap();
    fs::write(docs_dir.join("guide.md"), "# Guide\n").unwrap();
    let docs_res = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": docs_dir.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(docs_res["workspaceId"], multi_ws_id);
    assert_eq!(docs_res["origin"], "user");
    assert_eq!(docs_res["kind"], "folder");
    assert!(docs_res["repoId"].is_null());
    assert_eq!(docs_res["subpath"], "docs");

    // 4. 多仓 captureBatch + skipEmpty=true：仅 repo-a 有改动时跳过干净的 repo-b/repo-c，全部干净时返回 EMPTY_WORKING_TREE。
    let all_specs: Vec<Value> = focused_c["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            json!({
                "repoId": r["id"],
                "targetKind": "working-tree",
                "includeUntracked": true,
            })
        })
        .collect();
    let all_clean_err = svc
        .handle(
            "snapshot.captureBatch",
            json!({
                "workspaceId": &multi_ws_id,
                "repositories": &all_specs,
                "skipEmpty": true,
            }),
        )
        .unwrap_err();
    assert_eq!(all_clean_err.code, "EMPTY_WORKING_TREE");

    fs::write(repo_a.join("a.rs"), "pub fn a() -> i32 { 42 }\n").unwrap();
    let captured = svc
        .handle(
            "snapshot.captureBatch",
            json!({
                "workspaceId": &multi_ws_id,
                "repositories": &all_specs,
                "skipEmpty": true,
            }),
        )
        .unwrap();
    let snaps = captured.as_array().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0]["repositoryDisplayName"], "repo-a");
}

#[test]
fn dual_process_lease_child_helper() {
    let Ok(root_str) = std::env::var("COLLATE_LEASE_TEST_ROOT") else {
        return;
    };
    let root = PathBuf::from(root_str);
    let mut svc = Service::open_with_mode(&root, collate_core::store::OpenMode::Cli).unwrap();
    let ws_dir = root.parent().unwrap().join("ws");
    let ws = svc
        .handle(
            "workspace.open",
            json!({ "path": ws_dir.to_string_lossy() }),
        )
        .unwrap()["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let profile = svc
        .handle(
            "profiles.save",
            json!({"name": "p", "config": {"model": "m"}}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let rev = svc
        .handle(
            "reviews.create",
            json!({
                "workspaceId": ws,
                "mode": "codebase",
                "targets": [{"repoId": ws, "targetKind": "workspace", "source": "working"}],
                "intent": "lease child",
                "profileId": profile,
                "policy": {"exclusions": []}
            }),
        )
        .unwrap();
    let rev_id = rev["reviewId"].as_str().unwrap();
    let ready_tmp = root.join("child-ready.tmp");
    let ready_path = root.join("child-ready.txt");
    fs::write(&ready_tmp, format!("{rev_id}:{}", svc.session())).unwrap();
    fs::rename(&ready_tmp, &ready_path).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(30));
}

#[test]
fn dual_process_sigkill_preserves_live_session_and_recovers_after_crash() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let ws_dir = dir.path().join("ws");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join("hello.rs"), "fn main() {}\n").unwrap();

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "dual_process_lease_child_helper",
            "--test-threads=1",
        ])
        .env("COLLATE_LEASE_TEST_ROOT", &data)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let ready_path = data.join("child-ready.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (rev_id, child_session) = loop {
        if let Ok(content) = fs::read_to_string(&ready_path) {
            let mut parts = content.trim().splitn(2, ':');
            break (
                parts.next().unwrap().to_string(),
                parts.next().unwrap().to_string(),
            );
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut err_buf = String::new();
            if let Some(mut se) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut se, &mut err_buf);
            }
            panic!("child exited before ready file (status={status}): {err_buf}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for dual-process lease child"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    // 子进程存活期间：无论是 Cli 还是 Desktop 多次打开状态库，都绝不误杀其进行中任务！
    {
        let mut peer_cli =
            Service::open_with_mode(&data, collate_core::store::OpenMode::Cli).unwrap();
        let inspected = peer_cli
            .handle("reviews.inspect", json!({ "reviewId": &rev_id }))
            .unwrap();
        assert_eq!(inspected["state"], "running");
        assert_eq!(inspected["ownerSession"], child_session);

        let mut peer_desktop =
            Service::open_with_mode(&data, collate_core::store::OpenMode::Desktop).unwrap();
        let inspected2 = peer_desktop
            .handle("reviews.inspect", json!({ "reviewId": &rev_id }))
            .unwrap();
        assert_eq!(inspected2["state"], "running");
    }

    // 强制 kill -9 子进程，内核自动释放其租约锁。
    child.kill().unwrap();
    let _ = child.wait();

    // 崩溃后另一进程打开库：精准回收该死亡会话的任务并删除其残留锁文件。
    let mut recovery = Service::open_with_mode(&data, collate_core::store::OpenMode::Cli).unwrap();
    let after = recovery
        .handle("reviews.inspect", json!({ "reviewId": &rev_id }))
        .unwrap();
    assert_eq!(after["state"], "interrupted");
    assert!(
        !data
            .join(format!(".locks/session-{child_session}.lock"))
            .exists(),
        "stale lock file should be removed after recovery"
    );
}

#[test]
fn working_tree_snapshot_is_side_effect_free_and_covers_all_git_states_and_only_paths() {
    let mut f = Fixture::new(true);
    // 准备基础提交：保留 mod.txt, del.txt, ren_old.txt, mm.txt。
    fs::write(f.repo.join("mod.txt"), "base-mod\n").unwrap();
    fs::write(f.repo.join("del.txt"), "base-del\n").unwrap();
    fs::write(f.repo.join("ren_old.txt"), "rename-body\nline2\n").unwrap();
    fs::write(f.repo.join("mm.txt"), "head-mm\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "seed working tree cases"]);

    // 构造全矩阵工作区状态：
    // M (unstaged), D (unstaged), R (staged rename), MM (partial staged + edited),
    // AM (staged add + edited), AD (staged add + deleted -> net zero skipped),
    // untracked, binary, .env + .ENV (excluded), symlink (unix).
    fs::write(f.repo.join("mod.txt"), "disk-mod\n").unwrap();
    fs::remove_file(f.repo.join("del.txt")).unwrap();
    git(&f.repo, &["mv", "ren_old.txt", "ren_new.txt"]);
    fs::write(f.repo.join("mm.txt"), "staged-mm\n").unwrap();
    git(&f.repo, &["add", "mm.txt"]);
    fs::write(f.repo.join("mm.txt"), "final-disk-mm\n").unwrap();
    fs::write(f.repo.join("am.txt"), "staged-am\n").unwrap();
    git(&f.repo, &["add", "am.txt"]);
    fs::write(f.repo.join("am.txt"), "final-disk-am\n").unwrap();
    fs::write(f.repo.join("ad.txt"), "transient-ad\n").unwrap();
    git(&f.repo, &["add", "ad.txt"]);
    fs::remove_file(f.repo.join("ad.txt")).unwrap();
    fs::write(f.repo.join("untracked.rs"), "pub fn hi() {}\n").unwrap();
    fs::write(f.repo.join("bin.dat"), b"\x00\x01\x02\xff").unwrap();
    fs::write(f.repo.join(".env"), "SECRET_KEY=topsecret\n").unwrap();
    fs::create_dir_all(f.repo.join("sub")).unwrap();
    fs::write(f.repo.join("sub/.ENV"), "UPPER_SECRET=topsecret2\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/hosts", f.repo.join("link.txt")).unwrap();
    }

    // 记录捕获前的 .git/index 字节与 .git/objects 数量，验证零副作用。
    let index_before = fs::read(f.repo.join(".git/index")).unwrap();
    let count_objects = |root: &Path| -> usize {
        let mut count = 0;
        let obj_dir = root.join(".git/objects");
        for entry in fs::read_dir(&obj_dir).unwrap().flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                count += fs::read_dir(entry.path()).unwrap().count();
            }
        }
        count
    };
    let objects_before = count_objects(&f.repo);

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "working-tree",
                "includeUntracked": true,
                "exclusions": [".env*"]
            }]
        }),
    );
    let snap = &snaps[0];
    assert_eq!(snap["targetKind"], "working-tree");

    // 断言 .git/index 与 .git/objects 零修改！
    assert_eq!(fs::read(f.repo.join(".git/index")).unwrap(), index_before);
    assert_eq!(count_objects(&f.repo), objects_before);

    let files = snap["files"].as_array().unwrap();
    let find_file = |p: &str| files.iter().find(|item| item["displayPath"] == p);

    assert!(find_file("ad.txt").is_none(), "AD net-zero must be skipped");
    assert_eq!(find_file("mod.txt").unwrap()["change"], "modified");
    assert_eq!(find_file("del.txt").unwrap()["change"], "deleted");
    assert_eq!(find_file("ren_new.txt").unwrap()["change"], "renamed");
    assert_eq!(
        find_file("ren_new.txt").unwrap()["oldDisplayPath"],
        "ren_old.txt"
    );
    assert_eq!(find_file("untracked.rs").unwrap()["change"], "added");
    assert_eq!(find_file("bin.dat").unwrap()["after"]["binary"], true);

    // MM 必须对比 HEAD -> final-disk-mm（而不是 staged-mm）。
    let mm_key = find_file("mm.txt").unwrap()["pathKey"].as_str().unwrap();
    let mm_diff = f.call(
        "snapshot.diff",
        json!({ "snapshotId": snap["id"], "pathKey": mm_key }),
    );
    assert_eq!(mm_diff["before"]["text"], "head-mm\n");
    assert_eq!(mm_diff["after"]["text"], "final-disk-mm\n");

    // .env 与 sub/.ENV 必须标记 omitted 且绝不将明文写入 content/sha256。
    for secret_name in [".env", "sub/.ENV"] {
        let entry = find_file(secret_name).unwrap();
        assert_eq!(entry["after"]["kind"], "omitted");
        assert!(entry["after"]["blobId"].is_null());
    }

    #[cfg(unix)]
    {
        let link_entry = find_file("link.txt").unwrap();
        assert_eq!(link_entry["after"]["mode"], "120000");
        let link_diff = f.call(
            "snapshot.diff",
            json!({ "snapshotId": snap["id"], "pathKey": link_entry["pathKey"] }),
        );
        assert_eq!(link_diff["after"]["text"], "/etc/hosts");
    }

    // 验证 onlyPaths 精确白名单过滤（面向 Hook session_touched_paths）。
    let filtered = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "working-tree",
                "onlyPaths": ["untracked.rs", "mod.txt"]
            }]
        }),
    );
    let filtered_paths: Vec<&str> = filtered[0]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["displayPath"].as_str().unwrap())
        .collect();
    assert_eq!(filtered_paths.len(), 2);
    assert!(filtered_paths.contains(&"untracked.rs"));
    assert!(filtered_paths.contains(&"mod.txt"));

    // 验证 working-tree 审查归档后，即使后续工作区文件被改动，reports.readFile 仍返回冻结版本。
    let profile = f.profile();
    let rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [filtered[0]["id"]],
            "intent": "wt test",
            "profileId": profile,
            "policy": { "exclusions": [".env*"] }
        }),
    );
    assert_eq!(rev["context"]["reviewMode"], "working-tree");
    let provided: Vec<Value> = filtered[0]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!({ "snapshotId": filtered[0]["id"], "pathKey": item["pathKey"] }))
        .collect();
    let done = f.call(
        "reviews.finish",
        json!({
            "reviewId": rev["reviewId"],
            "expectedVersion": 1,
            "rawMarkdown": "# WT report",
            "coverage": { "complete": true, "provided": provided, "omitted": [] },
            "metadata": {},
            "trigger": "cli"
        }),
    );
    fs::write(f.repo.join("mod.txt"), "mutated-after-report\n").unwrap();
    let read_back = f.call(
        "reports.readFile",
        json!({
            "reportId": done["reportId"],
            "repoId": f.rid,
            "path": "mod.txt"
        }),
    );
    assert_eq!(read_back["text"], "disk-mod\n");
}

#[test]
fn working_tree_snapshot_supports_unborn_head_and_rejects_index_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let repo = dir.path().join("unborn");
    init(&repo);
    fs::write(repo.join("first.rs"), "fn main() {}\n").unwrap();

    let mut svc = Service::open(&data).unwrap();
    let resolved = svc
        .handle(
            "workspace.resolveForPath",
            json!({ "path": repo.to_string_lossy() }),
        )
        .unwrap();
    let snaps = svc
        .handle(
            "snapshot.captureBatch",
            json!({
                "workspaceId": resolved["workspaceId"],
                "repositories": [{
                    "repoId": resolved["repoId"],
                    "targetKind": "working-tree"
                }]
            }),
        )
        .unwrap();
    assert_eq!(snaps[0]["targetKind"], "working-tree");
    assert!(snaps[0]["headOid"].is_null());
    assert_eq!(snaps[0]["files"][0]["displayPath"], "first.rs");

    // 构造真实合并冲突，验证 working-tree 返回 INDEX_CONFLICT。
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("c.txt"), "base\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "base"]);
    git(&f.repo, &["checkout", "-b", "side"]);
    fs::write(f.repo.join("c.txt"), "side\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "side"]);
    git(&f.repo, &["checkout", "main"]);
    fs::write(f.repo.join("c.txt"), "main\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "main"]);
    let _ = Command::new("git")
        .current_dir(&f.repo)
        .args(["merge", "side"])
        .output();
    let err = f
        .service
        .handle(
            "snapshot.captureBatch",
            json!({
                "workspaceId": f.ws,
                "repositories": [{ "repoId": f.rid, "targetKind": "working-tree" }]
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "INDEX_CONFLICT");
}

#[test]
fn range_snapshot_uses_three_dot_merge_base_and_optional_working_overlay() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("shared.txt"), "v0\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "common ancestor"]);

    git(&f.repo, &["checkout", "-b", "feat"]);
    fs::write(f.repo.join("feat.rs"), "pub fn feat() {}\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "feat commit"]);

    // main 分叉前进：三点 merge-base 对比时，main 的新文件不应混入 feat 范围。
    git(&f.repo, &["checkout", "main"]);
    fs::write(f.repo.join("main_only.rs"), "pub fn main_only() {}\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "main advance"]);

    git(&f.repo, &["checkout", "feat"]);
    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "range",
                "baseRef": "main"
            }]
        }),
    );
    let snap = &snaps[0];
    assert_eq!(snap["targetKind"], "range");
    assert_eq!(snap["baseRef"], "main");
    assert!(snap["mergeBaseOid"].as_str().is_some());
    let paths: Vec<&str> = snap["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["displayPath"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["feat.rs"]);

    // 开启 includeWorking 后叠加工作区修改。
    fs::write(f.repo.join("wip.rs"), "pub fn wip() {}\n").unwrap();
    let snaps_wt = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "range",
                "baseRef": "main",
                "includeWorking": true
            }]
        }),
    );
    let paths_wt: Vec<&str> = snaps_wt[0]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["displayPath"].as_str().unwrap())
        .collect();
    assert_eq!(paths_wt.len(), 2);
    assert!(paths_wt.contains(&"feat.rs"));
    assert!(paths_wt.contains(&"wip.rs"));
}

#[test]
fn working_tree_snapshot_deduplicates_git_rm_cached_modified_file() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("tracked.rs"), "pub fn v1() -> i32 { 1 }\n").unwrap();
    git(&f.repo, &["add", "tracked.rs"]);
    git(&f.repo, &["commit", "-m", "add tracked.rs"]);

    // `git rm --cached` 后保留并修改磁盘文件：git status --porcelain=v2 同时输出 `1 D.` 与 `? tracked.rs`。
    git(&f.repo, &["rm", "--cached", "tracked.rs"]);
    fs::write(f.repo.join("tracked.rs"), "pub fn v1() -> i32 { 2 }\n").unwrap();

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "working-tree",
                "includeUntracked": true
            }]
        }),
    );
    let files = snaps[0]["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["displayPath"], "tracked.rs");
    assert_eq!(files[0]["change"], "modified");
    assert_eq!(files[0]["before"]["kind"], "stored");
    assert_eq!(files[0]["after"]["kind"], "stored");
}

#[test]
fn range_snapshot_merges_working_tree_rename_and_post_rename_delete() {
    let mut f = Fixture::new(true);
    let base_a = "pub fn alpha_v0() {\n    let x = 1;\n    let y = 2;\n    let z = x + y;\n    println!(\"{z}\");\n}\n";
    let base_c = "pub fn gamma_v0() {\n    let p = 10;\n    let q = 20;\n    let r = p + q;\n    println!(\"{r}\");\n}\n";
    fs::write(f.repo.join("a.rs"), base_a).unwrap();
    fs::write(f.repo.join("c.rs"), base_c).unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "base"]);

    git(&f.repo, &["checkout", "-b", "feat"]);
    // merge-base..HEAD：修改 a.rs，同时把 c.rs 重命名为 d.rs。
    let head_a = base_a.replace("let z = x + y;", "let z = x + y + 1;");
    fs::write(f.repo.join("a.rs"), &head_a).unwrap();
    git(&f.repo, &["mv", "c.rs", "d.rs"]);
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "modify a and rename c to d"]);

    // 工作区：把 a.rs 重命名为 b.rs，同时删除 d.rs。
    git(&f.repo, &["mv", "a.rs", "b.rs"]);
    fs::remove_file(f.repo.join("d.rs")).unwrap();

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "range",
                "baseRef": "main",
                "includeWorking": true
            }]
        }),
    );
    let snap = &snaps[0];
    let files = snap["files"].as_array().unwrap();
    // 不应再保留陈旧的 a.rs，也不应出现 path=d.rs + oldPath=c.rs 的错位删除条目。
    let paths: Vec<&str> = files
        .iter()
        .map(|item| item["displayPath"].as_str().unwrap())
        .collect();
    assert!(!paths.contains(&"a.rs"), "stale a.rs remained: {paths:?}");
    assert!(
        !paths.contains(&"d.rs"),
        "misaligned d.rs remained: {paths:?}"
    );

    let entry_b = files
        .iter()
        .find(|item| item["displayPath"] == "b.rs")
        .expect("b.rs present");
    assert_eq!(entry_b["change"], "renamed");
    assert_eq!(entry_b["oldDisplayPath"], "a.rs");
    // b.rs 的 before 内容必须是 merge-base 里的 base_a（而不是 HEAD 的 head_a）！
    let diff_b = f.call(
        "snapshot.diff",
        json!({
            "snapshotId": snap["id"],
            "pathKey": entry_b["pathKey"]
        }),
    );
    assert_eq!(diff_b["before"]["text"].as_str().unwrap(), base_a);

    let entry_c = files
        .iter()
        .find(|item| item["displayPath"] == "c.rs")
        .expect("c.rs coalesced deletion present");
    assert_eq!(entry_c["change"], "deleted");
    assert!(entry_c["oldDisplayPath"].is_null());
}

#[test]
fn git_resolve_commit_oid_rejects_option_injection() {
    let f = Fixture::new(true);
    let git = collate_core::git::Git::locate(None).unwrap();
    for bad in ["--default=HEAD", "-n1", "HEAD --all", "HEAD\nfoo", ""] {
        let err = git.resolve_commit_oid(&f.repo, bad).unwrap_err();
        assert_eq!(
            err.code, "INVALID_ARGUMENT",
            "expected rejection for {bad:?}"
        );
    }
    let head = git.resolve_commit_oid(&f.repo, "HEAD").unwrap();
    assert!(head.len() >= 40);
}

#[test]
fn staged_and_commit_snapshots_omit_excluded_files_without_storing_blobs() {
    let mut f = Fixture::new(true);
    let secret_payload = "TOP_SECRET_COLLATE_TOKEN_987654321\n";
    fs::write(f.repo.join(".env"), secret_payload).unwrap();
    fs::write(f.repo.join("app.rs"), "pub fn ok() -> i32 { 42 }\n").unwrap();
    git(&f.repo, &["add", "."]);

    let has_leaked_blob = |data_dir: &Path| -> bool {
        let sha_dir = data_dir.join("content").join("sha256");
        if !sha_dir.exists() {
            return false;
        }
        let mut stack = vec![sha_dir];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(bytes) = fs::read(&p)
                    && bytes
                        .windows(secret_payload.trim().len())
                        .any(|w| w == secret_payload.trim().as_bytes())
                {
                    return true;
                }
            }
        }
        false
    };

    // 1. staged 快照：.env 应被 omitted 且明文绝不写入 content/sha256/。
    let staged_snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "exclusions": [".env*"]
            }]
        }),
    );
    let staged_files = staged_snaps[0]["files"].as_array().unwrap();
    let staged_env = staged_files
        .iter()
        .find(|item| item["displayPath"] == ".env")
        .expect(".env entry present");
    assert_eq!(staged_env["before"]["kind"], "omitted");
    assert_eq!(staged_env["after"]["kind"], "omitted");
    assert!(staged_env["after"]["blobId"].is_null());
    assert!(
        !has_leaked_blob(&f.data),
        "excluded .env blob must never be written to content/sha256 during staged capture"
    );

    // 2. commit 快照：提交后同样过滤 .env，不落盘敏感明文。
    git(&f.repo, &["commit", "-m", "add env and app"]);
    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    let commit_snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "commit",
                "commitOid": head,
                "exclusions": [".env*"]
            }]
        }),
    );
    let commit_files = commit_snaps[0]["files"].as_array().unwrap();
    let commit_env = commit_files
        .iter()
        .find(|item| item["displayPath"] == ".env")
        .expect(".env entry present in commit snapshot");
    assert_eq!(commit_env["before"]["kind"], "omitted");
    assert_eq!(commit_env["after"]["kind"], "omitted");
    assert!(commit_env["after"]["blobId"].is_null());
    assert!(
        !has_leaked_blob(&f.data),
        "excluded .env blob must never be written to content/sha256 during commit capture"
    );
}

#[test]
fn reviews_complete_without_report_marks_session_completed_and_not_resumable() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("src.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(&f.repo, &["add", "."]);
    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{ "repoId": f.rid }]
        }),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();
    let profile_id = f.call(
        "profiles.save",
        json!({
            "name": "NoReportProf",
            "config": {
                "provider": "compatible",
                "baseUrl": "https://example.invalid/v1",
                "model": "m",
                "authMode": "none",
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 10,
                "timeoutSeconds": 10,
                "exclusions": [],
                "thinking": "default"
            }
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();

    let created = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "hook pass without archiving",
            "profileId": profile_id,
            "policy": { "exclusions": [] }
        }),
    );
    let review_id = created["reviewId"].as_str().unwrap().to_string();

    let completed = f.call(
        "reviews.completeWithoutReport",
        json!({
            "reviewId": review_id,
            "expectedVersion": 1,
            "coverage": { "complete": true, "provided": [], "omitted": [] }
        }),
    );
    assert_eq!(completed["state"], "completed");
    assert!(completed["reportId"].is_null());

    // 幂等重放仍返回 completed。
    let replay = f.call(
        "reviews.completeWithoutReport",
        json!({ "reviewId": review_id }),
    );
    assert_eq!(replay["state"], "completed");

    // 无报告的 completed 会话不可被当作 cancelled/failed 恢复。
    let resume_err = f
        .service
        .handle("reviews.resume", json!({ "reviewId": review_id }))
        .unwrap_err();
    assert_eq!(resume_err.code, "STATE_CHANGED");
}

#[test]
fn reports_list_filters_by_trigger_and_strict_single_repo_identity() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let ws_root = dir.path().join("multi-ws");
    let repo_a = ws_root.join("repo-a");
    let repo_b = ws_root.join("repo-b");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();
    for r in [&repo_a, &repo_b] {
        git(r, &["init"]);
        git(r, &["config", "user.email", "t@example.com"]);
        git(r, &["config", "user.name", "Tester"]);
        fs::write(r.join("base.txt"), "base\n").unwrap();
        git(r, &["add", "base.txt"]);
        git(r, &["commit", "-m", "init"]);
        fs::write(r.join("change.txt"), "changed\n").unwrap();
        git(r, &["add", "change.txt"]);
    }

    let mut svc = Service::open(&data).unwrap();
    let opened = svc
        .handle("workspace.open", json!({ "path": ws_root }))
        .unwrap();
    let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
    let repos = svc
        .handle("repository.list", json!({ "workspaceId": ws_id }))
        .unwrap();
    let arr = repos.as_array().unwrap();
    let ra = arr
        .iter()
        .find(|r| r["displayName"].as_str() == Some("repo-a"))
        .unwrap();
    let rb = arr
        .iter()
        .find(|r| r["displayName"].as_str() == Some("repo-b"))
        .unwrap();
    let ra_id = ra["id"].as_str().unwrap().to_string();
    let rb_id = rb["id"].as_str().unwrap().to_string();
    let ra_ident = ra["commonDirectoryIdentity"].as_str().unwrap().to_string();
    let rb_ident = rb["commonDirectoryIdentity"].as_str().unwrap().to_string();
    assert_ne!(ra_ident, rb_ident);

    let profile_id = svc
        .handle(
            "profiles.save",
            json!({ "name": "FilterProf", "config": { "model": "m" } }),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut make_report = |repo_ids: &[&str], trigger: &str| -> String {
        let req_repos: Vec<Value> = repo_ids.iter().map(|id| json!({ "repoId": id })).collect();
        let snaps = svc
            .handle(
                "snapshot.captureBatch",
                json!({ "workspaceId": ws_id, "repositories": req_repos }),
            )
            .unwrap();
        let snap_ids: Vec<String> = snaps
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect();
        let created = svc
            .handle(
                "reviews.create",
                json!({
                    "workspaceId": ws_id,
                    "snapshotIds": snap_ids,
                    "intent": trigger,
                    "profileId": profile_id,
                    "policy": { "exclusions": [] }
                }),
            )
            .unwrap();
        let rev_id = created["reviewId"].as_str().unwrap().to_string();
        let finished = svc
            .handle(
                "reviews.finish",
                json!({
                    "reviewId": rev_id,
                    "expectedVersion": 1,
                    "rawMarkdown": format!("# {trigger}"),
                    "trigger": trigger,
                    "coverage": { "complete": false, "provided": [], "omitted": [] },
                    "metadata": {}
                }),
            )
            .unwrap();
        finished["reportId"].as_str().unwrap().to_string()
    };

    let rep_a_cli = make_report(&[&ra_id], "cli");
    let rep_a_mcp = make_report(&[&ra_id], "mcp");
    let rep_b_cli = make_report(&[&rb_id], "cli");
    let rep_both_desktop = make_report(&[&ra_id, &rb_id], "desktop");

    // 1. trigger 过滤生效且拒绝未知 trigger。
    let only_mcp = svc
        .handle(
            "reports.list",
            json!({ "workspaceId": ws_id, "trigger": "mcp" }),
        )
        .unwrap();
    let mcp_ids: Vec<&str> = only_mcp["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(mcp_ids, vec![rep_a_mcp.as_str()]);

    let bad_trigger = svc
        .handle("reports.list", json!({ "trigger": "bogus" }))
        .unwrap_err();
    assert_eq!(bad_trigger.code, "INVALID_ARGUMENT");

    // 2. commonDirIdentity 严格过滤：只返回纯 repo-a 报告，排除兄弟仓 repo-b 及跨仓合并报告。
    let only_ra = svc
        .handle("reports.list", json!({ "commonDirIdentity": ra_ident }))
        .unwrap();
    let ra_report_ids: Vec<&str> = only_ra["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ra_report_ids.len(), 2);
    assert!(ra_report_ids.contains(&rep_a_cli.as_str()));
    assert!(ra_report_ids.contains(&rep_a_mcp.as_str()));
    assert!(!ra_report_ids.contains(&rep_b_cli.as_str()));
    assert!(!ra_report_ids.contains(&rep_both_desktop.as_str()));

    // 3. reports.get 暴露准确的 repositoryIdentities 列表。
    let got_both = svc
        .handle("reports.get", json!({ "reportId": rep_both_desktop }))
        .unwrap();
    let idents: Vec<&str> = got_both["repositoryIdentities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(idents.len(), 2);
    assert!(idents.contains(&ra_ident.as_str()));
    assert!(idents.contains(&rb_ident.as_str()));
}

#[test]
fn context_collect_lockfiles_respects_frozen_scope_and_diff_blobs() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // 1. Initial committed lockfile + ignored vendored lockfile inside node_modules.
    fs::write(
        f.repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"}}}"#,
    )
    .unwrap();
    fs::create_dir_all(f.repo.join("node_modules/nested")).unwrap();
    fs::write(
        f.repo.join("node_modules/nested/package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{}}"#,
    )
    .unwrap();
    git(
        &f.repo,
        &[
            "add",
            "package-lock.json",
            "node_modules/nested/package-lock.json",
        ],
    );
    git(&f.repo, &["commit", "-m", "chore: add lockfile"]);

    // 2. Stage an updated lockfile, then mutate working tree WITHOUT staging to verify frozen boundary.
    let staged_lock = r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#;
    fs::write(f.repo.join("package-lock.json"), staged_lock).unwrap();
    git(&f.repo, &["add", "package-lock.json"]);
    fs::write(
        f.repo.join("package-lock.json"),
        "UNSTAGED_MUTATION_MUST_NOT_BE_READ",
    )
    .unwrap();

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({"workspaceId": f.ws, "repositories": [{"repoId": f.rid}]}),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "dep audit",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid}),
    );
    let lockfiles = collected["lockfiles"].as_array().unwrap();
    assert_eq!(lockfiles.len(), 1, "node_modules lockfile must be excluded");
    assert_eq!(lockfiles[0]["path"], "package-lock.json");
    assert_eq!(lockfiles[0]["content"], staged_lock);
    assert_eq!(lockfiles[0]["touchedInDiff"], true);
    assert_eq!(
        lockfiles[0]["previousContent"],
        r#"{"lockfileVersion":3,"packages":{"":{"name":"demo"}}}"#
    );
}

#[test]
fn context_collect_lockfiles_prioritizes_diff_touched_and_batch_reads_tree_blobs() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // 1. Seed 35 shallow lockfiles (> MAX_LOCKFILES_PER_REPO = 32) plus 1 deeply nested lockfile.
    for i in 0..35 {
        let dir = format!("p{i:02}");
        fs::create_dir_all(f.repo.join(&dir)).unwrap();
        fs::write(
            f.repo.join(format!("{dir}/package-lock.json")),
            format!(r#"{{"lockfileVersion":3,"packages":{{"":{{"name":"{dir}"}}}}}}"#),
        )
        .unwrap();
    }
    let deep_rel = "packages/deep/nested/service/package-lock.json";
    fs::create_dir_all(f.repo.join("packages/deep/nested/service")).unwrap();
    let deep_v1 = r#"{"lockfileVersion":3,"packages":{"":{"name":"deep"}}}"#;
    fs::write(f.repo.join(deep_rel), deep_v1).unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "chore: seed monorepo lockfiles"]);

    // 2. Modify and stage ONLY the deep lockfile so it must beat the 35 shallow untouched ones.
    let deep_v2 = r#"{"lockfileVersion":3,"packages":{"":{"name":"deep"},"node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"}}}"#;
    fs::write(f.repo.join(deep_rel), deep_v2).unwrap();
    git(&f.repo, &["add", deep_rel]);

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({"workspaceId": f.ws, "repositories": [{"repoId": f.rid}]}),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "monorepo dep audit",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid}),
    );
    assert_eq!(collected["truncated"], true);
    assert_eq!(collected["pathsTruncated"], false);
    assert_eq!(collected["lockfileCapTruncated"], true);
    let lockfiles = collected["lockfiles"].as_array().unwrap();
    assert_eq!(lockfiles.len(), 32);
    assert_eq!(lockfiles[0]["path"], deep_rel);
    assert_eq!(lockfiles[0]["touchedInDiff"], true);
    assert_eq!(lockfiles[0]["content"], deep_v2);
    assert_eq!(lockfiles[0]["previousContent"], deep_v1);
    // Remaining 31 untouched lockfiles are batch-read from Git tree via `read_blobs_batch`.
    assert!(lockfiles[1..].iter().all(|lf| lf["touchedInDiff"] == false
        && lf["content"].as_str().unwrap().contains("lockfileVersion")));
}

#[test]
fn context_collect_lockfiles_respects_deleted_and_post_capture_removed_working_files() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // 1. Commit an existing lockfile that will be deleted in the working-tree snapshot.
    fs::create_dir_all(f.repo.join("deleted_pkg")).unwrap();
    fs::write(
        f.repo.join("deleted_pkg/requirements.txt"),
        "flask==2.0.0\n",
    )
    .unwrap();
    git(&f.repo, &["add", "deleted_pkg/requirements.txt"]);
    git(
        &f.repo,
        &["commit", "-m", "chore: add initial requirements"],
    );

    // 2. Working tree deletes `deleted_pkg/requirements.txt` and adds `added_pkg/requirements.txt`.
    fs::remove_file(f.repo.join("deleted_pkg/requirements.txt")).unwrap();
    fs::create_dir_all(f.repo.join("added_pkg")).unwrap();
    fs::write(
        f.repo.join("added_pkg/requirements.txt"),
        "requests==2.31.0\n",
    )
    .unwrap();

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{"repoId": f.rid, "targetKind": "working-tree"}],
        }),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();

    // 3. Mutate disk AFTER snapshot capture:
    //    - Recreate the deleted lockfile (must NOT be read back from live disk).
    //    - Delete the newly added lockfile (must STILL be collected from frozen snapshot after_blob).
    fs::write(
        f.repo.join("deleted_pkg/requirements.txt"),
        "post-capture-ghost==9.9.9\n",
    )
    .unwrap();
    fs::remove_file(f.repo.join("added_pkg/requirements.txt")).unwrap();

    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "working-tree frozen dep audit",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid, "source": "working"}),
    );
    let lockfiles = collected["lockfiles"].as_array().unwrap();
    assert_eq!(
        lockfiles.len(),
        1,
        "deleted lockfile must be omitted and added frozen lockfile must be preserved: {lockfiles:?}"
    );
    assert_eq!(lockfiles[0]["path"], "added_pkg/requirements.txt");
    assert_eq!(lockfiles[0]["content"], "requests==2.31.0\n");
    assert_eq!(lockfiles[0]["touchedInDiff"], true);
    assert_eq!(lockfiles[0]["previousContent"], "");
    assert!(lockfiles[0]["previousUnavailable"].is_null());
}

#[test]
fn context_collect_lockfiles_reports_previous_unavailable_for_binary_baseline() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // Commit a binary (NUL-byte) requirements.txt and an untouched clean lockfile.
    fs::create_dir_all(f.repo.join("bin_base")).unwrap();
    fs::write(
        f.repo.join("bin_base/requirements.txt"),
        b"flask==1.0.0\x00binary-marker\n",
    )
    .unwrap();
    fs::create_dir_all(f.repo.join("untouched")).unwrap();
    fs::write(f.repo.join("untouched/requirements.txt"), "click==8.1.7\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(
        &f.repo,
        &["commit", "-m", "chore: seed binary baseline lockfile"],
    );

    // Overwrite `bin_base/requirements.txt` with valid UTF-8 text and stage it.
    fs::write(
        f.repo.join("bin_base/requirements.txt"),
        "requests==2.32.3\n",
    )
    .unwrap();
    git(&f.repo, &["add", "bin_base/requirements.txt"]);

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{"repoId": f.rid, "targetKind": "staged"}],
        }),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "binary baseline diff audit",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid}),
    );
    let lockfiles = collected["lockfiles"].as_array().unwrap();
    let touched = lockfiles
        .iter()
        .find(|lf| lf["path"] == "bin_base/requirements.txt")
        .expect("touched lockfile collected");
    assert_eq!(touched["touchedInDiff"], true);
    assert!(touched["previousContent"].is_null());
    assert!(
        matches!(
            touched["previousUnavailable"].as_str(),
            Some("binary" | "omitted")
        ),
        "must explicitly report previousUnavailable instead of silent None: {touched:?}"
    );

    let untouched = lockfiles
        .iter()
        .find(|lf| lf["path"] == "untouched/requirements.txt")
        .expect("untouched lockfile collected");
    assert_eq!(untouched["touchedInDiff"], false);
    assert!(untouched["previousContent"].is_null());
    assert!(untouched["previousUnavailable"].is_null());
}

#[test]
fn context_collect_lockfiles_classifies_gitlink_and_isolates_corrupt_tree_blob() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    fs::create_dir_all(f.repo.join("good")).unwrap();
    fs::write(f.repo.join("good/requirements.txt"), "requests==2.32.3\n").unwrap();
    fs::create_dir_all(f.repo.join("bad")).unwrap();
    // Make `bad/requirements.txt` large enough that a truncated loose object still exposes a valid
    // Git object header to `cat-file --batch-check` while failing mid-stream in `cat-file --batch`.
    let mut bad_content = String::new();
    for i in 0..400 {
        bad_content.push_str(&format!("flask-pkg-{i:04}==3.0.{i}\n"));
    }
    fs::write(f.repo.join("bad/requirements.txt"), &bad_content).unwrap();
    git(
        &f.repo,
        &["add", "good/requirements.txt", "bad/requirements.txt"],
    );

    // Add a gitlink (submodule, mode 160000) whose path ends with a lockfile name.
    let head_oid = git(&f.repo, &["rev-parse", "HEAD"]);
    let head_oid = head_oid.trim();
    git(
        &f.repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head_oid},submod/Cargo.lock"),
        ],
    );
    #[cfg(unix)]
    {
        fs::create_dir_all(f.repo.join("sym")).unwrap();
        std::os::unix::fs::symlink(
            "../good/requirements.txt",
            f.repo.join("sym/requirements.txt"),
        )
        .unwrap();
        git(&f.repo, &["add", "sym/requirements.txt"]);
    }
    git(&f.repo, &["commit", "-m", "chore: seed tree entries"]);

    // Stage an unrelated change so staged snapshot reads untouched lockfiles from the frozen tree.
    fs::write(f.repo.join("note.txt"), "hello\n").unwrap();
    git(&f.repo, &["add", "note.txt"]);

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{"repoId": f.rid, "targetKind": "staged"}],
        }),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();

    // Truncate ONLY the loose Git blob for `bad/requirements.txt` after snapshot capture so
    // `cat-file --batch-check` reads its header while `cat-file --batch` fails on that object.
    let bad_oid = git(&f.repo, &["rev-parse", "HEAD:bad/requirements.txt"]);
    let bad_oid = bad_oid.trim();
    let bad_obj_path = f
        .repo
        .join(".git/objects")
        .join(&bad_oid[..2])
        .join(&bad_oid[2..]);
    let orig_obj = fs::read(&bad_obj_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(mut perms) = fs::metadata(&bad_obj_path).map(|m| m.permissions()) {
            perms.set_mode(0o600);
            let _ = fs::set_permissions(&bad_obj_path, perms);
        }
    }
    #[cfg(not(unix))]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        if let Ok(mut perms) = fs::metadata(&bad_obj_path).map(|m| m.permissions()) {
            perms.set_readonly(false);
            let _ = fs::set_permissions(&bad_obj_path, perms);
        }
    }
    fs::write(&bad_obj_path, &orig_obj[..orig_obj.len() / 2]).unwrap();

    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "gitlink and corrupt blob isolation",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid}),
    );
    let lockfiles = collected["lockfiles"].as_array().unwrap();
    let skipped = collected["skipped"].as_array().unwrap();

    // Healthy blob must still be read cleanly despite sibling corrupt object in the same batch.
    assert!(
        lockfiles.iter().any(
            |lf| lf["path"] == "good/requirements.txt" && lf["content"] == "requests==2.32.3\n"
        ),
        "healthy lockfile must survive corrupt sibling in read_blobs_batch: lockfiles={lockfiles:?}, skipped={skipped:?}"
    );
    // Corrupt sibling isolated as `read_failed`.
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "bad/requirements.txt" && s["reason"] == "read_failed"),
        "corrupt blob must be isolated as read_failed: {skipped:?}"
    );
    // Gitlink must be classified as `not_regular` rather than `missing`.
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "submod/Cargo.lock" && s["reason"] == "not_regular"),
        "gitlink entry must be reported as not_regular, not missing: {skipped:?}"
    );
    #[cfg(unix)]
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "sym/requirements.txt" && s["reason"] == "symlink"),
        "tree symlink must be reported as symlink: {skipped:?}"
    );
}

#[test]
fn context_collect_lockfiles_surfaces_diff_entries_without_after_blob() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // Stage a gitlink (mode 160000, `after_kind == "gitlink"`, `after_blob == None`) WITHOUT
    // creating any file on disk, so `context_paths(..., "working")` will not list it.
    let head_oid = git(&f.repo, &["rev-parse", "HEAD"]);
    let head_oid = head_oid.trim();
    git(
        &f.repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head_oid},diff_submod/Cargo.lock"),
        ],
    );
    fs::create_dir_all(f.repo.join("ok")).unwrap();
    fs::write(f.repo.join("ok/requirements.txt"), "requests==2.32.3\n").unwrap();
    git(&f.repo, &["add", "ok/requirements.txt"]);

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{"repoId": f.rid, "targetKind": "staged"}],
        }),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "diff lockfile without after_blob",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    // Query with `source: "working"` where `diff_submod/Cargo.lock` does not exist on disk:
    // it must still be unioned from `snapshot_diff_blobs` and surfaced in `skipped` as `not_regular`.
    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid, "source": "working"}),
    );
    assert_eq!(collected["pathsTruncated"], false);
    assert_eq!(collected["lockfileCapTruncated"], false);
    let skipped = collected["skipped"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "diff_submod/Cargo.lock" && s["reason"] == "not_regular"),
        "diff gitlink without after_blob must be reported in skipped, not silently dropped: {skipped:?}"
    );
}

#[test]
#[cfg(unix)]
fn context_collect_lockfiles_working_mode_classifies_parent_dir_symlink() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    fs::create_dir_all(f.repo.join("linked_dir")).unwrap();
    fs::write(
        f.repo.join("linked_dir/requirements.txt"),
        "requests==2.32.3\n",
    )
    .unwrap();
    fs::create_dir_all(f.repo.join("real_dir")).unwrap();
    fs::write(f.repo.join("real_dir/requirements.txt"), "flask==3.0.3\n").unwrap();
    git(
        &f.repo,
        &[
            "add",
            "linked_dir/requirements.txt",
            "real_dir/requirements.txt",
        ],
    );
    git(&f.repo, &["commit", "-m", "chore: seed requirements"]);

    // Replace `linked_dir` with a symlink pointing outside the repo, and verify
    // working-mode collection classifies `linked_dir/requirements.txt` as `symlink`
    // rather than `read_failed` while still reading `real_dir/requirements.txt`.
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("requirements.txt"), "secret==1.0.0\n").unwrap();
    fs::remove_dir_all(f.repo.join("linked_dir")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.repo.join("linked_dir")).unwrap();

    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "mode": "codebase",
            "targets": [{"repoId": f.rid, "source": "working"}],
            "intent": "parent dir symlink classification",
            "profileId": profile,
            "policy": {"exclusions": []},
        }),
    );
    let review_id = review["reviewId"].as_str().unwrap();

    let collected = f.call(
        "context.collectLockfiles",
        json!({"reviewId": review_id, "repoId": f.rid, "source": "working"}),
    );
    let lockfiles = collected["lockfiles"].as_array().unwrap();
    let skipped = collected["skipped"].as_array().unwrap();

    assert!(
        lockfiles
            .iter()
            .any(|lf| lf["path"] == "real_dir/requirements.txt"),
        "normal lockfile should still be collected: {lockfiles:?}"
    );
    assert!(
        !lockfiles
            .iter()
            .any(|lf| lf["path"] == "linked_dir/requirements.txt"),
        "symlink parent dir lockfile must not be read: {lockfiles:?}"
    );
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "linked_dir/requirements.txt" && s["reason"] == "symlink"),
        "intermediate parent dir symlink must be classified as symlink: {skipped:?}"
    );
}

#[test]
fn working_tree_only_paths_supports_directory_prefixes_and_reports_filter_by_workspace_subpath() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // 1. 验证 working-tree 快照的 onlyPaths 支持目录前缀匹配且遵守路径组件边界。
    fs::create_dir_all(f.repo.join("src/nested")).unwrap();
    fs::create_dir_all(f.repo.join("src-other")).unwrap();
    fs::create_dir_all(f.repo.join("docs")).unwrap();
    fs::write(f.repo.join("src/a.rs"), "pub fn a() {}\n").unwrap();
    fs::write(f.repo.join("src/nested/b.rs"), "pub fn b() {}\n").unwrap();
    fs::write(f.repo.join("src-other/c.rs"), "pub fn c() {}\n").unwrap();
    fs::write(f.repo.join("docs/readme.md"), "# docs\n").unwrap();

    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "working-tree",
                "includeUntracked": true,
                "onlyPaths": ["src"],
            }],
        }),
    );
    let files: Vec<String> = snaps[0]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["displayPath"].as_str().unwrap().to_string())
        .collect();
    assert!(files.contains(&"src/a.rs".to_string()), "files: {files:?}");
    assert!(
        files.contains(&"src/nested/b.rs".to_string()),
        "files: {files:?}"
    );
    assert!(
        !files.contains(&"src-other/c.rs".to_string()),
        "prefix match must respect component boundary: {files:?}"
    );
    assert!(
        !files.contains(&"docs/readme.md".to_string()),
        "unrelated directory must be excluded: {files:?}"
    );

    // 2. 验证混合工作空间中 reports.list(workspaceSubpath) 与 reports.get(workspaceScopePaths) 严格隔离兄弟仓与全空间报告。
    let mixed = tempfile::tempdir().unwrap();
    let ws_root = mixed.path().join("workspace");
    let secret_repo = ws_root.join("secret-repo");
    let docs_dir = ws_root.join("docs");
    let other_docs = ws_root.join("other-docs");
    fs::create_dir_all(&secret_repo).unwrap();
    fs::create_dir_all(&docs_dir).unwrap();
    fs::create_dir_all(&other_docs).unwrap();
    git(&secret_repo, &["init", "-b", "main"]);
    git(&secret_repo, &["config", "user.name", "T"]);
    git(&secret_repo, &["config", "user.email", "t@e.com"]);
    fs::write(secret_repo.join("secret.rs"), "pub fn secret() {}\n").unwrap();
    git(&secret_repo, &["add", "secret.rs"]);
    git(&secret_repo, &["commit", "-m", "init"]);
    fs::write(
        secret_repo.join("secret.rs"),
        "pub fn secret() { /* mod */ }\n",
    )
    .unwrap();
    fs::write(docs_dir.join("guide.md"), "# Guide\n").unwrap();
    fs::write(other_docs.join("private.md"), "# Private\n").unwrap();

    let opened = f.call(
        "workspace.open",
        json!({ "path": ws_root.to_string_lossy() }),
    );
    let mixed_ws = opened["workspaceId"].as_str().unwrap().to_string();
    let repos = f.call("repository.list", json!({ "workspaceId": mixed_ws }));
    let secret_rid = repos[0]["id"].as_str().unwrap().to_string();

    // 2a. secret-repo 快照报告
    let secret_snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": mixed_ws,
            "repositories": [{
                "repoId": secret_rid,
                "targetKind": "working-tree",
                "includeUntracked": true,
            }],
        }),
    );
    let secret_snap_id = secret_snaps[0]["id"].as_str().unwrap().to_string();
    let secret_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": mixed_ws,
            "snapshotIds": [secret_snap_id],
            "intent": "secret repo review",
            "profileId": profile,
            "policy": { "exclusions": [] },
        }),
    );
    let secret_rev_id = secret_rev["reviewId"].as_str().unwrap().to_string();
    let secret_done = f.call(
        "reviews.finish",
        json!({
            "reviewId": secret_rev_id,
            "expectedVersion": 1,
            "rawMarkdown": "# Secret report\n",
            "coverage": { "complete": false, "provided": [], "omitted": [], "limitations": [] },
            "metadata": { "summary": "secret" },
        }),
    );
    let secret_rep_id = secret_done["reportId"].as_str().unwrap().to_string();
    let secret_rep = f.call("reports.get", json!({ "reportId": secret_rep_id }));
    assert_eq!(secret_rep["workspaceScopePaths"], json!(["secret-repo"]));

    // 2b. docs 子目录 codebase 报告
    let docs_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": mixed_ws,
            "mode": "codebase",
            "targets": [{ "repoId": mixed_ws, "targetKind": "workspace", "source": "working", "paths": ["docs"] }],
            "intent": "docs review",
            "profileId": profile,
            "policy": { "exclusions": [] },
        }),
    );
    let docs_rev_id = docs_rev["reviewId"].as_str().unwrap().to_string();
    let docs_done = f.call(
        "reviews.finish",
        json!({
            "reviewId": docs_rev_id,
            "expectedVersion": 1,
            "rawMarkdown": "# Docs report\n",
            "coverage": { "complete": false, "provided": [], "omitted": [], "limitations": [] },
            "metadata": { "summary": "docs" },
        }),
    );
    let docs_rep_id = docs_done["reportId"].as_str().unwrap().to_string();
    let docs_rep = f.call("reports.get", json!({ "reportId": docs_rep_id }));
    assert_eq!(docs_rep["workspaceScopePaths"], json!(["docs"]));

    // 2c. 全工作空间 codebase 报告（paths: []） -> workspaceScopePaths 应为 null
    let whole_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": mixed_ws,
            "mode": "codebase",
            "targets": [{ "repoId": mixed_ws, "targetKind": "workspace", "source": "working", "paths": [] }],
            "intent": "whole workspace review",
            "profileId": profile,
            "policy": { "exclusions": [] },
        }),
    );
    let whole_rev_id = whole_rev["reviewId"].as_str().unwrap().to_string();
    let whole_done = f.call(
        "reviews.finish",
        json!({
            "reviewId": whole_rev_id,
            "expectedVersion": 1,
            "rawMarkdown": "# Whole report\n",
            "coverage": { "complete": false, "provided": [], "omitted": [], "limitations": [] },
            "metadata": { "summary": "whole" },
        }),
    );
    let whole_rep_id = whole_done["reportId"].as_str().unwrap().to_string();
    let whole_rep = f.call("reports.get", json!({ "reportId": whole_rep_id }));
    assert!(whole_rep["workspaceScopePaths"].is_null());

    // 2d. reports.list(workspaceSubpath = "docs") 只返回 docs 报告
    let docs_listed = f.call(
        "reports.list",
        json!({
            "workspaceId": mixed_ws,
            "workspaceSubpath": "docs",
            "limit": 20,
        }),
    );
    let listed_ids: Vec<&str> = docs_listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(listed_ids, vec![docs_rep_id.as_str()]);
}

#[test]
fn context_git_history_tools_enforce_exclusions_ancestry_and_workspace_boundaries() {
    let mut f = Fixture::new(true);
    let profile = f.profile();

    // Commit 1 already created file.txt ("v1\n"); capture c1 OID.
    let c1 = git(&f.repo, &["rev-parse", "HEAD"]);

    // Commit 2 modifies file.txt, adds auth.rs and secret .env
    fs::write(f.repo.join("file.txt"), "v1\nline2\nline3\n").unwrap();
    fs::write(f.repo.join("auth.rs"), "fn verify() -> bool { true }\n").unwrap();
    fs::write(f.repo.join(".env"), "API_KEY=super-secret-value\n").unwrap();
    git(&f.repo, &["add", "file.txt", "auth.rs", ".env"]);
    git(&f.repo, &["commit", "-m", "feat: add auth verification"]);
    let c2 = git(&f.repo, &["rev-parse", "HEAD"]);

    // Commit 3 happens AFTER c2 (used to verify Commit-mode ancestry isolation)
    fs::write(f.repo.join("future.txt"), "future commit\n").unwrap();
    git(&f.repo, &["add", "future.txt"]);
    git(&f.repo, &["commit", "-m", "chore: future change"]);
    let c3 = git(&f.repo, &["rev-parse", "HEAD"]);

    // Stage a brand-new file (exists in staged snapshot, NOT at HEAD c3)
    fs::write(f.repo.join("brand_new.rs"), "pub fn newly_added() {}\n").unwrap();
    git(&f.repo, &["add", "brand_new.rs"]);

    // 1) Staged review with .env* exclusion
    let snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{ "repoId": f.rid, "exclusions": [".env*"] }],
        }),
    );
    let snap_id = snaps[0]["id"].as_str().unwrap().to_string();
    let new_file_key = snaps[0]["files"][0]["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap_id],
            "intent": "staged review",
            "profileId": profile,
            "policy": { "exclusions": [".env*"] },
        }),
    );
    let rev_id = rev["reviewId"].as_str().unwrap().to_string();

    // context.gitLog filters excluded .env from files list and records excludedFilesCount
    let log_all = f.call(
        "context.gitLog",
        json!({ "reviewId": rev_id, "repoId": f.rid, "limit": 10 }),
    );
    assert_eq!(log_all["commitOid"], c3);
    let commits = log_all["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 3);
    let c2_entry = commits.iter().find(|c| c["oid"] == c2).unwrap();
    let c2_files: Vec<&str> = c2_entry["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(c2_files.contains(&"auth.rs"));
    assert!(!c2_files.contains(&".env"));
    assert_eq!(c2_entry["excludedFilesCount"], 1);

    // context.gitLog truncated by limit must not bleed overflow commit files into the last kept commit
    let log_trunc = f.call(
        "context.gitLog",
        json!({ "reviewId": rev_id, "repoId": f.rid, "limit": 1 }),
    );
    assert_eq!(log_trunc["truncated"], true);
    let trunc_commits = log_trunc["commits"].as_array().unwrap();
    assert_eq!(trunc_commits.len(), 1);
    assert_eq!(trunc_commits[0]["oid"], c3);
    assert_eq!(trunc_commits[0]["files"], json!(["future.txt"]));
    assert_eq!(trunc_commits[0]["excludedFilesCount"], 0);

    // context.gitLog with literal grep filter
    let log_grep = f.call(
        "context.gitLog",
        json!({ "reviewId": rev_id, "repoId": f.rid, "grep": "auth verification" }),
    );
    assert_eq!(log_grep["commits"].as_array().unwrap().len(), 1);
    assert_eq!(log_grep["commits"][0]["oid"], c2);

    // context.gitLog rejects excluded prefix
    let log_excl_err = f
        .service
        .handle(
            "context.gitLog",
            json!({ "reviewId": rev_id, "repoId": f.rid, "prefix": ".env" }),
        )
        .unwrap_err();
    assert_eq!(log_excl_err.code, "EXCLUDED_CONTENT");

    // context.gitShow accepts short OID, strips excluded .env from files AND patch
    let show_c2 = f.call(
        "context.gitShow",
        json!({ "reviewId": rev_id, "repoId": f.rid, "commitOid": &c2[..8] }),
    );
    assert_eq!(show_c2["oid"], c2);
    assert_eq!(show_c2["excludedFilesCount"], 1);
    let patch_text = show_c2["patch"].as_str().unwrap();
    assert!(patch_text.contains("fn verify()"));
    assert!(!patch_text.contains("super-secret-value"));
    assert!(!patch_text.contains(".env"));

    // context.gitBlame on newly staged file returns existsAtCommit: false gracefully
    let blame_new = f.call(
        "context.gitBlame",
        json!({ "reviewId": rev_id, "repoId": f.rid, "pathKey": new_file_key }),
    );
    assert_eq!(blame_new["existsAtCommit"], false);
    assert_eq!(blame_new["lines"].as_array().unwrap().len(), 0);

    // context.gitBlame on committed file.txt returns per-line commit attribution
    let listed = f.call(
        "context.list",
        json!({ "reviewId": rev_id, "repoId": f.rid, "source": "index" }),
    );
    let file_txt_key = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["path"] == "file.txt")
        .unwrap()["pathKey"]
        .as_str()
        .unwrap()
        .to_string();
    let blame_txt = f.call(
        "context.gitBlame",
        json!({
            "reviewId": rev_id,
            "repoId": f.rid,
            "pathKey": file_txt_key,
            "startLine": 1,
            "endLine": 3,
        }),
    );
    assert_eq!(blame_txt["existsAtCommit"], true);
    let blame_lines = blame_txt["lines"].as_array().unwrap();
    assert_eq!(blame_lines.len(), 3);
    assert_eq!(blame_lines[0]["oid"], c1);
    assert_eq!(blame_lines[1]["oid"], c2);
    assert_eq!(blame_txt["commits"][&c1]["summary"], "initial");
    assert_eq!(
        blame_txt["commits"][&c2]["summary"],
        "feat: add auth verification"
    );

    // 2) Historical commit review anchored at c2: gitLog stops at c2, gitShow blocks future c3!
    let commit_snaps = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{ "repoId": f.rid, "targetKind": "commit", "commitOid": c2, "exclusions": [".env*"] }],
        }),
    );
    let commit_snap_id = commit_snaps[0]["id"].as_str().unwrap().to_string();
    let commit_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [commit_snap_id],
            "intent": "historical commit review",
            "profileId": profile,
            "policy": { "exclusions": [".env*"] },
        }),
    );
    let commit_rev_id = commit_rev["reviewId"].as_str().unwrap().to_string();

    let hist_log = f.call(
        "context.gitLog",
        json!({ "reviewId": commit_rev_id, "repoId": f.rid, "limit": 10 }),
    );
    assert_eq!(hist_log["commitOid"], c2);
    let hist_oids: Vec<&str> = hist_log["commits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["oid"].as_str())
        .collect();
    assert_eq!(hist_oids, vec![c2.as_str(), c1.as_str()]);

    let future_err = f
        .service
        .handle(
            "context.gitShow",
            json!({ "reviewId": commit_rev_id, "repoId": f.rid, "commitOid": c3 }),
        )
        .unwrap_err();
    assert_eq!(future_err.code, "FORBIDDEN_PATH");
    assert_eq!(
        future_err.i18n_key.as_deref(),
        Some("reviews.commitOutOfScope")
    );

    // context.gitShow rejects malformed commit hash with dedicated invalidCommitOid error
    let bad_oid_err = f
        .service
        .handle(
            "context.gitShow",
            json!({ "reviewId": rev_id, "repoId": f.rid, "commitOid": "abc" }),
        )
        .unwrap_err();
    assert_eq!(bad_oid_err.code, "INVALID_ARGUMENT");
    assert_eq!(
        bad_oid_err.i18n_key.as_deref(),
        Some("reviews.invalidCommitOid")
    );

    // Scoped codebase review (paths: ["auth.rs"]) must not count out-of-scope .env in excludedFilesCount
    let scoped_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "mode": "codebase",
            "targets": [{ "repoId": f.rid, "targetKind": "repository", "source": "head", "paths": ["auth.rs"] }],
            "intent": "scoped codebase review",
            "profileId": profile,
            "policy": { "exclusions": [".env*"] },
        }),
    );
    let scoped_rev_id = scoped_rev["reviewId"].as_str().unwrap().to_string();
    let scoped_log = f.call(
        "context.gitLog",
        json!({ "reviewId": scoped_rev_id, "repoId": f.rid, "limit": 10 }),
    );
    let scoped_commits = scoped_log["commits"].as_array().unwrap();
    assert_eq!(scoped_commits.len(), 1);
    assert_eq!(scoped_commits[0]["oid"], c2);
    assert_eq!(scoped_commits[0]["files"], json!(["auth.rs"]));
    assert_eq!(scoped_commits[0]["excludedFilesCount"], 0);

    // Cross-scope rename in context.gitShow must project onto the authorized scope without leaking out-of-scope paths/diffs
    git(&f.repo, &["reset", "HEAD", "--", "brand_new.rs"]);
    let _ = fs::remove_file(f.repo.join("brand_new.rs"));
    fs::create_dir_all(f.repo.join("in_scope")).unwrap();
    fs::create_dir_all(f.repo.join("out_scope")).unwrap();
    fs::write(
        f.repo.join("in_scope/token.rs"),
        "pub fn verify_token() -> bool {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n    a + b + c == 6\n}\n",
    )
    .unwrap();
    fs::write(
        f.repo.join("out_scope/secret_outside.rs"),
        "pub fn outside_fn() -> bool {\n    let x = 10;\n    let y = 20;\n    let z = 30;\n    x + y + z == 60\n}\n",
    )
    .unwrap();
    git(
        &f.repo,
        &["add", "in_scope/token.rs", "out_scope/secret_outside.rs"],
    );
    git(
        &f.repo,
        &["commit", "-m", "chore: seed scoped rename fixtures"],
    );

    fs::remove_file(f.repo.join("in_scope/token.rs")).unwrap();
    fs::write(
        f.repo.join("out_scope/moved_token.rs"),
        "pub fn verify_token() -> bool {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n    let out_of_scope_edit = 99;\n    a + b + c + out_of_scope_edit > 0\n}\n",
    )
    .unwrap();
    fs::remove_file(f.repo.join("out_scope/secret_outside.rs")).unwrap();
    fs::write(
        f.repo.join("in_scope/imported.rs"),
        "pub fn outside_fn() -> bool {\n    let x = 10;\n    let y = 20;\n    let z = 30;\n    let moved_into_scope = 1;\n    x + y + z + moved_into_scope > 0\n}\n",
    )
    .unwrap();
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "-m", "refactor: cross-scope renames"]);
    let c_rename = git(&f.repo, &["rev-parse", "HEAD"]);

    let rename_scope_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "mode": "codebase",
            "targets": [{ "repoId": f.rid, "targetKind": "repository", "source": "head", "paths": ["in_scope"] }],
            "intent": "scoped rename boundary check",
            "profileId": profile,
            "policy": { "exclusions": [".env*"] },
        }),
    );
    let rename_scope_rev_id = rename_scope_rev["reviewId"].as_str().unwrap().to_string();
    let show_rename = f.call(
        "context.gitShow",
        json!({ "reviewId": rename_scope_rev_id, "repoId": f.rid, "commitOid": c_rename }),
    );
    let rename_files = show_rename["files"].as_array().unwrap();
    assert_eq!(rename_files.len(), 2);
    let deleted_entry = rename_files
        .iter()
        .find(|item| item["path"] == "in_scope/token.rs")
        .expect("deleted in-scope file should be listed");
    assert_eq!(deleted_entry["change"], "deleted");
    assert!(deleted_entry.get("oldPath").is_none());
    let added_entry = rename_files
        .iter()
        .find(|item| item["path"] == "in_scope/imported.rs")
        .expect("added in-scope file should be listed");
    assert_eq!(added_entry["change"], "added");
    assert!(added_entry.get("oldPath").is_none());
    let rename_patch = show_rename["patch"].as_str().unwrap();
    assert!(rename_patch.contains("in_scope/token.rs"));
    assert!(rename_patch.contains("in_scope/imported.rs"));
    assert!(rename_patch.contains("moved_into_scope"));
    assert!(!rename_patch.contains("out_scope"));
    assert!(!rename_patch.contains("moved_token.rs"));
    assert!(!rename_patch.contains("secret_outside.rs"));
    assert!(!rename_patch.contains("out_of_scope_edit"));

    // Out-of-scope commit touching .env must report it as out-of-scope rather than leaking excludedFilesCount
    let show_out_c2 = f.call(
        "context.gitShow",
        json!({ "reviewId": rename_scope_rev_id, "repoId": f.rid, "commitOid": c2 }),
    );
    assert_eq!(show_out_c2["files"].as_array().unwrap().len(), 0);
    assert_eq!(show_out_c2["excludedFilesCount"], 0);
    assert!(show_out_c2["outOfScopeFilesCount"].as_u64().unwrap() >= 2);

    // 3) Plain non-Git workspace directory rejects Git history queries cleanly
    let plain_dir = f.workspace.parent().unwrap().join("plain-folder");
    fs::create_dir_all(&plain_dir).unwrap();
    fs::write(plain_dir.join("notes.md"), "# notes\n").unwrap();
    let plain_ws = f.call("workspace.open", json!({ "path": plain_dir }))["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let plain_rev = f.call(
        "reviews.create",
        json!({
            "workspaceId": plain_ws,
            "mode": "codebase",
            "targets": [{ "repoId": plain_ws, "targetKind": "workspace", "source": "working", "paths": [] }],
            "intent": "plain folder review",
            "profileId": profile,
            "policy": { "exclusions": [] },
        }),
    );
    let plain_rev_id = plain_rev["reviewId"].as_str().unwrap().to_string();
    let plain_err = f
        .service
        .handle(
            "context.gitLog",
            json!({ "reviewId": plain_rev_id, "repoId": plain_ws }),
        )
        .unwrap_err();
    assert_eq!(plain_err.code, "UNSUPPORTED_CAPABILITY");
    assert_eq!(
        plain_err.i18n_key.as_deref(),
        Some("reviews.workspaceNoGitHistory")
    );
}

#[test]
fn reset_hard_aborts_on_untracked_ignored_and_dir_file_conflicts_preserving_local_data() {
    let mut f = Fixture::new(true);

    // 1. 同名未跟踪文件冲突：父提交含 original.txt，HEAD 删除它，磁盘新建未跟踪 original.txt。
    fs::write(f.repo.join("original.txt"), "v1\n").unwrap();
    git(&f.repo, &["add", "original.txt"]);
    git(&f.repo, &["commit", "-m", "add original"]);
    let parent_oid = git(&f.repo, &["rev-parse", "HEAD"]);

    git(&f.repo, &["rm", "original.txt"]);
    git(&f.repo, &["commit", "-m", "delete original"]);
    let head_oid = git(&f.repo, &["rev-parse", "HEAD"]);

    fs::write(f.repo.join("original.txt"), "local-only\n").unwrap();

    let plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(plan["untrackedConflicts"], json!(["original.txt"]));

    // 带 planId 与不带 planId 调用都必须中止并保留本地文件内容。
    let aborted = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
            "planId": plan["planId"],
        }),
    );
    assert_eq!(aborted["state"], "failed", "{aborted}");
    assert_eq!(aborted["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head_oid);
    assert_eq!(
        fs::read_to_string(f.repo.join("original.txt")).unwrap(),
        "local-only\n"
    );

    let aborted_legacy = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
        }),
    );
    assert_eq!(aborted_legacy["state"], "failed", "{aborted_legacy}");
    assert_eq!(aborted_legacy["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("original.txt")).unwrap(),
        "local-only\n"
    );

    // 2. 被 .gitignore 忽略的同名文件冲突：同样必须中止并保留本地内容。
    fs::write(f.repo.join(".gitignore"), "original.txt\n").unwrap();
    git(&f.repo, &["add", ".gitignore"]);
    git(&f.repo, &["commit", "-m", "ignore original"]);
    // 再删一次 tracked_ignored.txt 以确保父提交有它且 HEAD 无它，同时受 .gitignore 忽略。
    fs::write(f.repo.join("ignored.local"), "committed-v1\n").unwrap();
    git(&f.repo, &["add", "-f", "ignored.local"]);
    git(&f.repo, &["commit", "-m", "add ignored.local"]);
    fs::write(f.repo.join(".gitignore"), "original.txt\nignored.local\n").unwrap();
    git(&f.repo, &["rm", "ignored.local"]);
    git(&f.repo, &["add", ".gitignore"]);
    git(
        &f.repo,
        &["commit", "-m", "remove and ignore ignored.local"],
    );
    let ign_head = git(&f.repo, &["rev-parse", "HEAD"]);
    fs::write(f.repo.join("ignored.local"), "local-ignored-secret\n").unwrap();

    let ign_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert!(
        ign_plan["untrackedConflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "ignored.local"),
        "{ign_plan}"
    );
    let ign_aborted = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": ign_head,
            "planId": ign_plan["planId"],
        }),
    );
    assert_eq!(ign_aborted["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("ignored.local")).unwrap(),
        "local-ignored-secret\n"
    );
    fs::remove_file(f.repo.join("ignored.local")).unwrap();

    // 3. 目录变文件冲突：目标提交有 sub/keep.txt（需要目录 sub/），磁盘存在未跟踪普通文件 sub。
    fs::create_dir_all(f.repo.join("sub")).unwrap();
    fs::write(f.repo.join("sub/keep.txt"), "keep\n").unwrap();
    git(&f.repo, &["add", "sub/keep.txt"]);
    git(&f.repo, &["commit", "-m", "add sub/keep.txt"]);
    git(&f.repo, &["rm", "-r", "sub"]);
    git(&f.repo, &["commit", "-m", "rm sub"]);
    let dir_vs_file_head = git(&f.repo, &["rev-parse", "HEAD"]);
    fs::write(f.repo.join("sub"), "local-file-blocking-dir\n").unwrap();

    let df_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert!(
        df_plan["untrackedConflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "sub"),
        "{df_plan}"
    );
    let df_aborted = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": dir_vs_file_head,
            "planId": df_plan["planId"],
        }),
    );
    assert_eq!(df_aborted["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("sub")).unwrap(),
        "local-file-blocking-dir\n"
    );
    fs::remove_file(f.repo.join("sub")).unwrap();

    // 4. 文件变目录冲突（含已跟踪目录内夹带未跟踪文件）：目标提交有文件 slot，HEAD 改为目录 slot/tracked.txt，
    //    且磁盘 slot/ 内存在未跟踪文件 slot/local_note.txt。
    fs::write(f.repo.join("slot"), "slot-as-file\n").unwrap();
    git(&f.repo, &["add", "slot"]);
    git(&f.repo, &["commit", "-m", "add slot file"]);
    let slot_parent = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["rm", "slot"]);
    fs::create_dir_all(f.repo.join("slot")).unwrap();
    fs::write(f.repo.join("slot/tracked.txt"), "tracked-child\n").unwrap();
    git(&f.repo, &["add", "slot/tracked.txt"]);
    git(&f.repo, &["commit", "-m", "replace slot file with dir"]);
    let slot_head = git(&f.repo, &["rev-parse", "HEAD"]);
    fs::write(f.repo.join("slot/local_note.txt"), "do-not-delete\n").unwrap();

    let fd_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert!(
        fd_plan["untrackedConflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "slot/local_note.txt"),
        "{fd_plan}"
    );
    let fd_aborted = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": slot_head,
            "planId": fd_plan["planId"],
        }),
    );
    assert_eq!(fd_aborted["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("slot/local_note.txt")).unwrap(),
        "do-not-delete\n"
    );

    // 移走冲突文件后，重新预览应无冲突且 Hard Reset 正常成功。
    fs::remove_file(f.repo.join("slot/local_note.txt")).unwrap();
    let clean_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(clean_plan["untrackedConflicts"], json!([]));
    assert_eq!(clean_plan["targetOid"], slot_parent);
    let ok_op = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": slot_head,
            "planId": clean_plan["planId"],
        }),
    );
    assert_eq!(ok_op["state"], "completed", "{ok_op}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), slot_parent);
    assert_eq!(
        fs::read_to_string(f.repo.join("slot")).unwrap(),
        "slot-as-file\n"
    );
    assert_ne!(parent_oid, slot_parent);
}

#[test]
fn reset_plan_rejects_swapped_file_same_count_reedit_same_oid_branch_switch_and_replay() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("a.txt"), "a1\n").unwrap();
    fs::write(f.repo.join("b.txt"), "b1\n").unwrap();
    git(&f.repo, &["add", "a.txt", "b.txt"]);
    git(&f.repo, &["commit", "-m", "add a and b"]);
    let parent_oid = git(&f.repo, &["rev-parse", "HEAD"]);

    fs::write(f.repo.join("a.txt"), "a2\n").unwrap();
    git(&f.repo, &["add", "a.txt"]);
    git(&f.repo, &["commit", "-m", "update a"]);
    let head_oid = git(&f.repo, &["rev-parse", "HEAD"]);

    // 1. 同数换文件：弹窗看到丢弃 a.txt（1 个），确认前恢复 a.txt 并修改 b.txt（仍为 1 个）。
    fs::write(f.repo.join("a.txt"), "a3\n").unwrap();
    let plan_swap = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(plan_swap["discardPaths"], json!(["a.txt"]));

    git(&f.repo, &["checkout", "--", "a.txt"]);
    fs::write(f.repo.join("b.txt"), "b_modified_later\n").unwrap();
    let swap_res = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
            "planId": plan_swap["planId"],
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(swap_res["state"], "failed", "{swap_res}");
    assert_eq!(swap_res["error"]["code"], "STATE_CHANGED");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head_oid);
    assert_eq!(
        fs::read_to_string(f.repo.join("b.txt")).unwrap(),
        "b_modified_later\n"
    );

    // 计划是一次性的：即使改回原样，复旧 planId 也必须失败。
    git(&f.repo, &["checkout", "--", "b.txt"]);
    fs::write(f.repo.join("a.txt"), "a3\n").unwrap();
    let replay_res = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
            "planId": plan_swap["planId"],
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(replay_res["state"], "failed", "{replay_res}");
    assert_eq!(replay_res["error"]["code"], "STATE_CHANGED");
    assert_eq!(
        replay_res["error"]["i18nKey"].as_str(),
        Some("git.resetPlanExpired")
    );

    // 2. 同路径再次编辑（同长度 3 字节 "a3\n" -> "a4\n"）：必须识别内容变化并拒绝。
    let plan_reedit = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    fs::write(f.repo.join("a.txt"), "a4\n").unwrap();
    let reedit_res = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
            "planId": plan_reedit["planId"],
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(reedit_res["state"], "failed", "{reedit_res}");
    assert_eq!(reedit_res["error"]["code"], "STATE_CHANGED");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head_oid);
    assert_eq!(fs::read_to_string(f.repo.join("a.txt")).unwrap(), "a4\n");

    // 3. 同 OID 切分支：创建指向同一提交的 sibling 分支，在主分支准备计划后切换到 sibling，必须拒绝写入。
    let main_branch = git(&f.repo, &["symbolic-ref", "--short", "HEAD"]);
    git(&f.repo, &["branch", "same-oid-branch"]);
    let plan_branch = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    git(&f.repo, &["checkout", "same-oid-branch"]);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head_oid);

    let branch_res = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
            "planId": plan_branch["planId"],
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(branch_res["state"], "failed", "{branch_res}");
    assert_eq!(branch_res["error"]["code"], "STATE_CHANGED");
    assert_eq!(git(&f.repo, &["rev-parse", "same-oid-branch"]), head_oid);
    assert_eq!(git(&f.repo, &["rev-parse", &main_branch]), head_oid);
    assert_eq!(fs::read_to_string(f.repo.join("a.txt")).unwrap(), "a4\n");

    // 4. 切回主分支并用新计划确认执行：成功回退，且同 operationId + 同 planId 幂等重放仍返回原结果不误报过期。
    git(&f.repo, &["checkout", &main_branch]);

    // 显式传入空字符串或非字符串 planId 必须报错 INVALID_ARGUMENT，绝不静默降级为无计划模式。
    let empty_plan_err = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_oid,
            "planId": "",
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(empty_plan_err["state"], "failed", "{empty_plan_err}");
    assert_eq!(empty_plan_err["error"]["code"], "INVALID_ARGUMENT");

    let fresh_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    let ok_params = json!({
        "repoId": f.rid,
        "operationId": id(),
        "mode": "hard",
        "expectedHeadOid": head_oid,
        "planId": fresh_plan["planId"],
        "confirmDiscard": true,
        "confirmDiscardCount": 1,
    });
    let ok_res = f.call("git.reset", ok_params.clone());
    assert_eq!(ok_res["state"], "completed", "{ok_res}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), parent_oid);
    assert_eq!(fs::read_to_string(f.repo.join("a.txt")).unwrap(), "a1\n");
    // 相同 operationId + 相同 planId 重放必须幂等返回原完成记录，绝不重复消费计划或继续回退。
    assert_eq!(f.call("git.reset", ok_params), ok_res);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), parent_oid);
}

#[test]
fn reset_hard_handles_case_insensitive_conflicts_and_case_only_renames_accurately() {
    let mut f = Fixture::new(true);
    // 实测当前临时目录所在文件系统是否大小写不敏感。
    fs::write(f.repo.join("__case_probe_a__"), "x").unwrap();
    let fs_is_case_insensitive = f.repo.join("__CASE_PROBE_A__").exists();
    fs::remove_file(f.repo.join("__case_probe_a__")).unwrap();
    if !fs_is_case_insensitive {
        return;
    }
    git(&f.repo, &["config", "core.ignorecase", "true"]);

    // 场景 C（误杀防护）：父提交有 Sub/a.txt，HEAD 执行仅改目录大小写重命名 Sub -> sub（工作区完全干净），
    // Hard Reset 不得误报 UNTRACKED_CONFLICT。
    fs::create_dir_all(f.repo.join("Sub")).unwrap();
    fs::write(f.repo.join("Sub/a.txt"), "v1\n").unwrap();
    git(&f.repo, &["add", "Sub/a.txt"]);
    git(&f.repo, &["commit", "-m", "add Sub/a.txt"]);
    let sub_parent = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["mv", "Sub", "sub_tmp"]);
    git(&f.repo, &["mv", "sub_tmp", "sub"]);
    git(
        &f.repo,
        &["commit", "-m", "case-only rename dir Sub -> sub"],
    );
    let sub_head = git(&f.repo, &["rev-parse", "HEAD"]);

    let clean_case_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(
        clean_case_plan["untrackedConflicts"],
        json!([]),
        "case-only dir rename must not false-positive as untracked conflict: {clean_case_plan}"
    );
    let ok_case_reset = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": sub_head,
            "planId": clean_case_plan["planId"],
        }),
    );
    assert_eq!(ok_case_reset["state"], "completed", "{ok_case_reset}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), sub_parent);

    // 场景 A（漏检防护）：父提交与 HEAD 均跟踪 case_dir/keep.txt，用户删除 case_dir/ 并新建不同大小写的未跟踪文件 CASE_DIR。
    fs::create_dir_all(f.repo.join("case_dir")).unwrap();
    fs::write(f.repo.join("case_dir/keep.txt"), "keep-v1\n").unwrap();
    git(&f.repo, &["add", "case_dir/keep.txt"]);
    git(&f.repo, &["commit", "-m", "add case_dir/keep.txt"]);
    fs::write(f.repo.join("case_dir/keep.txt"), "keep-v2\n").unwrap();
    git(&f.repo, &["add", "case_dir/keep.txt"]);
    git(&f.repo, &["commit", "-m", "update case_dir/keep.txt"]);
    let head_a = git(&f.repo, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(f.repo.join("case_dir")).unwrap();
    fs::write(f.repo.join("CASE_DIR"), "local-CASE_DIR-file\n").unwrap();

    let plan_a = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert!(
        plan_a["untrackedConflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("case_dir"))),
        "cross-case file CASE_DIR blocking tracked dir case_dir/ must be detected: {plan_a}"
    );
    let abort_a = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_a,
            "planId": plan_a["planId"],
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(abort_a["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("CASE_DIR")).unwrap(),
        "local-CASE_DIR-file\n"
    );
    fs::remove_file(f.repo.join("CASE_DIR")).unwrap();
    git(&f.repo, &["checkout", "--", "case_dir/keep.txt"]);

    // 场景 B（漏检防护）：父提交与 HEAD 均跟踪文件 slot，用户删除 slot 并新建目录 SLOT/local.txt。
    fs::write(f.repo.join("slot"), "slot-v1\n").unwrap();
    git(&f.repo, &["add", "slot"]);
    git(&f.repo, &["commit", "-m", "add slot"]);
    fs::write(f.repo.join("slot"), "slot-v2\n").unwrap();
    git(&f.repo, &["add", "slot"]);
    git(&f.repo, &["commit", "-m", "update slot"]);
    let head_b = git(&f.repo, &["rev-parse", "HEAD"]);
    fs::remove_file(f.repo.join("slot")).unwrap();
    fs::create_dir_all(f.repo.join("SLOT")).unwrap();
    fs::write(f.repo.join("SLOT/local.txt"), "local-slot-child\n").unwrap();

    let plan_b = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert!(
        plan_b["untrackedConflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("slot/local.txt"))),
        "cross-case dir SLOT/local.txt blocking tracked file slot must be detected: {plan_b}"
    );
    let abort_b = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_b,
            "planId": plan_b["planId"],
            "confirmDiscard": true,
            "confirmDiscardCount": 1,
        }),
    );
    assert_eq!(abort_b["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("SLOT/local.txt")).unwrap(),
        "local-slot-child\n"
    );
    fs::remove_dir_all(f.repo.join("SLOT")).unwrap();
    git(&f.repo, &["checkout", "--", "slot"]);

    // 场景 D（误杀防护）：文件/目录类型切换叠加大小写变更（父提交有 DirCase/keep.txt，HEAD 改为已跟踪文件 dircase）。
    fs::create_dir_all(f.repo.join("DirCase")).unwrap();
    fs::write(f.repo.join("DirCase/keep.txt"), "dir-file\n").unwrap();
    git(&f.repo, &["add", "DirCase/keep.txt"]);
    git(&f.repo, &["commit", "-m", "add DirCase/keep.txt"]);
    git(&f.repo, &["rm", "-r", "DirCase"]);
    fs::write(f.repo.join("dircase"), "now-a-tracked-file\n").unwrap();
    git(&f.repo, &["add", "dircase"]);
    git(
        &f.repo,
        &[
            "commit",
            "-m",
            "replace DirCase dir with tracked file dircase",
        ],
    );

    let plan_d = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(
        plan_d["untrackedConflicts"],
        json!([]),
        "tracked file/dir type switch with case change must not false-positive: {plan_d}"
    );

    // 场景 E（去重防护）：目标提交有 Foo.txt，HEAD 删除它，磁盘存在不同大小写的未跟踪文件 foo.txt；
    // 同一物理文件只应上报 1 次（保留磁盘实际拼写 foo.txt），不得把 foo.txt 与 Foo.txt 重复计数为 2。
    fs::write(f.repo.join("Foo.txt"), "v1\n").unwrap();
    git(&f.repo, &["add", "Foo.txt"]);
    git(&f.repo, &["commit", "-m", "add Foo.txt"]);
    git(&f.repo, &["rm", "Foo.txt"]);
    git(&f.repo, &["commit", "-m", "remove Foo.txt"]);
    fs::write(f.repo.join("foo.txt"), "local-lowercase\n").unwrap();
    let plan_e = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(
        plan_e["untrackedConflicts"],
        json!(["foo.txt"]),
        "case-insensitive conflict must be deduplicated to disk spelling once: {plan_e}"
    );
    fs::remove_file(f.repo.join("foo.txt")).unwrap();
}

#[test]
fn reset_hard_treats_submodule_gitlink_directory_as_non_conflicting_but_blocks_file_collision() {
    let mut f = Fixture::new(true);
    let sub_oid = git(&f.repo, &["rev-parse", "HEAD"]);

    // 在父提交中写入一个 160000 gitlink 条目 `libs/submod`，然后在 HEAD 中将其移除。
    git(
        &f.repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sub_oid},libs/submod"),
        ],
    );
    git(&f.repo, &["commit", "-m", "add submodule gitlink"]);
    let parent_with_gitlink = git(&f.repo, &["rev-parse", "HEAD"]);

    git(&f.repo, &["rm", "--cached", "libs/submod"]);
    git(&f.repo, &["commit", "-m", "remove submodule gitlink"]);
    let head_without_gitlink = git(&f.repo, &["rev-parse", "HEAD"]);

    // 1. 磁盘上存在同名目录 libs/submod 及内部未跟踪文件：git reset --hard 恢复 160000 gitlink 时不会覆盖该目录，不得误拦截。
    fs::create_dir_all(f.repo.join("libs/submod")).unwrap();
    fs::write(f.repo.join("libs/submod/local_keep.txt"), "keep-submod\n").unwrap();

    let dir_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(
        dir_plan["untrackedConflicts"],
        json!([]),
        "existing directory at 160000 gitlink path must not be treated as a destructive conflict: {dir_plan}"
    );

    // 2. 但若磁盘上存在同名普通文件 libs/submod（非目录），恢复 gitlink 会发生冲突，必须拦截并保留本地文件。
    fs::remove_dir_all(f.repo.join("libs/submod")).unwrap();
    fs::write(f.repo.join("libs/submod"), "regular-file-at-gitlink\n").unwrap();

    let file_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(file_plan["untrackedConflicts"], json!(["libs/submod"]));
    let aborted = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_without_gitlink,
            "planId": file_plan["planId"],
        }),
    );
    assert_eq!(aborted["error"]["code"], "UNTRACKED_CONFLICT");
    assert_eq!(
        fs::read_to_string(f.repo.join("libs/submod")).unwrap(),
        "regular-file-at-gitlink\n"
    );

    // 3. 恢复为目录形态后，Hard Reset 成功回退到 parent_with_gitlink 且保留目录内本地文件！
    fs::remove_file(f.repo.join("libs/submod")).unwrap();
    fs::create_dir_all(f.repo.join("libs/submod")).unwrap();
    fs::write(f.repo.join("libs/submod/local_keep.txt"), "keep-submod\n").unwrap();
    let ok_plan = f.call(
        "git.prepareReset",
        json!({ "repoId": f.rid, "mode": "hard" }),
    );
    assert_eq!(ok_plan["untrackedConflicts"], json!([]));
    let ok_res = f.call(
        "git.reset",
        json!({
            "repoId": f.rid,
            "operationId": id(),
            "mode": "hard",
            "expectedHeadOid": head_without_gitlink,
            "planId": ok_plan["planId"],
        }),
    );
    assert_eq!(ok_res["state"], "completed", "{ok_res}");
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), parent_with_gitlink);
    assert_eq!(
        fs::read_to_string(f.repo.join("libs/submod/local_keep.txt")).unwrap(),
        "keep-submod\n"
    );
}

#[test]
fn reviews_create_with_context_repo_ids_isolates_sibling_repositories() {
    let mut f = Fixture::new(true);
    let sibling = f.workspace.join("sibling-secret");
    init(&sibling);
    fs::write(
        sibling.join("secret.rs"),
        "pub const SECRET: &str = \"B_ONLY\";\n",
    )
    .unwrap();
    git(&sibling, &["add", "secret.rs"]);
    git(&sibling, &["commit", "-m", "init sibling secret"]);

    let repos = f.call("repository.list", json!({"workspaceId": f.ws}));
    let sibling_id = repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["displayName"] == "sibling-secret")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    f.staged("v2\n");
    let snap = f.capture();
    let profile = f.profile();

    // 传入 contextRepoIds=[f.rid]：context.repositories 仅包含授权仓库，兄弟仓被完全排除且所有取证接口均拒绝。
    let restricted = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap["id"]],
            "profileId": profile,
            "intent": "hook scoped review",
            "contextRepoIds": [f.rid],
            "policy": { "exclusions": [] },
        }),
    );
    let ctx_repos = restricted["context"]["repositories"].as_array().unwrap();
    assert_eq!(ctx_repos.len(), 1);
    assert_eq!(ctx_repos[0]["repoId"], f.rid);

    for (method, extra) in [
        ("context.list", json!({})),
        ("context.search", json!({ "query": "SECRET" })),
        ("context.gitLog", json!({})),
    ] {
        let mut params = extra;
        params["reviewId"] = restricted["reviewId"].clone();
        params["repoId"] = json!(sibling_id);
        let err = f.service.handle(method, params).unwrap_err();
        assert_eq!(
            err.code, "FORBIDDEN_PATH",
            "{method} must reject sibling repo"
        );
    }

    // 未传 contextRepoIds（手动跨仓审查）仍保留访问兄弟仓库的能力。
    let open_review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snap["id"]],
            "profileId": profile,
            "intent": "manual cross-repo review",
            "policy": { "exclusions": [] },
        }),
    );
    assert_eq!(
        open_review["context"]["repositories"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn no_untracked_and_gitignored_rm_cached_exclude_disk_content_from_snapshot_and_context() {
    let mut f = Fixture::new(true);
    fs::write(f.repo.join("local.txt"), "v1-tracked\n").unwrap();
    fs::write(f.repo.join("keep.txt"), "keep-tracked\n").unwrap();
    git(&f.repo, &["add", "local.txt", "keep.txt"]);
    git(&f.repo, &["commit", "-m", "add local and keep"]);

    // 停止跟踪 local.txt 并修改磁盘内容，另创建一个普通未跟踪文件 scratch.txt。
    git(&f.repo, &["rm", "--cached", "local.txt"]);
    fs::write(f.repo.join("local.txt"), "LOCAL_RM_CACHED_SECRET\n").unwrap();
    fs::write(f.repo.join("scratch.txt"), "SCRATCH_UNTRACKED_SECRET\n").unwrap();

    // Case A: includeUntracked = false —— 快照把 local.txt 按 deleted 捕获（不读磁盘），忽略 scratch.txt。
    let snaps_no_ut = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "working-tree",
                "includeUntracked": false,
            }]
        }),
    );
    let files_no_ut = snaps_no_ut[0]["files"].as_array().unwrap();
    assert_eq!(files_no_ut.len(), 1, "{files_no_ut:?}");
    assert_eq!(files_no_ut[0]["displayPath"], "local.txt");
    assert_eq!(files_no_ut[0]["change"], "deleted");
    assert_eq!(files_no_ut[0]["after"]["kind"], "absent");
    let local_key = files_no_ut[0]["pathKey"].as_str().unwrap().to_string();

    let profile = f.profile();
    let review = f.call(
        "reviews.create",
        json!({
            "workspaceId": f.ws,
            "snapshotIds": [snaps_no_ut[0]["id"]],
            "profileId": profile,
            "intent": "no-untracked review",
            "policy": { "exclusions": [], "includeUntracked": false },
        }),
    );
    let rev_id = review["reviewId"].as_str().unwrap().to_string();

    // context.list / context.search / context.read 在 working 源下都不得暴露 scratch.txt 或已停止跟踪的 local.txt。
    let listed = f.call(
        "context.list",
        json!({ "reviewId": rev_id, "repoId": f.rid, "source": "working" }),
    );
    let listed_paths: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert!(listed_paths.contains(&"keep.txt"));
    assert!(!listed_paths.contains(&"scratch.txt"), "{listed_paths:?}");
    assert!(!listed_paths.contains(&"local.txt"), "{listed_paths:?}");

    let searched = f.call(
        "context.search",
        json!({ "reviewId": rev_id, "repoId": f.rid, "source": "working", "query": "SECRET" }),
    );
    assert_eq!(
        searched["matches"].as_array().unwrap().len(),
        0,
        "untracked and rm --cached files must not appear in working search: {searched}"
    );

    let read_local_err = f
        .service
        .handle(
            "context.read",
            json!({ "reviewId": rev_id, "repoId": f.rid, "source": "working", "pathKey": local_key }),
        )
        .unwrap_err();
    assert_eq!(read_local_err.code, "EXCLUDED_CONTENT");

    let scratch_key = f.service.store.token(&f.rid, b"scratch.txt").unwrap();
    let read_scratch_err = f
        .service
        .handle(
            "context.read",
            json!({ "reviewId": rev_id, "repoId": f.rid, "source": "working", "pathKey": scratch_key }),
        )
        .unwrap_err();
    assert_eq!(read_scratch_err.code, "EXCLUDED_CONTENT");

    // 归档报告后，reports.readFile 同样不得绕过 --no-untracked 边界读取 scratch.txt 或 local.txt 磁盘内容。
    let finished = f.call(
        "reviews.finish",
        json!({
            "reviewId": rev_id,
            "expectedVersion": 1,
            "rawMarkdown": "# Review\n",
            "coverage": {
                "complete": true,
                "provided": [{ "snapshotId": snaps_no_ut[0]["id"], "pathKey": local_key }],
                "omitted": [],
                "limitations": [],
            },
            "metadata": {},
        }),
    );
    let report_id = finished["reportId"].as_str().unwrap().to_string();
    let rep_keep = f.call(
        "reports.readFile",
        json!({ "reportId": report_id, "repoId": f.rid, "path": "keep.txt" }),
    );
    assert_eq!(rep_keep["text"], "keep-tracked\n");
    for blocked_path in ["local.txt", "scratch.txt"] {
        let rep_err = f
            .service
            .handle(
                "reports.readFile",
                json!({ "reportId": report_id, "repoId": f.rid, "path": blocked_path }),
            )
            .unwrap_err();
        assert_eq!(
            rep_err.code, "EXCLUDED_CONTENT",
            "reports.readFile must block {blocked_path} under includeUntracked=false"
        );
    }

    // Case B: includeUntracked = true，但 local.txt 新近加入 .gitignore ——
    // local.txt 仍必须按 deleted 捕获（不得读取被 .gitignore 忽略的磁盘正文），而未忽略的 scratch.txt 正常纳入。
    fs::write(f.repo.join(".gitignore"), "local.txt\n").unwrap();
    let snaps_ign = f.call(
        "snapshot.captureBatch",
        json!({
            "workspaceId": f.ws,
            "repositories": [{
                "repoId": f.rid,
                "targetKind": "working-tree",
                "includeUntracked": true,
            }]
        }),
    );
    let files_ign = snaps_ign[0]["files"].as_array().unwrap();
    let local_ign = files_ign
        .iter()
        .find(|item| item["displayPath"] == "local.txt")
        .expect("local.txt should appear as staged deletion");
    assert_eq!(local_ign["change"], "deleted");
    assert_eq!(local_ign["after"]["kind"], "absent");
    assert!(
        files_ign
            .iter()
            .any(|item| item["displayPath"] == "scratch.txt"),
        "non-ignored untracked scratch.txt should still be included when includeUntracked=true"
    );

    // 验证 snapshot.captureBatch 拒绝非法 indexFile（路径穿越、非 staged 模式、空串）。
    for bad_spec in [
        json!({ "repoId": f.rid, "targetKind": "working-tree", "indexFile": "/tmp/idx" }),
        json!({ "repoId": f.rid, "indexFile": "/tmp/../etc/passwd" }),
        json!({ "repoId": f.rid, "indexFile": "" }),
    ] {
        let err = f
            .service
            .handle(
                "snapshot.captureBatch",
                json!({ "workspaceId": f.ws, "repositories": [bad_spec] }),
            )
            .unwrap_err();
        assert_eq!(err.code, "INVALID_ARGUMENT");
    }
}
