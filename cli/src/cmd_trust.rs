use crate::runtime::{CliRuntime, resolve_target_dir};
use clap::Args;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Debug, Args)]
pub struct TrustArgs {
    /// Repository path (defaults to current working directory)
    pub path: Option<PathBuf>,

    /// Revoke trust for the repository
    #[arg(long)]
    pub revoke: bool,

    /// List all trusted repositories
    #[arg(long)]
    pub list: bool,

    /// Output JSON instead of plain text
    #[arg(long)]
    pub json: bool,
}

pub async fn run_trust(args: TrustArgs) -> i32 {
    let runtime = match CliRuntime::open() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("collate trust: {}", e.message);
            return 3;
        }
    };

    if args.list {
        match runtime.core.call("trust.list", json!({})).await {
            Ok(list) => {
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into())
                    );
                } else {
                    let arr = list.as_array().map(Vec::as_slice).unwrap_or(&[]);
                    if arr.is_empty() {
                        println!("No trusted repositories configured.");
                    } else {
                        for item in arr {
                            let path = item["displayPath"].as_str().unwrap_or("");
                            let src = item["source"].as_str().unwrap_or("");
                            let at = item["createdAt"].as_str().unwrap_or("");
                            println!("{path}\t({src}, {at})");
                        }
                    }
                }
                return 0;
            }
            Err(e) => {
                eprintln!("collate trust --list failed: {}", e.message);
                return 3;
            }
        }
    }

    let target = resolve_target_dir(args.path.as_deref());
    let info = match runtime.probe_git_repo(&target) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("collate trust: {} ({})", e.message, target.display());
            return 2;
        }
    };

    if args.revoke {
        match runtime
            .core
            .call(
                "trust.revoke",
                json!({ "commonDirIdentity": info.common_dir_identity }),
            )
            .await
        {
            Ok(res) => {
                let revoked = res["revoked"].as_bool().unwrap_or(false);
                if args.json {
                    println!(
                        "{}",
                        json!({
                            "revoked": revoked,
                            "displayPath": info.display_root,
                            "commonDirIdentity": info.common_dir_identity,
                        })
                    );
                } else if revoked {
                    println!("Revoked trust for {}", info.display_root);
                } else {
                    println!("Repository was not trusted: {}", info.display_root);
                }
                0
            }
            Err(e) => {
                eprintln!("collate trust --revoke failed: {}", e.message);
                3
            }
        }
    } else {
        match runtime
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
        {
            Ok(entry) => {
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&entry).unwrap_or_else(|_| "{}".into())
                    );
                } else {
                    println!(
                        "Trusted {} for automatic Agent Hook reviews.",
                        info.display_root
                    );
                }
                0
            }
            Err(e) => {
                eprintln!("collate trust failed: {}", e.message);
                3
            }
        }
    }
}

pub async fn is_repo_trusted(runtime: &CliRuntime, common_dir_identity: &str) -> bool {
    runtime
        .core
        .call(
            "trust.check",
            json!({ "commonDirIdentity": common_dir_identity }),
        )
        .await
        .ok()
        .and_then(|v| v.get("trusted").and_then(Value::as_bool))
        .unwrap_or(false)
}
