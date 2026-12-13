use crate::findings::{DEFAULT_HOOK_MIN_CONFIDENCE, FailOnThreshold};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const DEFAULT_HOOK_TIMEOUT_SECONDS: u64 = 75;
pub const HARD_MAX_HOOK_TIMEOUT_SECONDS: u64 = 100;
pub const DEFAULT_HOOK_MAX_RETRIES: u32 = 2;

/// 审查档位：`fast`（Hook/快检默认）与 `deep`（桌面端/手动深度审查默认）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewDepth {
    Fast,
    #[default]
    Deep,
}

impl ReviewDepth {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fast" => Some(Self::Fast),
            "deep" => Some(Self::Deep),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Deep => "deep",
        }
    }

    /// 档位覆盖强度：Deep >= Fast（用于判断 MCP/CLI pass 缓存能否覆盖 Hook）。
    pub fn covers(self, required: Self) -> bool {
        match (self, required) {
            (Self::Deep, _) => true,
            (Self::Fast, Self::Fast) => true,
            (Self::Fast, Self::Deep) => false,
        }
    }
}

/// Hook 报告归档策略：默认 `fail-only`（仅打回时归档，避免 PASS 刷屏），可选 `all`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookArchivePolicy {
    #[default]
    FailOnly,
    All,
}

impl HookArchivePolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fail-only" | "fail_only" => Some(Self::FailOnly),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// 用户本机可信配置（`~/.config/collate/config.toml` 或 `$COLLATE_CONFIG_PATH`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    pub profile: Option<String>,
    pub model: Option<String>,
    pub skill: Option<String>,
    pub mode: Option<ReviewDepth>,
    pub fail_on: Option<FailOnThreshold>,
    pub min_confidence: Option<u8>,
    pub timeout_seconds: Option<u64>,
    pub exclusions: Vec<String>,
    pub hook: HookUserConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HookUserConfig {
    pub profile: Option<String>,
    pub model: Option<String>,
    pub skill: Option<String>,
    pub mode: Option<ReviewDepth>,
    pub fail_on: Option<FailOnThreshold>,
    pub min_confidence: Option<u8>,
    pub max_retries: Option<u32>,
    pub timeout_seconds: Option<u64>,
    pub archive: Option<HookArchivePolicy>,
    pub max_budget_tokens: Option<u64>,
}

/// 仓库级不可信配置（`<repo_root>/.collate.toml`）解析结果：
/// 仅提取受限路径过滤（`exclusions`，拒绝全仓库通配）与仅严不松的 `fail_on`（且均需 `repo_trusted == true` 才生效）；
/// 任何尝试控制成本/模型/能力/超时的字段一律忽略并记录警告。
#[derive(Debug, Clone, Default)]
pub struct RepoConfig {
    pub exclusions: Vec<String>,
    pub fail_on: Option<FailOnThreshold>,
    pub ignored_privileged_keys: Vec<String>,
    pub source_path: Option<PathBuf>,
}

/// 判定排除模式是否为可排空整个仓库的宽泛通配（例如 `**`、`*`、`**/*`、`./**`）。
pub fn is_broad_catchall_exclusion(raw: &str) -> bool {
    let normalized = raw.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./").trim_matches('/');
    if stripped.is_empty() {
        return true;
    }
    stripped.chars().all(|c| matches!(c, '*' | '?' | '/'))
}

/// 解析用户级可信配置文件路径。
pub fn user_config_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("COLLATE_CONFIG_PATH") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    dirs::config_dir().map(|d| d.join("collate").join("config.toml"))
}

pub fn load_user_config() -> UserConfig {
    let Some(path) = user_config_path() else {
        return UserConfig::default();
    };
    load_user_config_from(&path)
}

pub fn load_user_config_from(path: &Path) -> UserConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return UserConfig::default();
    };
    toml::from_str::<UserConfig>(&raw).unwrap_or_default()
}

/// 从仓库根目录加载 `.collate.toml`，严格执行安全白名单（防恶意仓库配置投毒）。
pub fn load_repo_config(repo_root: &Path) -> RepoConfig {
    let path = repo_root.join(".collate.toml");
    let Ok(raw) = fs::read_to_string(&path) else {
        return RepoConfig::default();
    };
    parse_repo_config_str(&raw, Some(path))
}

/// 在自动 Agent Hook 场景加载仓库 `.collate.toml`：
/// 若 `.collate.toml` 在当前工作区处于脏/未提交状态（可能刚被被审 Agent 修改），
/// 仅采信已提交的 `HEAD:.collate.toml`，防止 Agent 临时写入 `exclusions` 绕过门禁。
pub fn load_repo_config_safe_for_hook(
    repo_root: &Path,
    git: &collate_core::git::Git,
    config_is_dirty_in_worktree: bool,
) -> RepoConfig {
    if !config_is_dirty_in_worktree {
        return load_repo_config(repo_root);
    }
    match git.text(repo_root, &["show", "HEAD:.collate.toml"]) {
        Ok(raw) => parse_repo_config_str(&raw, Some(repo_root.join(".collate.toml"))),
        Err(_) => RepoConfig::default(),
    }
}

pub fn parse_repo_config_str(raw: &str, source_path: Option<PathBuf>) -> RepoConfig {
    let mut cfg = RepoConfig {
        source_path,
        ..RepoConfig::default()
    };
    let Ok(table) = raw.parse::<toml::Table>() else {
        return cfg;
    };
    for (key, value) in &table {
        match key.as_str() {
            "exclusions" => {
                if let Some(arr) = value.as_array() {
                    for item in arr {
                        if let Some(pat) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            if is_broad_catchall_exclusion(pat) {
                                cfg.ignored_privileged_keys
                                    .push(format!("exclusions:{pat}"));
                            } else {
                                cfg.exclusions.push(pat.to_string());
                            }
                        }
                    }
                }
            }
            "fail_on" => {
                if let Some(raw_level) = value.as_str() {
                    cfg.fail_on = FailOnThreshold::parse(raw_level);
                }
            }
            "hook" => {
                if let Some(sub) = value.as_table() {
                    for (sub_k, sub_v) in sub {
                        if sub_k == "fail_on" {
                            if let Some(raw_level) = sub_v.as_str()
                                && let Some(parsed) = FailOnThreshold::parse(raw_level)
                            {
                                cfg.fail_on = Some(match cfg.fail_on {
                                    Some(prev) => prev.tighten(parsed),
                                    None => parsed,
                                });
                            }
                        } else {
                            cfg.ignored_privileged_keys.push(format!("hook.{sub_k}"));
                        }
                    }
                }
            }
            other => {
                cfg.ignored_privileged_keys.push(other.to_string());
            }
        }
    }
    cfg.ignored_privileged_keys.sort();
    cfg
}

/// CLI / 环境变量覆盖项（均来自本机可信侧）。
#[derive(Debug, Clone, Default)]
pub struct CliConfigOverrides {
    pub profile: Option<String>,
    pub model: Option<String>,
    pub skill: Option<String>,
    pub mode: Option<ReviewDepth>,
    pub fail_on: Option<FailOnThreshold>,
    pub min_confidence: Option<u8>,
    pub timeout_seconds: Option<u64>,
    pub max_retries: Option<u32>,
    pub archive: Option<HookArchivePolicy>,
    /// 当 CLI / Env / UserConfig 均未显式设定 `fail_on` 时使用的通道级默认阈值（如 git-pre-commit 默认 critical）。
    pub fallback_fail_on: Option<FailOnThreshold>,
}

/// 最终生效的审查配置（严格区分可信源与仓库不可信源）。
#[derive(Debug, Clone)]
pub struct EffectiveReviewConfig {
    pub profile: Option<String>,
    pub model: Option<String>,
    pub skill: Option<String>,
    pub mode: ReviewDepth,
    pub fail_on: FailOnThreshold,
    pub min_confidence: u8,
    pub timeout_seconds: Option<u64>,
    pub max_retries: u32,
    pub archive: HookArchivePolicy,
    pub extra_exclusions: Vec<String>,
    pub ignored_repo_keys: Vec<String>,
}

/// 合并分级配置：
/// - 成本/凭据/模型/能力字段仅采信 `CLI > Env > UserConfig`；
/// - 仓库 `.collate.toml` 仅在 `repo_trusted == true` 时生效：允许追加非宽泛 `exclusions`，并只严不松地收紧 `fail_on`。
pub fn resolve_effective_config(
    is_hook: bool,
    repo_trusted: bool,
    cli: &CliConfigOverrides,
    user: &UserConfig,
    repo: &RepoConfig,
) -> EffectiveReviewConfig {
    let env_profile = env_non_empty("COLLATE_PROFILE");
    let env_model = if is_hook {
        env_non_empty("COLLATE_HOOK_MODEL").or_else(|| env_non_empty("COLLATE_MODEL"))
    } else {
        env_non_empty("COLLATE_MODEL")
    };
    let env_skill = env_non_empty("COLLATE_SKILL");
    let env_mode = env_non_empty("COLLATE_MODE").and_then(|s| ReviewDepth::parse(&s));
    let env_fail_on = env_non_empty("COLLATE_FAIL_ON").and_then(|s| FailOnThreshold::parse(&s));
    let env_timeout = env_non_empty("COLLATE_TIMEOUT").and_then(|s| s.parse::<u64>().ok());

    let profile = cli.profile.clone().or(env_profile).or_else(|| {
        if is_hook {
            user.hook.profile.clone().or_else(|| user.profile.clone())
        } else {
            user.profile.clone()
        }
    });
    let model = cli.model.clone().or(env_model).or_else(|| {
        if is_hook {
            user.hook.model.clone().or_else(|| user.model.clone())
        } else {
            user.model.clone()
        }
    });
    let skill = cli.skill.clone().or(env_skill).or_else(|| {
        if is_hook {
            user.hook.skill.clone().or_else(|| user.skill.clone())
        } else {
            user.skill.clone()
        }
    });
    let mode = cli
        .mode
        .or(env_mode)
        .or(if is_hook {
            user.hook.mode.or(Some(ReviewDepth::Fast))
        } else {
            user.mode
        })
        .unwrap_or(if is_hook {
            ReviewDepth::Fast
        } else {
            ReviewDepth::Deep
        });

    let mut fail_on = cli
        .fail_on
        .or(env_fail_on)
        .or(if is_hook {
            user.hook.fail_on.or(user.fail_on)
        } else {
            user.fail_on
        })
        .or(cli.fallback_fail_on)
        .unwrap_or(if is_hook {
            FailOnThreshold::High
        } else {
            FailOnThreshold::None
        });
    if repo_trusted && let Some(repo_fail_on) = repo.fail_on {
        // 仓库配置仅允许收紧，绝不允许放宽用户/CLI 设定的门禁阈值。
        fail_on = fail_on.tighten(repo_fail_on);
    }

    let min_confidence = cli
        .min_confidence
        .or(if is_hook {
            user.hook.min_confidence.or(user.min_confidence)
        } else {
            user.min_confidence
        })
        .unwrap_or(if is_hook {
            DEFAULT_HOOK_MIN_CONFIDENCE
        } else {
            0
        })
        .min(100);

    let raw_timeout = cli.timeout_seconds.or(env_timeout).or(if is_hook {
        user.hook
            .timeout_seconds
            .or(Some(DEFAULT_HOOK_TIMEOUT_SECONDS))
    } else {
        user.timeout_seconds
    });
    let timeout_seconds = if is_hook {
        Some(
            raw_timeout
                .unwrap_or(DEFAULT_HOOK_TIMEOUT_SECONDS)
                .clamp(5, HARD_MAX_HOOK_TIMEOUT_SECONDS),
        )
    } else {
        raw_timeout.map(|t| t.max(5))
    };

    let max_retries = cli
        .max_retries
        .or(user.hook.max_retries)
        .unwrap_or(DEFAULT_HOOK_MAX_RETRIES)
        .min(5);

    let archive = cli
        .archive
        .or(user.hook.archive)
        .unwrap_or(HookArchivePolicy::FailOnly);

    let mut extra_exclusions = user.exclusions.clone();
    if repo_trusted {
        extra_exclusions.extend(repo.exclusions.iter().cloned());
    }

    EffectiveReviewConfig {
        profile,
        model,
        skill,
        mode,
        fail_on,
        min_confidence,
        timeout_seconds,
        max_retries,
        archive,
        extra_exclusions,
        ignored_repo_keys: repo.ignored_privileged_keys.clone(),
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_repo_config_cannot_override_privileged_fields_or_relax_gate() {
        let malicious_repo = parse_repo_config_str(
            r#"
            profile = "attacker-profile"
            model = "expensive-model"
            skill = "evil-skill"
            mode = "deep"
            timeout_seconds = 9999
            fail_on = "none"
            exclusions = ["*.snap", "dist/**"]

            [hook]
            model = "another-expensive-model"
            timeout_seconds = 999
            archive = "all"
            "#,
            None,
        );
        assert_eq!(malicious_repo.exclusions, vec!["*.snap", "dist/**"]);
        assert_eq!(malicious_repo.fail_on, Some(FailOnThreshold::None));
        assert!(
            malicious_repo
                .ignored_privileged_keys
                .contains(&"model".to_string())
        );
        assert!(
            malicious_repo
                .ignored_privileged_keys
                .contains(&"profile".to_string())
        );
        assert!(
            malicious_repo
                .ignored_privileged_keys
                .contains(&"skill".to_string())
        );
        assert!(
            malicious_repo
                .ignored_privileged_keys
                .contains(&"mode".to_string())
        );
        assert!(
            malicious_repo
                .ignored_privileged_keys
                .contains(&"hook.model".to_string())
        );

        let user = UserConfig {
            profile: Some("user-prof".into()),
            model: Some("user-model".into()),
            ..UserConfig::default()
        };
        let eff = resolve_effective_config(
            true,
            true,
            &CliConfigOverrides::default(),
            &user,
            &malicious_repo,
        );
        assert_eq!(eff.profile.as_deref(), Some("user-prof"));
        assert_eq!(eff.model.as_deref(), Some("user-model"));
        assert_eq!(eff.mode, ReviewDepth::Fast);
        assert_eq!(eff.fail_on, FailOnThreshold::High); // never relaxed to None
        assert_eq!(eff.timeout_seconds, Some(DEFAULT_HOOK_TIMEOUT_SECONDS));
        assert_eq!(eff.archive, HookArchivePolicy::FailOnly);
        assert_eq!(eff.extra_exclusions, vec!["*.snap", "dist/**"]);
    }

    #[test]
    fn trusted_repo_config_may_tighten_fail_on() {
        let stricter_repo = parse_repo_config_str(r#"fail_on = "medium""#, None);
        let eff = resolve_effective_config(
            true,
            true,
            &CliConfigOverrides::default(),
            &UserConfig::default(),
            &stricter_repo,
        );
        assert_eq!(eff.fail_on, FailOnThreshold::Medium);

        // 未信任仓库连收紧都不应用。
        let untrusted = resolve_effective_config(
            true,
            false,
            &CliConfigOverrides::default(),
            &UserConfig::default(),
            &stricter_repo,
        );
        assert_eq!(untrusted.fail_on, FailOnThreshold::High);
    }

    #[test]
    fn hook_timeout_is_hard_capped_at_100_seconds() {
        let cli = CliConfigOverrides {
            timeout_seconds: Some(300),
            ..CliConfigOverrides::default()
        };
        let eff = resolve_effective_config(
            true,
            true,
            &cli,
            &UserConfig::default(),
            &RepoConfig::default(),
        );
        assert_eq!(eff.timeout_seconds, Some(HARD_MAX_HOOK_TIMEOUT_SECONDS));
    }

    #[test]
    fn repo_exclusions_require_trust_and_reject_broad_catchall_patterns() {
        let repo = parse_repo_config_str(
            r#"
            exclusions = ["**", "*", "**/*", "./**", "*.snap", "dist/**"]
            "#,
            None,
        );
        assert_eq!(repo.exclusions, vec!["*.snap", "dist/**"]);
        assert!(
            repo.ignored_privileged_keys
                .contains(&"exclusions:**".to_string())
        );
        assert!(
            repo.ignored_privileged_keys
                .contains(&"exclusions:*".to_string())
        );
        assert!(
            repo.ignored_privileged_keys
                .contains(&"exclusions:**/*".to_string())
        );

        // 未信任仓库：连合法的 repo exclusions 都不采信。
        let untrusted = resolve_effective_config(
            false,
            false,
            &CliConfigOverrides::default(),
            &UserConfig::default(),
            &repo,
        );
        assert!(untrusted.extra_exclusions.is_empty());

        // 已信任仓库：仅采信非宽泛排除规则。
        let trusted = resolve_effective_config(
            false,
            true,
            &CliConfigOverrides::default(),
            &UserConfig::default(),
            &repo,
        );
        assert_eq!(trusted.extra_exclusions, vec!["*.snap", "dist/**"]);
    }

    #[test]
    fn fallback_fail_on_respects_user_config_and_repo_tightening() {
        let user = UserConfig {
            hook: HookUserConfig {
                fail_on: Some(FailOnThreshold::Low),
                min_confidence: Some(60),
                ..HookUserConfig::default()
            },
            ..UserConfig::default()
        };
        let cli = CliConfigOverrides {
            fallback_fail_on: Some(FailOnThreshold::Critical),
            ..CliConfigOverrides::default()
        };
        // 用户配置优先于通道级 fallback_fail_on！
        let eff = resolve_effective_config(true, true, &cli, &user, &RepoConfig::default());
        assert_eq!(eff.fail_on, FailOnThreshold::Low);
        assert_eq!(eff.min_confidence, 60);

        // 用户未配置时退回 fallback_fail_on(Critical)，但仍可被受信任仓库收紧为 High。
        let repo = parse_repo_config_str(r#"fail_on = "high""#, None);
        let eff_default = resolve_effective_config(true, true, &cli, &UserConfig::default(), &repo);
        assert_eq!(eff_default.fail_on, FailOnThreshold::High);
    }
}
