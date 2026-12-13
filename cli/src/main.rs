use clap::{Parser, Subcommand};
use collate_cli::{
    cmd_hook::{HookArgs, run_hook},
    cmd_integrate::{
        DoctorArgs, IntegrateArgs, UninstallArgs, run_doctor, run_integrate, run_uninstall,
    },
    cmd_mcp::{McpArgs, run_mcp},
    cmd_review::{ReviewArgs, run_review},
    cmd_trust::{TrustArgs, run_trust},
};
use std::process::ExitCode;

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

#[tokio::main]
async fn main() -> ExitCode {
    init_logging();
    let cli = Cli::parse();
    let code = match cli.command {
        Commands::Review(args) => run_review(args).await,
        Commands::Trust(args) => run_trust(args).await,
        Commands::Hook(args) => run_hook(args).await,
        Commands::Mcp(args) => run_mcp(args).await,
        Commands::Integrate(args) => run_integrate(args).await,
        Commands::Uninstall(args) => run_uninstall(args).await,
        Commands::Doctor(args) => run_doctor(args).await,
    };
    ExitCode::from(code.clamp(0, 255) as u8)
}
