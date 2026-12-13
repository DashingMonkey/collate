use collate_core::error::AppError;
use serde_json::Value;
use std::sync::{OnceLock, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locale {
    ZhCn,
    En,
}

impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiLanguagePref {
    Ui,
    ZhCn,
    En,
}

struct LocaleBundles {
    zh_desktop: Value,
    zh_errors: Value,
    en_desktop: Value,
    en_errors: Value,
}

fn bundles() -> &'static LocaleBundles {
    static BUNDLES: OnceLock<LocaleBundles> = OnceLock::new();
    BUNDLES.get_or_init(|| LocaleBundles {
        zh_desktop: serde_json::from_str(include_str!(
            "../../shared/i18n/locales/zh-CN/desktop.json"
        ))
        .expect("valid zh-CN desktop.json"),
        zh_errors: serde_json::from_str(include_str!(
            "../../shared/i18n/locales/zh-CN/errors.json"
        ))
        .expect("valid zh-CN errors.json"),
        en_desktop: serde_json::from_str(include_str!("../../shared/i18n/locales/en/desktop.json"))
            .expect("valid en desktop.json"),
        en_errors: serde_json::from_str(include_str!("../../shared/i18n/locales/en/errors.json"))
            .expect("valid en errors.json"),
    })
}

fn locale_state() -> &'static RwLock<(Locale, AiLanguagePref)> {
    static STATE: OnceLock<RwLock<(Locale, AiLanguagePref)>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new((Locale::ZhCn, AiLanguagePref::Ui)))
}

pub fn normalize_locale(raw: &str) -> Option<Locale> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("en") {
        Some(Locale::En)
    } else if lower.starts_with("zh") {
        Some(Locale::ZhCn)
    } else {
        None
    }
}

pub fn resolve_system_locale() -> Locale {
    if let Ok(override_env) = std::env::var("COLLATE_LOCALE")
        && let Some(loc) = normalize_locale(&override_env)
    {
        return loc;
    }
    if let Some(sys) = sys_locale::get_locale()
        && let Some(loc) = normalize_locale(&sys)
    {
        return loc;
    }
    // 未识别语种（如日/法/德等）与 shared/i18n 保持一致，统一回退英语。
    Locale::En
}

pub fn resolve_locale_preference(pref: Option<&str>, system: Locale) -> Locale {
    match pref {
        Some("zh-CN") => Locale::ZhCn,
        Some("en") => Locale::En,
        _ => system,
    }
}

pub fn parse_ai_language_preference(raw: Option<&str>) -> AiLanguagePref {
    match raw {
        Some("zh-CN") => AiLanguagePref::ZhCn,
        Some("en") => AiLanguagePref::En,
        _ => AiLanguagePref::Ui,
    }
}

pub fn set_desktop_locale(locale: Locale, ai_pref: AiLanguagePref) {
    if let Ok(mut guard) = locale_state().write() {
        *guard = (locale, ai_pref);
    }
}

pub fn current_locale() -> Locale {
    locale_state().read().map(|g| g.0).unwrap_or(Locale::ZhCn)
}

pub fn current_ai_locale() -> Locale {
    locale_state()
        .read()
        .map(|g| match g.1 {
            AiLanguagePref::Ui => g.0,
            AiLanguagePref::ZhCn => Locale::ZhCn,
            AiLanguagePref::En => Locale::En,
        })
        .unwrap_or(Locale::ZhCn)
}

fn lookup<'a>(root: &'a Value, path: &str) -> Option<&'a str> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    cur.as_str()
}

pub fn t_for(locale: Locale, ns: &str, key: &str, params: &[(&str, &str)]) -> String {
    let b = bundles();
    let tree = match (locale, ns) {
        (Locale::ZhCn, "desktop") => &b.zh_desktop,
        (Locale::ZhCn, "errors") => &b.zh_errors,
        (Locale::En, "desktop") => &b.en_desktop,
        (Locale::En, "errors") => &b.en_errors,
        _ => &b.zh_desktop,
    };
    let (en_fallback, zh_fallback) = match ns {
        "errors" => (&b.en_errors, &b.zh_errors),
        _ => (&b.en_desktop, &b.zh_desktop),
    };
    let template = lookup(tree, key)
        .or_else(|| lookup(en_fallback, key))
        .or_else(|| lookup(zh_fallback, key))
        .unwrap_or(key);
    if params.is_empty() || !template.contains("{{") {
        return template.to_string();
    }
    // 单次扫描替换 `{{key}}`，避免参数值本身包含 `{{otherKey}}` 时触发二次插值。
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        if let Some(close) = after_open.find("}}") {
            let candidate_key = &after_open[..close];
            if let Some((_, val)) = params.iter().find(|(k, _)| *k == candidate_key) {
                out.push_str(val);
            } else {
                out.push_str(&rest[open..open + 2 + close + 2]);
            }
            rest = &after_open[close + 2..];
        } else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub fn desktop_t(key: &str) -> String {
    t_for(current_locale(), "desktop", key, &[])
}

pub fn desktop_t_params(key: &str, params: &[(&str, &str)]) -> String {
    t_for(current_locale(), "desktop", key, params)
}

pub fn ai_t(ns: &str, key: &str, params: &[(&str, &str)], locale: Locale) -> String {
    t_for(locale, ns, key, params)
}

pub fn error_t(key: &str, params: &[(&str, &str)]) -> String {
    t_for(current_locale(), "errors", key, params)
}

pub fn collate_error(code: &str, i18n_key: &str, params: &[(&'static str, &str)]) -> AppError {
    let message = error_t(i18n_key, params);
    let mut err = AppError::i18n(code, i18n_key, message);
    if !params.is_empty() {
        err = err.with_params(params.iter().map(|(k, v)| (*k, (*v).to_string())));
    }
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_shared_locale_bundles_and_interpolates_params() {
        assert_eq!(
            t_for(Locale::ZhCn, "desktop", "dialogs.addWorkspaceTitle", &[]),
            "添加工作空间"
        );
        assert_eq!(
            t_for(Locale::En, "desktop", "dialogs.addWorkspaceTitle", &[]),
            "Add Workspace"
        );
        let msg = t_for(
            Locale::En,
            "errors",
            "workspace.openDirFailed",
            &[("detail", "denied")],
        );
        assert!(msg.contains("denied"));
        // errors 命名空间查找失败不得误回退到 desktop 字典。
        assert_eq!(
            t_for(Locale::En, "errors", "dialogs.addWorkspaceTitle", &[]),
            "dialogs.addWorkspaceTitle"
        );
        // 单次扫描防二次替换：参数值中含另一个占位符字面量时不得再被展开。
        let interpolated = t_for(
            Locale::En,
            "desktop",
            "executor.rateLimitRetrying",
            &[("seconds", "{{attempt}}"), ("attempt", "9"), ("max", "3")],
        );
        assert!(interpolated.contains("{{attempt}}"), "{interpolated}");
        assert!(interpolated.contains("9/3"), "{interpolated}");
    }
}
