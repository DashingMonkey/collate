use collate_cli::{
    cmd_hook::{
        AgentStopArgs, GitPreCommitArgs, StopGateDecision, evaluate_agent_stop_gate,
        evaluate_git_pre_commit_with_runtime, handle_claude_post_tool_payload,
    },
    cmd_mcp::CollateMcpServer,
    runtime::{CliRuntime, probe_git_repo_fast},
};
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Audit Test"]);
    git(dir, &["config", "user.email", "audit@example.invalid"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

async fn read_http_request(sock: &mut tokio::net::TcpStream) -> String {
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

fn sse_response(payloads: &[String]) -> String {
    let mut body = String::new();
    for p in payloads {
        body.push_str("data: ");
        body.push_str(p);
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn sse_submit(summary: &str, findings: Value) -> String {
    let payload = json!({
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": "call_submit",
                    "type": "function",
                    "function": {
                        "name": "submit_review_result",
                        "arguments": json!({ "summary": summary, "findings": findings }).to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": { "total_tokens": 25 }
    })
    .to_string();
    sse_response(&[payload])
}

/// Finding 02: 多仓工作区仅授权 A 时，Stop 钩子与 pre-commit 的首轮请求不得包含未授权兄弟仓 B，
/// 且针对 B 的只读工具请求必须被拒绝。
#[tokio::test]
async fn automatic_hooks_narrow_context_and_reject_tools_for_untrusted_sibling_repo() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let ws_root = dir.path().join("multi-ws");
    let repo_a = ws_root.join("repo-a");
    let repo_b = ws_root.join("repo-b-secret");
    init_repo(&repo_a);
    init_repo(&repo_b);

    fs::write(repo_a.join("app.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    git(&repo_a, &["add", "app.rs"]);
    git(&repo_a, &["commit", "-m", "init a"]);

    fs::write(
        repo_b.join("vault.rs"),
        "pub const TOP_SECRET_B: &str = \"DO_NOT_LEAK_B\";\n",
    )
    .unwrap();
    git(&repo_b, &["add", "vault.rs"]);
    git(&repo_b, &["commit", "-m", "init b"]);
    let b_head = git(&repo_b, &["rev-parse", "HEAD"]);

    let runtime = CliRuntime::open_at(data_dir.clone()).unwrap();
    // 模拟桌面端已打开包含 A、B 的多仓工作区，但用户仅授权 A 运行自动审查。
    let opened = runtime
        .core
        .call("workspace.open", json!({ "path": ws_root }))
        .await
        .unwrap();
    let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
    let repos = runtime
        .core
        .call("repository.list", json!({ "workspaceId": ws_id }))
        .await
        .unwrap();
    let repo_b_id = repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["displayName"] == "repo-b-secret")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let info_a = probe_git_repo_fast(&repo_a).unwrap();
    runtime
        .core
        .call(
            "trust.add",
            json!({
                "commonDirIdentity": info_a.common_dir_identity,
                "displayPath": info_a.display_root,
                "source": "cli-trust",
            }),
        )
        .await
        .unwrap();

    let captured_first_turns = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_tool_results = Arc::new(Mutex::new(Vec::<String>::new()));
    let turn_counter = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let first_srv = Arc::clone(&captured_first_turns);
    let results_srv = Arc::clone(&captured_tool_results);
    let counter_srv = Arc::clone(&turn_counter);
    let b_id_srv = repo_b_id.clone();

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let first_c = Arc::clone(&first_srv);
            let results_c = Arc::clone(&results_srv);
            let counter_c = Arc::clone(&counter_srv);
            let b_id_c = b_id_srv.clone();
            tokio::spawn(async move {
                let req = read_http_request(&mut sock).await;
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let parsed: Value = serde_json::from_str(&body).unwrap();
                let msgs = parsed["messages"].as_array().unwrap();
                let has_tool_msg = msgs.iter().any(|m| m["role"] == "tool");
                let resp = if !has_tool_msg {
                    counter_c.fetch_add(1, Ordering::SeqCst);
                    first_c.lock().unwrap().push(body);
                    // 根据当前审查模式选择合法的 source（staged 允许 index/working，working-tree 允许 head/working），
                    // 确保工具调用能穿过 Executor 参数校验直达 Core 的 context_scope 权限边界。
                    let user_msg = msgs[1]["content"].as_str().unwrap();
                    let user_json: Value = serde_json::from_str(user_msg).unwrap();
                    let probe_source = if user_json["mode"].as_str() == Some("staged") {
                        "index"
                    } else {
                        "head"
                    };
                    // 模拟模型尝试越权调用真实只读工具（list_files / search_code）探测兄弟仓 repo-b。
                    let probe_call = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [
                                    {
                                        "index": 0,
                                        "id": "call_probe_list",
                                        "type": "function",
                                        "function": {
                                            "name": "list_files",
                                            "arguments": json!({ "repoId": b_id_c, "source": probe_source }).to_string()
                                        }
                                    },
                                    {
                                        "index": 1,
                                        "id": "call_probe_search",
                                        "type": "function",
                                        "function": {
                                            "name": "search_code",
                                            "arguments": json!({ "repoId": b_id_c, "source": probe_source, "query": "TOP_SECRET" }).to_string()
                                        }
                                    }
                                ]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "total_tokens": 30 }
                    })
                    .to_string();
                    sse_response(&[probe_call])
                } else {
                    for m in msgs {
                        if m["role"] == "tool"
                            && let Some(c) = m["content"].as_str()
                        {
                            results_c.lock().unwrap().push(c.to_string());
                        }
                    }
                    sse_submit("Checked", json!([]))
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    runtime
        .credentials
        .save(json!({
            "name": "ScopeAuditMock",
            "config": {
                "provider": "compatible",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "mock-scope",
                "authMode": "none",
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 10,
                "timeoutSeconds": 10,
                "exclusions": [],
                "thinking": "default"
            }
        }))
        .await
        .unwrap();

    // 1. 触发 Stop Hook（修改 repo-a）。
    fs::write(repo_a.join("app.rs"), "pub fn a() -> i32 { 2 }\n").unwrap();
    handle_claude_post_tool_payload(
        &data_dir,
        &json!({
            "session_id": "s-multi-scope",
            "cwd": repo_a.to_string_lossy(),
            "tool_name": "Edit",
            "tool_input": { "file_path": repo_a.join("app.rs").to_string_lossy() }
        }),
    );
    let stop_decision = evaluate_agent_stop_gate(
        &runtime,
        "s-multi-scope",
        &repo_a,
        0,
        false,
        &AgentStopArgs::default(),
    )
    .await;
    assert_eq!(
        stop_decision,
        StopGateDecision::Allow {
            stderr_notice: None
        }
    );

    // 2. 触发 pre-commit Hook（暂存 repo-a）。
    git(&repo_a, &["add", "app.rs"]);
    let pre_code =
        evaluate_git_pre_commit_with_runtime(&runtime, &repo_a, None, &GitPreCommitArgs::default())
            .await;
    assert_eq!(pre_code, 0);

    // 断言 Stop Hook 与 pre-commit 均调用了模型，且首轮请求完全不包含 B 的名称、ID 或 HEAD。
    assert_eq!(turn_counter.load(Ordering::SeqCst), 2);
    let first_turns = captured_first_turns.lock().unwrap().clone();
    assert_eq!(first_turns.len(), 2);
    for (idx, body) in first_turns.iter().enumerate() {
        assert!(
            !body.contains("repo-b-secret"),
            "turn {idx} leaked sibling repo name"
        );
        assert!(
            !body.contains(&repo_b_id),
            "turn {idx} leaked sibling repoId"
        );
        assert!(
            !body.contains(&b_head),
            "turn {idx} leaked sibling HEAD OID"
        );
    }

    // 断言针对 B 的工具调用均直达 Core 权限校验并以 FORBIDDEN_PATH 拒绝（绝非 FORBIDDEN_TOOL/INVALID_ARGUMENT 假阳性）。
    let tool_results = captured_tool_results.lock().unwrap().clone();
    assert_eq!(tool_results.len(), 4, "{tool_results:?}");
    for res in &tool_results {
        assert!(
            !res.contains("DO_NOT_LEAK_B") && !res.contains("vault.rs"),
            "sibling repo content leaked via tool: {res}"
        );
        assert!(
            res.contains("FORBIDDEN_PATH"),
            "tool call on untrusted sibling repo must be rejected by Core scope guard with FORBIDDEN_PATH: {res}"
        );
        assert!(
            !res.contains("FORBIDDEN_TOOL") && !res.contains("INVALID_ARGUMENT"),
            "test must exercise Core scope rejection rather than argument/tool name errors: {res}"
        );
    }

    server.abort();
}

/// Finding 04: 真实 `.git/hooks/pre-commit` 钩子调用 `collate hook git-pre-commit`，
/// 验证普通提交、按路径部分提交、默认索引为空时的部分提交以及 `git commit -a` 均审查与提交树一致的索引。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_git_pre_commit_hook_reviews_exact_commit_tree_for_partial_and_commit_a() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let repo = dir.path().join("repo");
    init_repo(&repo);

    fs::write(repo.join("ordinary.txt"), "ordinary-v0\n").unwrap();
    fs::write(repo.join("only.txt"), "only-v0\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let runtime = CliRuntime::open_at(data_dir.clone()).unwrap();
    let info = probe_git_repo_fast(&repo).unwrap();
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

    let seen_snapshots = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_srv = Arc::clone(&seen_snapshots);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let seen_c = Arc::clone(&seen_srv);
            tokio::spawn(async move {
                let req = read_http_request(&mut sock).await;
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let parsed: Value = serde_json::from_str(body).unwrap();
                let user_msg = parsed["messages"][1]["content"].as_str().unwrap();
                let user_json: Value = serde_json::from_str(user_msg).unwrap();
                let snap = &user_json["snapshots"][0];
                let tree_oid = snap["indexTreeOid"].as_str().unwrap().to_string();
                let mut paths: Vec<String> = snap["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|f| f["path"].as_str().map(String::from))
                    .collect();
                paths.sort();
                seen_c.lock().unwrap().push((tree_oid, paths));
                let resp = sse_submit("OK", json!([]));
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    runtime
        .credentials
        .save(json!({
            "name": "PreCommitMock",
            "config": {
                "provider": "compatible",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "mock-precommit",
                "authMode": "none",
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 0,
                "timeoutSeconds": 10,
                "exclusions": [],
                "thinking": "default"
            }
        }))
        .await
        .unwrap();
    // 释放本进程 Core 租约锁，避免与子进程 collate 竞争或干扰；使用独立 data_dir 环境变量驱动真实二进制。
    drop(runtime);

    let bin = env!("CARGO_BIN_EXE_collate");
    let hook_path = repo.join(".git/hooks/pre-commit");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(
            &hook_path,
            format!(
                "#!/bin/sh\nCOLLATE_DATA_DIR=\"{}\" \"{}\" hook git-pre-commit\n",
                data_dir.display(),
                bin
            ),
        )
        .unwrap();
        fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    {
        fs::write(
            &hook_path,
            format!(
                "#!/bin/sh\nCOLLATE_DATA_DIR='{}' '{}' hook git-pre-commit\n",
                data_dir.display().to_string().replace('\\', "/"),
                bin.replace('\\', "/")
            ),
        )
        .unwrap();
    }

    // 1. 按路径提交 only.txt（同时默认索引已暂存 ordinary.txt）：必须只审 only.txt，且审查树 == 提交树！
    fs::write(repo.join("ordinary.txt"), "ordinary-staged\n").unwrap();
    git(&repo, &["add", "ordinary.txt"]);
    fs::write(repo.join("only.txt"), "only-v1\n").unwrap();
    let out1 = Command::new("git")
        .current_dir(&repo)
        .args(["commit", "-m", "partial only.txt", "--", "only.txt"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let partial_commit_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    {
        let log = seen_snapshots.lock().unwrap();
        assert_eq!(
            log.len(),
            1,
            "partial commit must invoke review; git stderr={}",
            String::from_utf8_lossy(&out1.stderr)
        );
        assert_eq!(log[0].1, vec!["only.txt".to_string()]);
        assert_eq!(log[0].0, partial_commit_tree);
    }

    // 2. 普通提交（此时默认索引中仍暂存着 ordinary.txt）：审查 ordinary.txt，审查树 == 提交树。
    git(&repo, &["commit", "-m", "ordinary commit"]);
    let ordinary_commit_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    {
        let log = seen_snapshots.lock().unwrap();
        assert_eq!(log.len(), 2, "ordinary commit must invoke review");
        assert_eq!(log[1].1, vec!["ordinary.txt".to_string()]);
        assert_eq!(log[1].0, ordinary_commit_tree);
    }

    // 3. 默认索引为空时按路径提交 only.txt：不得按 EMPTY_INDEX 放行，必须审查 only.txt 且树匹配。
    fs::write(repo.join("only.txt"), "only-v2\n").unwrap();
    git(
        &repo,
        &[
            "commit",
            "-m",
            "partial with empty default index",
            "--",
            "only.txt",
        ],
    );
    let empty_default_partial_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    {
        let log = seen_snapshots.lock().unwrap();
        assert_eq!(
            log.len(),
            3,
            "path commit with empty default index must not skip review"
        );
        assert_eq!(log[2].1, vec!["only.txt".to_string()]);
        assert_eq!(log[2].0, empty_default_partial_tree);
    }

    // 4. 默认索引为空时执行 `git commit -a`：不得跳过审查，必须审查全部已跟踪改动且树匹配。
    fs::write(repo.join("ordinary.txt"), "ordinary-commit-a\n").unwrap();
    fs::write(repo.join("only.txt"), "only-commit-a\n").unwrap();
    git(&repo, &["commit", "-a", "-m", "commit all"]);
    let commit_a_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    {
        let log = seen_snapshots.lock().unwrap();
        assert_eq!(
            log.len(),
            4,
            "git commit -a must not bypass pre-commit review"
        );
        assert_eq!(
            log[3].1,
            vec!["only.txt".to_string(), "ordinary.txt".to_string()]
        );
        assert_eq!(log[3].0, commit_a_tree);
    }

    server.abort();
}

/// Finding 06: MCP 审查中 B 命中排除规则仅 A 通过后，取消 B 的排除规则（不改 B 内容），
/// Stop Hook 请求审查 B 时不得命中旧 PASS 缓存，必须发起新审查。
#[tokio::test]
async fn shared_pass_cache_omits_excluded_files_and_re_reviews_after_unexcluding() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let repo = dir.path().join("repo");
    init_repo(&repo);

    fs::write(repo.join("a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    fs::write(repo.join("b.rs"), "pub fn b() -> i32 { 1 }\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    fs::write(repo.join("a.rs"), "pub fn a() -> i32 { 2 }\n").unwrap();
    fs::write(repo.join("b.rs"), "pub fn b() -> i32 { 2 }\n").unwrap();

    let runtime = Arc::new(CliRuntime::open_at(data_dir.clone()).unwrap());
    let info = probe_git_repo_fast(&repo).unwrap();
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

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls_srv = Arc::clone(&llm_calls);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let c = Arc::clone(&calls_srv);
            tokio::spawn(async move {
                let _ = read_http_request(&mut sock).await;
                c.fetch_add(1, Ordering::SeqCst);
                let resp = sse_submit("Passed", json!([]));
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    // 初始 Profile 排除 b.rs。
    let saved = runtime
        .credentials
        .save(json!({
            "name": "CachePolicyProfile",
            "config": {
                "provider": "compatible",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "mock-cache",
                "authMode": "none",
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 0,
                "timeoutSeconds": 10,
                "exclusions": ["b.rs"],
                "thinking": "default"
            }
        }))
        .await
        .unwrap();
    let profile_id = saved["id"].as_str().unwrap().to_string();

    // 1. MCP 完整工作区审查：只有 a.rs 实际参与审查（b.rs 被排除），PASS 并写入共享缓存。
    let mcp = CollateMcpServer::new(Arc::clone(&runtime), Some(repo.clone()), false)
        .await
        .unwrap();
    let mut args = Map::new();
    args.insert("scope".into(), json!("uncommitted"));
    args.insert("mode".into(), json!("fast"));
    args.insert("fail_on".into(), json!("high"));
    args.insert("min_confidence".into(), json!(80));
    let mcp_res = mcp.dispatch_tool("review_changes", &args, None).await;
    assert_eq!(mcp_res.is_error, Some(false));
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);

    // 2. 在排除规则尚未变化时，仅审已覆盖的 a.rs 应命中缓存（零新增调用）。
    handle_claude_post_tool_payload(
        &data_dir,
        &json!({
            "session_id": "s-cache-a",
            "cwd": repo.to_string_lossy(),
            "tool_name": "Edit",
            "tool_input": { "file_path": repo.join("a.rs").to_string_lossy() }
        }),
    );
    let allow_a = evaluate_agent_stop_gate(
        &runtime,
        "s-cache-a",
        &repo,
        0,
        false,
        &AgentStopArgs::default(),
    )
    .await;
    assert_eq!(
        allow_a,
        StopGateDecision::Allow {
            stderr_notice: None
        }
    );
    assert_eq!(
        llm_calls.load(Ordering::SeqCst),
        1,
        "actually-covered a.rs under unchanged exclusions should hit shared pass cache"
    );

    // 3. 取消 b.rs 的排除规则（不改动 b.rs 内容），对 b.rs 触发 Stop Hook 必须发起新审查！
    runtime
        .credentials
        .save(json!({
            "id": profile_id,
            "name": "CachePolicyProfile",
            "config": {
                "provider": "compatible",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "mock-cache",
                "authMode": "none",
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 0,
                "timeoutSeconds": 10,
                "exclusions": [],
                "thinking": "default"
            }
        }))
        .await
        .unwrap();

    handle_claude_post_tool_payload(
        &data_dir,
        &json!({
            "session_id": "s-cache-b",
            "cwd": repo.to_string_lossy(),
            "tool_name": "Edit",
            "tool_input": { "file_path": repo.join("b.rs").to_string_lossy() }
        }),
    );
    let _ = evaluate_agent_stop_gate(
        &runtime,
        "s-cache-b",
        &repo,
        0,
        false,
        &AgentStopArgs::default(),
    )
    .await;
    assert_eq!(
        llm_calls.load(Ordering::SeqCst),
        2,
        "unexcluded b.rs must NOT hit stale shared pass cache and must trigger a new review"
    );

    server.abort();
}

/// Finding 07: 模型结果解析失败时，CLI `collate review` 的 text、prompt-only、json 和退出码必须一致报告不可判定。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_review_parse_failure_outputs_inconclusive_consistently_across_formats_and_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let repo = dir.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("app.rs"), "pub fn run() -> i32 { 1 }\n").unwrap();
    git(&repo, &["add", "app.rs"]);
    git(&repo, &["commit", "-m", "init"]);
    fs::write(repo.join("app.rs"), "pub fn run() -> i32 { 2 }\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let _ = read_http_request(&mut sock).await;
                // 始终只返回无结构化 trailer 的纯文本，使 Deep 模式两次尝试后置 structured_parse_failed = true。
                let payload = json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "# Review\n\nFound a bug without structured trailer." },
                        "finish_reason": "stop"
                    }],
                    "usage": { "total_tokens": 20 }
                })
                .to_string();
                let resp = sse_response(&[payload]);
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    {
        let runtime = CliRuntime::open_at(data_dir.clone()).unwrap();
        runtime
            .credentials
            .save(json!({
                "name": "ParseFailProfile",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-parse-fail",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
    }

    let bin = env!("CARGO_BIN_EXE_collate");

    let run_fmt = |fmt: &str| {
        Command::new(bin)
            .args([
                "review",
                "--mode",
                "deep",
                "--fail-on",
                "high",
                "--no-save",
                "--format",
                fmt,
            ])
            .arg(&repo)
            .env("COLLATE_DATA_DIR", &data_dir)
            .output()
            .unwrap()
    };

    let text_out = run_fmt("text");
    assert_eq!(text_out.status.code(), Some(3));
    let text_stdout = String::from_utf8_lossy(&text_out.stdout);
    let text_stderr = String::from_utf8_lossy(&text_out.stderr);
    assert!(
        text_stdout.contains("Collate Review [INCONCLUSIVE]"),
        "{text_stdout}"
    );
    assert!(!text_stdout.contains("[PASS]"), "{text_stdout}");
    assert!(text_stderr.contains("could not be parsed"), "{text_stderr}");

    let prompt_out = run_fmt("prompt-only");
    assert_eq!(prompt_out.status.code(), Some(3));
    let prompt_stdout = String::from_utf8_lossy(&prompt_out.stdout);
    assert!(prompt_stdout.contains("INCONCLUSIVE"), "{prompt_stdout}");
    assert!(
        !prompt_stdout.contains("no actionable findings"),
        "{prompt_stdout}"
    );

    let json_out = run_fmt("json");
    assert_eq!(json_out.status.code(), Some(3));
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["verdict"], "inconclusive");
    assert_eq!(parsed["passed"], false);
    assert_eq!(parsed["structuredParseFailed"], true);

    let sarif_out = run_fmt("sarif");
    assert_eq!(sarif_out.status.code(), Some(3));
    let sarif_doc: Value = serde_json::from_slice(&sarif_out.stdout).unwrap();
    assert_eq!(
        sarif_doc["runs"][0]["invocations"][0]["executionSuccessful"],
        false
    );

    // 验证异步 MCP 通道在解析失败归档后，get_review_status 与 get_review_report 均透出 structuredParseFailed = true。
    let runtime = Arc::new(CliRuntime::open_at(data_dir.clone()).unwrap());
    let mcp = CollateMcpServer::new(Arc::clone(&runtime), Some(repo.clone()), false)
        .await
        .unwrap();
    let mut mcp_args = Map::new();
    mcp_args.insert("scope".into(), json!("uncommitted"));
    mcp_args.insert("mode".into(), json!("deep"));
    mcp_args.insert("async_mode".into(), json!(true));
    let started = mcp.dispatch_tool("review_changes", &mcp_args, None).await;
    assert_eq!(started.is_error, Some(false));
    let started_json: Value =
        serde_json::from_str(started.content[0].as_text().unwrap().text.as_str()).unwrap();
    let review_id = started_json["reviewId"].as_str().unwrap().to_string();

    let mut status_args = Map::new();
    status_args.insert("review_id".into(), json!(review_id));
    let mut final_status = Value::Null;
    for _ in 0..80 {
        let st = mcp
            .dispatch_tool("get_review_status", &status_args, None)
            .await;
        assert_eq!(st.is_error, Some(false));
        let v: Value =
            serde_json::from_str(st.content[0].as_text().unwrap().text.as_str()).unwrap();
        if v["state"] == "completed" {
            final_status = v;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(final_status["state"], "completed", "{final_status}");
    assert_eq!(
        final_status["structuredParseFailed"], true,
        "async MCP get_review_status must expose structuredParseFailed: {final_status}"
    );
    let report_id = final_status["reportId"].as_str().unwrap().to_string();
    let mut report_args = Map::new();
    report_args.insert("id".into(), json!(report_id));
    let rep_res = mcp
        .dispatch_tool("get_review_report", &report_args, None)
        .await;
    assert_eq!(rep_res.is_error, Some(false), "{rep_res:?}");
    let rep_json: Value =
        serde_json::from_str(rep_res.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(
        rep_json["structuredParseFailed"], true,
        "MCP get_review_report must expose structuredParseFailed: {rep_json}"
    );

    server.abort();
}

/// Finding 03: `collate review --no-untracked` 端到端验证：
/// 停止跟踪且留在磁盘的文件与普通未跟踪文件既不得进入首轮快照/内联补丁，也不得通过只读工具返回给模型。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_review_no_untracked_blocks_untracked_and_rm_cached_disk_content_in_prompt_and_tools() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let repo = dir.path().join("repo");
    init_repo(&repo);

    fs::write(repo.join("local.txt"), "v1-tracked\n").unwrap();
    fs::write(repo.join("keep.txt"), "keep-v1\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    git(&repo, &["rm", "--cached", "local.txt"]);
    fs::write(repo.join("local.txt"), "LOCAL_RM_CACHED_SECRET_TOKEN\n").unwrap();
    fs::write(repo.join("scratch.txt"), "SCRATCH_UNTRACKED_SECRET_TOKEN\n").unwrap();

    let seen_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reqs_srv = Arc::clone(&seen_requests);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let reqs_c = Arc::clone(&reqs_srv);
            tokio::spawn(async move {
                let req = read_http_request(&mut sock).await;
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let parsed: Value = serde_json::from_str(&body).unwrap();
                reqs_c.lock().unwrap().push(body);
                let msgs = parsed["messages"].as_array().unwrap();
                let has_tool = msgs.iter().any(|m| m["role"] == "tool");
                let resp = if !has_tool {
                    let user_msg = msgs[1]["content"].as_str().unwrap();
                    let user_json: Value = serde_json::from_str(user_msg).unwrap();
                    let repo_id = user_json["snapshots"][0]["repoId"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    let local_path_key = user_json["snapshots"][0]["files"][0]["pathKey"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    let calls = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [
                                    {
                                        "index": 0,
                                        "id": "call_list_wt",
                                        "type": "function",
                                        "function": {
                                            "name": "list_files",
                                            "arguments": json!({ "repoId": repo_id, "source": "working" }).to_string()
                                        }
                                    },
                                    {
                                        "index": 1,
                                        "id": "call_search_wt",
                                        "type": "function",
                                        "function": {
                                            "name": "search_code",
                                            "arguments": json!({ "repoId": repo_id, "source": "working", "query": "SECRET_TOKEN" }).to_string()
                                        }
                                    },
                                    {
                                        "index": 2,
                                        "id": "call_read_local",
                                        "type": "function",
                                        "function": {
                                            "name": "read_file",
                                            "arguments": json!({ "repoId": repo_id, "source": "working", "pathKey": local_path_key }).to_string()
                                        }
                                    }
                                ]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "total_tokens": 30 }
                    })
                    .to_string();
                    sse_response(&[calls])
                } else {
                    sse_submit("Clean deletion", json!([]))
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    {
        let runtime = CliRuntime::open_at(data_dir.clone()).unwrap();
        runtime
            .credentials
            .save(json!({
                "name": "NoUntrackedMock",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mock-no-untracked",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 10,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
    }

    let bin = env!("CARGO_BIN_EXE_collate");
    let out = Command::new(bin)
        .args([
            "review",
            "--no-untracked",
            "--mode",
            "fast",
            "--no-save",
            "--format",
            "json",
        ])
        .arg(&repo)
        .env("COLLATE_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let all_requests = seen_requests.lock().unwrap().clone();
    assert_eq!(
        all_requests.len(),
        2,
        "expected first turn + tool response turn"
    );
    for (i, req_body) in all_requests.iter().enumerate() {
        assert!(
            !req_body.contains("LOCAL_RM_CACHED_SECRET_TOKEN"),
            "turn {i} leaked rm --cached disk content!"
        );
        assert!(
            !req_body.contains("SCRATCH_UNTRACKED_SECRET_TOKEN"),
            "turn {i} leaked untracked file content!"
        );
        assert!(
            !req_body.contains("scratch.txt"),
            "turn {i} leaked untracked path scratch.txt!"
        );
    }

    // 显式校验第二轮中三条只读工具的真实返回结构，确保 search_code / list_files / read_file 均真正走到 Core。
    let second_turn: Value = serde_json::from_str(&all_requests[1]).unwrap();
    let tool_msgs: std::collections::HashMap<String, Value> = second_turn["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| {
            let id = m["tool_call_id"].as_str().unwrap().to_string();
            let content: Value = serde_json::from_str(m["content"].as_str().unwrap()).unwrap();
            (id, content)
        })
        .collect();
    let list_res = &tool_msgs["call_list_wt"]["result"];
    let listed_paths: Vec<&str> = list_res["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert!(listed_paths.contains(&"keep.txt"), "{list_res}");
    assert!(!listed_paths.contains(&"scratch.txt"), "{list_res}");
    assert!(!listed_paths.contains(&"local.txt"), "{list_res}");

    let search_res = &tool_msgs["call_search_wt"]["result"];
    assert_eq!(
        search_res["matches"].as_array().unwrap().len(),
        0,
        "search_code must execute cleanly with zero matches rather than FORBIDDEN_TOOL: {search_res}"
    );

    let read_res = &tool_msgs["call_read_local"]["result"];
    assert_eq!(
        read_res["error"]["code"].as_str(),
        Some("EXCLUDED_CONTENT"),
        "read_file on rm --cached disk file under --no-untracked must return EXCLUDED_CONTENT: {read_res}"
    );

    server.abort();
}
