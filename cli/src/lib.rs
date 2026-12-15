pub mod cmd_hook;
pub mod cmd_integrate;
pub mod cmd_mcp;
pub mod cmd_review;
pub mod cmd_trust;
pub mod format;
pub mod hook_state;
pub mod runtime;

use crate::{
    cmd_hook::{HookArgs, run_hook},
    cmd_integrate::{
        DoctorArgs, IntegrateArgs, UninstallArgs, run_doctor, run_integrate, run_uninstall,
    },
    cmd_mcp::{McpArgs, run_mcp},
    cmd_review::{ReviewArgs, run_review},
    cmd_trust::{TrustArgs, run_trust},
};
use clap::{Parser, Subcommand};
use std::{ffi::OsString, io::Write, process::ExitCode};

#[derive(Debug, Parser)]
#[command(
    name = "collate",
    version,
    about = "Collate headless CLI, AI Agent Hooks, and MCP server"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run a headless code review on uncommitted, staged, commit, or branch-range changes
    Review(ReviewArgs),
    /// Manage repository trust authorization for automatic Agent Hook reviews
    Trust(TrustArgs),
    /// Agent and Git lifecycle hook adapters (Claude Code, Cursor, Git)
    Hook(HookArgs),
    /// Start Collate MCP server over stdio
    Mcp(McpArgs),
    /// Configure hooks / MCP integration for claude-code, cursor, codex, or git-hooks
    Integrate(IntegrateArgs),
    /// Remove Collate integration entries from claude-code, cursor, codex, or git-hooks
    Uninstall(UninstallArgs),
    /// Run 8-point diagnostics for CLI, GUI PATH, SQLite schema, Git, credentials, and integrations
    Doctor(DoctorArgs),
}

/// 环境变量开关：置为 `1` 或 `true` 时，桌面主程序强制走无头 CLI 分支（供 Windows `collate.cmd` 垫片使用）。
pub const FORCE_CLI_ENV: &str = "COLLATE_FORCE_CLI";

fn is_os_gui_launch_arg(args: &[OsString]) -> bool {
    args.get(1)
        .and_then(|s| s.to_str())
        .is_some_and(|first| first.starts_with("-psn_"))
}

fn invoked_as_cli_alias(arg0: Option<&OsString>) -> bool {
    let Some(raw) = arg0.and_then(|s| s.to_str()) else {
        return false;
    };
    let name = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    matches!(name, "collate" | "collate.exe")
}

fn is_force_cli_env_set() -> bool {
    std::env::var_os(FORCE_CLI_ENV).is_some_and(|v| {
        let s = v.to_string_lossy();
        s == "1" || s.eq_ignore_ascii_case("true")
    })
}

fn should_dispatch_cli_with_force(args: &[OsString], force_cli: bool) -> bool {
    // 绝不拦截 macOS LaunchServices 注入的 `-psn_*` 桌面启动参数。
    if is_os_gui_launch_arg(args) {
        return false;
    }
    // 当通过小写 `collate` / `collate.exe` 别名（如 ~/.local/bin/collate 软链）或 Windows `collate.cmd` 垫片调用时，
    // 即使无参数或拼错子命令也必须直接进入 CLI 分支交给 clap 输出 usage/错误，而不能误弹桌面 GUI。
    if force_cli || invoked_as_cli_alias(args.first()) {
        return true;
    }
    let Some(first) = args.get(1).and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        first,
        "review"
            | "trust"
            | "hook"
            | "mcp"
            | "integrate"
            | "uninstall"
            | "doctor"
            | "help"
            | "-h"
            | "--help"
            | "-V"
            | "--version"
    )
}

/// 判断桌面主程序（`Collate` / `Collate.exe`）收到启动参数时是否应直接进入无头 CLI/MCP/Hook 分支，
/// 而不启动 Tauri GUI 与单实例插件。
/// 结合 `args[0]` 小写别名、`COLLATE_FORCE_CLI` 垫片标记与显式子命令白名单，同时放行 macOS `-psn_*` 等 GUI 启动参数。
pub fn should_dispatch_cli(args: &[OsString]) -> bool {
    should_dispatch_cli_with_force(args, is_force_cli_env_set())
}

/// 判断当前 CLI 调用是否运行在严格 stdio 协议管道模式（MCP JSON-RPC 或 Claude/Cursor JSON Hook）。
/// 在 Windows GUI 子系统单文件模式下，此类调用绝不能附加父进程控制台，必须保持重定向管道原样。
pub fn is_stdio_protocol_invocation(args: &[OsString]) -> bool {
    let Some(first) = args.get(1).and_then(|s| s.to_str()) else {
        return false;
    };
    if args
        .iter()
        .skip(2)
        .any(|a| a.to_str().is_some_and(|s| matches!(s, "-h" | "--help")))
    {
        return false;
    }
    match first {
        "mcp" => true,
        "hook" => args
            .get(2)
            .and_then(|s| s.to_str())
            .is_some_and(|sub| sub.starts_with("claude-") || sub.starts_with("cursor-")),
        _ => false,
    }
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    // 严禁向 stdout 写入任何日志，保证 --format json 与 MCP stdio 通道绝对纯净。
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init();
}

/// 同步入口，供独立 `collate` 二进制与内嵌 CLI 的桌面端 `Collate` 单文件共用。
pub fn run_cli_from_args<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    init_logging();
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            return ExitCode::from(err.exit_code().clamp(0, 255) as u8);
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("collate: failed to initialize async runtime: {e}");
            let _ = std::io::stderr().flush();
            return ExitCode::from(2);
        }
    };

    let code = rt.block_on(async move {
        match cli.command {
            Commands::Review(args) => run_review(args).await,
            Commands::Trust(args) => run_trust(args).await,
            Commands::Hook(args) => run_hook(args).await,
            Commands::Mcp(args) => run_mcp(args).await,
            Commands::Integrate(args) => run_integrate(args).await,
            Commands::Uninstall(args) => run_uninstall(args).await,
            Commands::Doctor(args) => run_doctor(args).await,
        }
    });

    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    ExitCode::from(code.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn should_dispatch_cli_matches_known_commands_and_ignores_gui_args() {
        for cmd in [
            "review",
            "trust",
            "hook",
            "mcp",
            "integrate",
            "uninstall",
            "doctor",
            "help",
            "-h",
            "--help",
            "-V",
            "--version",
        ] {
            assert!(
                should_dispatch_cli_with_force(&os_args(&["Collate.exe", cmd]), false),
                "expected CLI dispatch for `{cmd}`"
            );
        }

        // 以桌面程序名 `Collate` / `Collate.exe` 直接启动且无已知 CLI 子命令时，必须继续走 GUI。
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["Collate.exe"]),
            false
        ));
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["C:\\Users\\Alice\\Downloads\\Collate.exe"]),
            false
        ));
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["Collate", "-psn_0_12345"]),
            false
        ));
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["Collate.exe", "C:\\work\\repo"]),
            false
        ));
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["Collate.exe", "--unknown-gui-flag"]),
            false
        ));

        // 通过小写 CLI 别名（如 ~/.local/bin/collate 软链或 collate.exe）调用时，
        // 即使无参数或拼错子命令也必须走 CLI 分支交给 clap 报 usage/错误，绝不误弹 GUI。
        assert!(should_dispatch_cli_with_force(
            &os_args(&["collate"]),
            false
        ));
        assert!(should_dispatch_cli_with_force(
            &os_args(&["/Users/alice/.local/bin/collate"]),
            false
        ));
        assert!(should_dispatch_cli_with_force(
            &os_args(&["/Users/alice/.local/bin/collate", "revie"]),
            false
        ));
        assert!(should_dispatch_cli_with_force(
            &os_args(&["C:\\Users\\Alice\\bin\\collate.exe"]),
            false
        ));
        assert!(should_dispatch_cli_with_force(
            &os_args(&["C:\\Users\\Alice\\bin\\collate.exe", "revie"]),
            false
        ));

        // Windows `collate.cmd` 垫片通过 COLLATE_FORCE_CLI=1 强制走 CLI（即使 args[0] 为 Collate.exe）。
        assert!(should_dispatch_cli_with_force(
            &os_args(&["C:\\Users\\Alice\\Downloads\\Collate.exe"]),
            true
        ));
        assert!(should_dispatch_cli_with_force(
            &os_args(&["C:\\Users\\Alice\\Downloads\\Collate.exe", "revie"]),
            true
        ));

        // macOS LaunchServices `-psn_*` 参数始终放行给 GUI。
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["collate", "-psn_0_12345"]),
            false
        ));
        assert!(!should_dispatch_cli_with_force(
            &os_args(&["Collate", "-psn_0_12345"]),
            true
        ));
    }

    #[test]
    fn stdio_protocol_detection_protects_mcp_and_agent_hooks_only() {
        assert!(is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "mcp"
        ])));
        assert!(is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "mcp",
            "--allowed-root",
            "D:\\work"
        ])));
        assert!(is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "hook",
            "claude-stop"
        ])));
        assert!(is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "hook",
            "claude-pre-tool"
        ])));
        assert!(is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "hook",
            "cursor-post-edit"
        ])));

        // Help flags and interactive/Git commands remain eligible for parent console attachment.
        assert!(!is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "mcp",
            "--help"
        ])));
        assert!(!is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "hook",
            "claude-stop",
            "-h"
        ])));
        assert!(!is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "hook",
            "git-pre-commit"
        ])));
        assert!(!is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "review"
        ])));
        assert!(!is_stdio_protocol_invocation(&os_args(&[
            "Collate.exe",
            "doctor"
        ])));
    }

    #[test]
    fn run_cli_from_args_handles_help_version_and_parse_errors() {
        assert_eq!(
            run_cli_from_args(os_args(&["Collate.exe", "--version"])),
            ExitCode::SUCCESS
        );
        assert_eq!(
            run_cli_from_args(os_args(&["Collate.exe", "--help"])),
            ExitCode::SUCCESS
        );
        assert_eq!(
            run_cli_from_args(os_args(&["Collate.exe", "review", "--nonexistent-flag"])),
            ExitCode::from(2)
        );
    }
}
