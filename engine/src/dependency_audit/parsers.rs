use super::{LockfileParseResult, ParsedDependency, lockfile_basename};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use url::Url;

const PUBLIC_NPM_HOSTS: &[&str] = &[
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "registry.npmmirror.com",
    "registry.npm.taobao.org",
    "r.cnpmjs.org",
];

const PUBLIC_PYPI_HOSTS: &[&str] = &[
    "pypi.org",
    "files.pythonhosted.org",
    "pypi.python.org",
    "download.pytorch.org",
    "pypi.tuna.tsinghua.edu.cn",
    "mirrors.aliyun.com",
    "mirrors.cloud.tencent.com",
    "pypi.mirrors.ustc.edu.cn",
];

const PRIVATE_HOST_SUFFIXES: &[&str] = &[
    ".local",
    ".localhost",
    ".internal",
    ".corp",
    ".lan",
    ".home",
    ".intra",
    ".private",
    ".localdomain",
];

fn is_public_host(raw_url: &str, allowed_hosts: &[&str]) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "https" | "http") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    allowed_hosts.contains(&lower.as_str())
}

fn is_probably_private_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "localhost" || !lower.contains('.') {
        return true;
    }
    if lower.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    PRIVATE_HOST_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

pub(super) fn is_valid_version(v: &str) -> bool {
    let t = v.trim();
    !t.is_empty() && t.len() <= 128 && !t.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn is_valid_package_name(name: &str) -> bool {
    let t = name.trim();
    !t.is_empty() && t.len() <= 214 && !t.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn parse_lockfile(path: &str, content: &str) -> LockfileParseResult {
    match lockfile_basename(path) {
        "package-lock.json" => parse_package_lock_json(content),
        "pnpm-lock.yaml" => parse_pnpm_lock_yaml(content),
        "yarn.lock" => parse_yarn_lock(content),
        "Cargo.lock" => parse_cargo_lock(content),
        "go.sum" => parse_go_sum(content),
        "requirements.txt" => parse_requirements_txt(content),
        "uv.lock" => parse_uv_lock(content),
        "poetry.lock" => parse_poetry_lock(content),
        _ => LockfileParseResult::default(),
    }
}

fn extract_npm_name_from_lock_key(key: &str) -> Option<String> {
    let idx = key.rfind("node_modules/")?;
    let name = &key[idx + "node_modules/".len()..];
    is_valid_package_name(name).then(|| name.to_string())
}

fn parse_package_lock_json(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let parsed: Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(e) => {
            out.parse_error = Some(format!("Invalid JSON: {e}"));
            return out;
        }
    };

    let mut seen: HashMap<(String, String), bool> = HashMap::new();
    if let Some(packages) = parsed.get("packages").and_then(Value::as_object) {
        for (key, entry) in packages {
            if key.is_empty() {
                continue;
            }
            let Some(obj) = entry.as_object() else {
                continue;
            };
            if obj.get("link").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(version) = obj.get("version").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if !is_valid_version(version) {
                continue;
            }
            if let Some(resolved) = obj.get("resolved").and_then(Value::as_str) {
                if !is_public_host(resolved, PUBLIC_NPM_HOSTS) {
                    out.skipped_private += 1;
                    continue;
                }
            } else if obj.get("inBundle").and_then(Value::as_bool) != Some(true) {
                // Local workspace / non-registry entry without resolved tarball URL
                out.skipped_private += 1;
                continue;
            }
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_package_name(s))
                .map(String::from)
                .or_else(|| extract_npm_name_from_lock_key(key));
            let Some(name) = name else {
                continue;
            };
            let dev = obj.get("dev").and_then(Value::as_bool).unwrap_or(false)
                || obj
                    .get("devOptional")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let k = (name, version.to_string());
            seen.entry(k)
                .and_modify(|prev_dev| *prev_dev = *prev_dev && dev)
                .or_insert(dev);
        }
    } else if let Some(deps) = parsed.get("dependencies").and_then(Value::as_object) {
        fn parse_npm_alias_version(raw: &str) -> Option<(String, String)> {
            let rest = raw.strip_prefix("npm:")?;
            let at = rest.rfind('@')?;
            if at == 0 {
                return None;
            }
            let real_name = rest[..at].trim();
            let real_version = rest[at + 1..].trim();
            if is_valid_package_name(real_name) && is_valid_version(real_version) {
                Some((real_name.to_string(), real_version.to_string()))
            } else {
                None
            }
        }

        fn walk_v1(
            deps: &serde_json::Map<String, Value>,
            seen: &mut HashMap<(String, String), bool>,
            skipped_private: &mut usize,
        ) {
            for (name, val) in deps {
                let Some(obj) = val.as_object() else {
                    continue;
                };
                if let Some(version) = obj.get("version").and_then(Value::as_str).map(str::trim)
                    && is_valid_package_name(name)
                    && !version.is_empty()
                {
                    let is_bundled = obj.get("bundled").and_then(Value::as_bool) == Some(true)
                        || obj.get("inBundle").and_then(Value::as_bool) == Some(true);
                    if version.starts_with("file:")
                        || version.starts_with("git+")
                        || version.starts_with("github:")
                        || version.contains("://")
                    {
                        *skipped_private += 1;
                    } else {
                        let resolved_entry = if version.starts_with("npm:") {
                            parse_npm_alias_version(version)
                        } else if is_valid_version(version) {
                            Some((name.clone(), version.to_string()))
                        } else {
                            None
                        };
                        if let Some((pkg_name, pkg_version)) = resolved_entry {
                            if let Some(resolved) = obj.get("resolved").and_then(Value::as_str) {
                                if !is_public_host(resolved, PUBLIC_NPM_HOSTS) {
                                    *skipped_private += 1;
                                } else {
                                    let dev =
                                        obj.get("dev").and_then(Value::as_bool).unwrap_or(false);
                                    let k = (pkg_name, pkg_version);
                                    seen.entry(k)
                                        .and_modify(|prev_dev| *prev_dev = *prev_dev && dev)
                                        .or_insert(dev);
                                }
                            } else if is_bundled {
                                let dev = obj.get("dev").and_then(Value::as_bool).unwrap_or(false);
                                let k = (pkg_name, pkg_version);
                                seen.entry(k)
                                    .and_modify(|prev_dev| *prev_dev = *prev_dev && dev)
                                    .or_insert(dev);
                            } else {
                                // Missing `resolved` on a non-bundled entry indicates a local/workspace
                                // or non-registry dependency; skip locally to match v2/v3 privacy rules.
                                *skipped_private += 1;
                            }
                        }
                    }
                }
                if let Some(nested) = obj.get("dependencies").and_then(Value::as_object) {
                    walk_v1(nested, seen, skipped_private);
                }
            }
        }
        walk_v1(deps, &mut seen, &mut out.skipped_private);
    }

    for ((name, version), dev) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "npm".to_string(),
            name,
            version,
            dev,
        });
    }
    out
}

fn parse_pnpm_package_key(raw_key: &str) -> Option<(String, String)> {
    let trimmed = raw_key
        .trim()
        .trim_end_matches(':')
        .trim()
        .trim_matches('\'')
        .trim_matches('"');
    let without_slash = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if without_slash.is_empty()
        || without_slash.starts_with("file:")
        || without_slash.starts_with("link:")
        || without_slash.starts_with("workspace:")
        || without_slash.starts_with("git+")
        || without_slash.contains("://")
    {
        return None;
    }

    // Strip parenthesized peer-dep suffix first (npm package names & semver never contain '(').
    let base = without_slash.split('(').next().unwrap_or(without_slash);

    // Split package name and version segment without touching underscores inside package names
    // (e.g. `lodash_es@4.17.21`, `@scope/my_pkg@1.0.0`, `/@scope/my_pkg/1.0.0_react@18.0.0`).
    let search_start = if base.starts_with('@') {
        base.find('/')? + 1
    } else {
        0
    };
    let rel_sep = base[search_start..].find(['@', '/'])?;
    let sep_idx = search_start + rel_sep;
    if sep_idx == search_start {
        return None;
    }
    let name = &base[..sep_idx];
    let raw_version = &base[sep_idx + 1..];
    // Only strip `_peer@ver` suffix from the version segment.
    let version = raw_version.split('_').next().unwrap_or(raw_version);
    if version.contains(['/', '@', ':'])
        || !version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || !version.contains('.')
    {
        return None;
    }
    if is_valid_package_name(name) && is_valid_version(version) {
        Some((name.to_string(), version.to_string()))
    } else {
        None
    }
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('\'') && s.ends_with('\'')) || (s.starts_with('"') && s.ends_with('"')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn resolve_pnpm_snapshot_ref(dep_name: &str, raw_ver: &str) -> Option<String> {
    let ver = unquote_yaml_scalar(raw_ver);
    if ver.is_empty()
        || ver.starts_with("link:")
        || ver.starts_with("file:")
        || ver.starts_with("workspace:")
        || ver.starts_with("git+")
        || ver.contains("://")
    {
        return None;
    }
    if ver.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        let name = unquote_yaml_scalar(dep_name);
        if name.is_empty() {
            return None;
        }
        Some(format!("{name}@{ver}"))
    } else {
        let normalized = ver.strip_prefix('/').unwrap_or(ver);
        parse_pnpm_package_key(normalized).map(|_| normalized.to_string())
    }
}

fn collect_pnpm_reachable_packages(
    roots: &[String],
    edges: &HashMap<String, Vec<String>>,
) -> HashSet<(String, String)> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::with_capacity(roots.len());
    let mut pkgs: HashSet<(String, String)> = HashSet::new();
    for root in roots {
        if visited.insert(root.clone()) {
            stack.push(root.clone());
        }
    }
    while let Some(node) = stack.pop() {
        if let Some(pkg) = parse_pnpm_package_key(&node) {
            pkgs.insert(pkg);
        }
        if let Some(children) = edges.get(&node) {
            for child in children {
                if visited.insert(child.clone()) {
                    stack.push(child.clone());
                }
            }
        }
    }
    pkgs
}

fn parse_pnpm_lock_yaml(content: &str) -> LockfileParseResult {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Other,
        Importers,
        Packages,
        Snapshots,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DepKind {
        Other,
        Prod,
        Dev,
    }

    let mut out = LockfileParseResult::default();
    let mut section = Section::Other;
    let mut current: Option<(String, String, bool, bool)> = None; // (name, version, dev, is_private)
    let mut seen: HashMap<(String, String), bool> = HashMap::new();

    // pnpm v9 graph state (`importers:` + `snapshots:`) for accurate dev-dependency classification.
    let mut has_snapshots = false;
    let mut importer_dep_kind = DepKind::Other;
    let mut importer_dep_name: Option<String> = None;
    let mut prod_roots: Vec<String> = Vec::new();
    let mut dev_roots: Vec<String> = Vec::new();
    let mut current_snapshot: Option<String> = None;
    let mut snapshot_in_deps = false;
    let mut snapshot_edges: HashMap<String, Vec<String>> = HashMap::new();

    let flush = |cur: &mut Option<(String, String, bool, bool)>,
                 seen: &mut HashMap<(String, String), bool>,
                 skipped_private: &mut usize| {
        if let Some((name, version, dev, is_private)) = cur.take() {
            if is_private {
                *skipped_private += 1;
            } else {
                seen.entry((name, version))
                    .and_modify(|prev_dev| *prev_dev = *prev_dev && dev)
                    .or_insert(dev);
            }
        }
    };

    for raw_line in content.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            flush(&mut current, &mut seen, &mut out.skipped_private);
            importer_dep_kind = DepKind::Other;
            importer_dep_name = None;
            current_snapshot = None;
            snapshot_in_deps = false;
            section = match line {
                "importers:" => Section::Importers,
                "packages:" => Section::Packages,
                "snapshots:" => {
                    has_snapshots = true;
                    Section::Snapshots
                }
                _ => Section::Other,
            };
            continue;
        }
        match section {
            Section::Other => continue,
            Section::Importers => {
                let trimmed = line.trim();
                if indent == 2 {
                    importer_dep_kind = DepKind::Other;
                    importer_dep_name = None;
                } else if indent == 4 {
                    importer_dep_name = None;
                    importer_dep_kind = match trimmed {
                        "dependencies:" | "optionalDependencies:" => DepKind::Prod,
                        "devDependencies:" => DepKind::Dev,
                        _ => DepKind::Other,
                    };
                } else if indent == 6 && importer_dep_kind != DepKind::Other {
                    if let Some(raw_name) = trimmed.strip_suffix(':') {
                        let name = unquote_yaml_scalar(raw_name);
                        importer_dep_name = if name.is_empty() {
                            None
                        } else {
                            Some(name.to_string())
                        };
                    } else if let Some((raw_name, raw_ver)) = trimmed.split_once(':') {
                        importer_dep_name = None;
                        if let Some(snap_ref) = resolve_pnpm_snapshot_ref(raw_name, raw_ver) {
                            match importer_dep_kind {
                                DepKind::Prod => prod_roots.push(snap_ref),
                                DepKind::Dev => dev_roots.push(snap_ref),
                                DepKind::Other => {}
                            }
                        }
                    }
                } else if indent == 8
                    && importer_dep_kind != DepKind::Other
                    && let Some(ref dep_name) = importer_dep_name
                    && let Some(raw_ver) = trimmed.strip_prefix("version:")
                    && let Some(snap_ref) = resolve_pnpm_snapshot_ref(dep_name, raw_ver)
                {
                    match importer_dep_kind {
                        DepKind::Prod => prod_roots.push(snap_ref),
                        DepKind::Dev => dev_roots.push(snap_ref),
                        DepKind::Other => {}
                    }
                }
            }
            Section::Snapshots => {
                let trimmed = line.trim();
                if indent == 2 {
                    let key_part = trimmed.strip_suffix("{}").unwrap_or(trimmed).trim();
                    if let Some(raw_key) = key_part.strip_suffix(':') {
                        let unquoted = unquote_yaml_scalar(raw_key);
                        let normalized = unquoted.strip_prefix('/').unwrap_or(unquoted);
                        current_snapshot = if normalized.is_empty() {
                            None
                        } else {
                            Some(normalized.to_string())
                        };
                    } else {
                        current_snapshot = None;
                    }
                    snapshot_in_deps = false;
                } else if indent == 4 {
                    snapshot_in_deps = matches!(trimmed, "dependencies:" | "optionalDependencies:");
                } else if indent == 6
                    && snapshot_in_deps
                    && let Some(ref parent) = current_snapshot
                    && let Some((raw_child, raw_ver)) = trimmed.split_once(':')
                    && let Some(target) = resolve_pnpm_snapshot_ref(raw_child, raw_ver)
                {
                    snapshot_edges
                        .entry(parent.clone())
                        .or_default()
                        .push(target);
                }
            }
            Section::Packages => {
                if indent == 2 && line.ends_with(':') {
                    flush(&mut current, &mut seen, &mut out.skipped_private);
                    let key_text = line.trim();
                    if key_text.contains("file:")
                        || key_text.contains("link:")
                        || key_text.contains("workspace:")
                        || key_text.contains("git+")
                        || key_text.contains("://")
                    {
                        out.skipped_private += 1;
                        continue;
                    }
                    if let Some((name, version)) = parse_pnpm_package_key(key_text) {
                        current = Some((name, version, false, false));
                    } else if !unquote_yaml_scalar(key_text.trim_end_matches(':')).is_empty() {
                        // Custom/private registry key prefix or non-semver package entry.
                        out.skipped_private += 1;
                    }
                    continue;
                }
                if let Some((_, _, ref mut dev, ref mut is_private)) = current {
                    let trimmed = line.trim();
                    if trimmed == "dev: true" {
                        *dev = true;
                    } else if let Some(rest) = trimmed.strip_prefix("tarball:") {
                        let tarball = unquote_yaml_scalar(rest);
                        if !is_public_host(tarball, PUBLIC_NPM_HOSTS) {
                            *is_private = true;
                        }
                    } else if let Some(idx) = trimmed.find("tarball:") {
                        let after = trimmed[idx + "tarball:".len()..].trim();
                        let tarball =
                            unquote_yaml_scalar(after.split([',', '}']).next().unwrap_or(after));
                        if !is_public_host(tarball, PUBLIC_NPM_HOSTS) {
                            *is_private = true;
                        }
                    } else if trimmed.starts_with("directory:")
                        || trimmed.contains("type: directory")
                        || trimmed.contains("type: git")
                    {
                        *is_private = true;
                    }
                }
            }
        }
    }
    flush(&mut current, &mut seen, &mut out.skipped_private);

    if has_snapshots && (!prod_roots.is_empty() || !dev_roots.is_empty()) {
        let prod_pkgs = collect_pnpm_reachable_packages(&prod_roots, &snapshot_edges);
        let dev_pkgs = collect_pnpm_reachable_packages(&dev_roots, &snapshot_edges);
        for (pkg_key, is_dev) in &mut seen {
            if !*is_dev && !prod_pkgs.contains(pkg_key) && dev_pkgs.contains(pkg_key) {
                *is_dev = true;
            }
        }
    }

    for ((name, version), dev) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "npm".to_string(),
            name,
            version,
            dev,
        });
    }
    out
}

fn extract_yarn_package_name(header: &str) -> Option<(String, bool)> {
    let first = header
        .split(',')
        .next()?
        .trim()
        .trim_end_matches(':')
        .trim();
    let unquoted = first.trim_matches('"').trim_matches('\'');
    if unquoted.is_empty() {
        return None;
    }
    let is_private_proto = unquoted.contains("@workspace:")
        || unquoted.contains("@portal:")
        || unquoted.contains("@link:")
        || unquoted.contains("@file:")
        || unquoted.contains("@patch:")
        || unquoted.contains("://");
    // Handle `@scope/pkg@npm:^1.0.0`, `pkg@^1.0.0`, and aliases like
    // `my-alias@npm:lodash@^4.17.20` or `my-alias@npm:@scope/pkg@^1.0.0`
    let search_from = usize::from(unquoted.starts_with('@'));
    let rel_at = unquoted[search_from..].find('@')?;
    let declared_name = &unquoted[..search_from + rel_at];
    let spec = &unquoted[search_from + rel_at + 1..];
    let resolved_name = if let Some(npm_spec) = spec.strip_prefix("npm:") {
        let alias_from = usize::from(npm_spec.starts_with('@'));
        if let Some(alias_at) = npm_spec[alias_from..].find('@')
            && alias_at > 0
        {
            &npm_spec[..alias_from + alias_at]
        } else {
            declared_name
        }
    } else {
        declared_name
    };
    is_valid_package_name(resolved_name).then(|| (resolved_name.to_string(), is_private_proto))
}

fn parse_yarn_lock(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let mut cur_name: Option<String> = None;
    let mut cur_version: Option<String> = None;
    let mut cur_private = false;

    let flush = |name: &mut Option<String>,
                 version: &mut Option<String>,
                 is_private: &mut bool,
                 seen: &mut HashSet<(String, String)>,
                 skipped_private: &mut usize| {
        if let (Some(n), Some(v)) = (name.take(), version.take()) {
            if *is_private {
                *skipped_private += 1;
            } else {
                seen.insert((n, v));
            }
        }
        *is_private = false;
    };

    for raw_line in content.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.trim_start().starts_with('#') {
            if line.is_empty() {
                flush(
                    &mut cur_name,
                    &mut cur_version,
                    &mut cur_private,
                    &mut seen,
                    &mut out.skipped_private,
                );
            }
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            flush(
                &mut cur_name,
                &mut cur_version,
                &mut cur_private,
                &mut seen,
                &mut out.skipped_private,
            );
            if line == "__metadata:" {
                continue;
            }
            if let Some((name, is_priv)) = extract_yarn_package_name(line) {
                cur_name = Some(name);
                cur_private = is_priv;
            }
            continue;
        }
        if cur_name.is_none() {
            continue;
        }
        // Yarn v1 and Berry package-level fields (`version`, `resolved`, `resolution`)
        // live at indent 2; deeper lines belong to nested blocks (`dependencies:`,
        // `optionalDependencies:`, etc.) where a child package named `version` /
        // `resolved` / `resolution` must not overwrite the parent package's fields.
        if indent != 2 {
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("version:")
            .or_else(|| trimmed.strip_prefix("version "))
        {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if is_valid_version(v) {
                cur_version = Some(v.to_string());
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("resolved:")
            .or_else(|| trimmed.strip_prefix("resolved "))
        {
            let url = rest.trim().trim_matches('"').trim_matches('\'');
            if !is_public_host(url, PUBLIC_NPM_HOSTS) {
                cur_private = true;
            }
        } else if let Some(rest) = trimmed.strip_prefix("resolution:") {
            let res = rest.trim().trim_matches('"').trim_matches('\'');
            if res.contains("@workspace:")
                || res.contains("@portal:")
                || res.contains("@link:")
                || res.contains("@file:")
                || res.contains("@patch:")
                || res.contains("git+")
                || res.contains("://")
            {
                cur_private = true;
            } else if res.contains("@npm:")
                && let Some((resolved_name, false)) = extract_yarn_package_name(res)
            {
                // Yarn Berry `resolution: "lodash@npm:4.17.21"` always carries the canonical package name.
                cur_name = Some(resolved_name);
            }
        }
    }
    flush(
        &mut cur_name,
        &mut cur_version,
        &mut cur_private,
        &mut seen,
        &mut out.skipped_private,
    );

    for (name, version) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "npm".to_string(),
            name,
            version,
            dev: false,
        });
    }
    out
}

fn parse_cargo_lock(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let parsed: toml::Value = match toml::from_str(content) {
        Ok(v) => v,
        Err(e) => {
            out.parse_error = Some(format!("Invalid TOML: {e}"));
            return out;
        }
    };
    let Some(packages) = parsed.get("package").and_then(toml::Value::as_array) else {
        return out;
    };
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(toml::Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(version) = pkg
            .get("version")
            .and_then(toml::Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        if !is_valid_package_name(name) || !is_valid_version(version) {
            continue;
        }
        let source = pkg
            .get("source")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let is_crates_io = source
            .starts_with("registry+https://github.com/rust-lang/crates.io-index")
            || source.starts_with("sparse+https://index.crates.io/");
        if !is_crates_io {
            out.skipped_private += 1;
            continue;
        }
        seen.insert((name.to_string(), version.to_string()));
    }
    for (name, version) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "crates.io".to_string(),
            name,
            version,
            dev: false,
        });
    }
    out
}

fn parse_go_sum(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut seen_private: HashSet<(String, String)> = HashSet::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(module) = parts.next() else {
            continue;
        };
        let Some(raw_ver) = parts.next() else {
            continue;
        };
        let ver_no_mod = raw_ver.strip_suffix("/go.mod").unwrap_or(raw_ver);
        let ver_clean = ver_no_mod.strip_prefix('v').unwrap_or(ver_no_mod);
        if !is_valid_package_name(module) || !is_valid_version(ver_clean) {
            continue;
        }
        let host = module.split('/').next().unwrap_or("");
        if is_probably_private_host(host) {
            if seen_private.insert((module.to_string(), ver_clean.to_string())) {
                out.skipped_private += 1;
            }
            continue;
        }
        seen.insert((module.to_string(), ver_clean.to_string()));
    }
    for (name, version) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "Go".to_string(),
            name,
            version,
            dev: false,
        });
    }
    out
}

fn requirements_option_line_uses_private_index(line: &str) -> bool {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok == "--no-index" {
            return true;
        }
        let extracted_url: Option<&str> = if matches!(
            tok,
            "-i" | "--index-url" | "--extra-index-url" | "-f" | "--find-links"
        ) {
            i += 1;
            tokens.get(i).copied()
        } else if let Some(val) = tok
            .strip_prefix("--index-url=")
            .or_else(|| tok.strip_prefix("--extra-index-url="))
            .or_else(|| tok.strip_prefix("--find-links="))
            .or_else(|| tok.strip_prefix("-i="))
            .or_else(|| tok.strip_prefix("-f="))
        {
            Some(val)
        } else if let Some(val) = tok
            .strip_prefix("-i")
            .filter(|v| !v.is_empty())
            .or_else(|| tok.strip_prefix("-f").filter(|v| !v.is_empty()))
        {
            Some(val)
        } else {
            None
        };
        if let Some(raw_url) = extracted_url {
            let cleaned = raw_url.trim().trim_matches('"').trim_matches('\'');
            if !is_public_host(cleaned, PUBLIC_PYPI_HOSTS) {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn extract_requirements_include_targets(line: &str) -> Vec<String> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut targets = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let extracted: Option<&str> =
            if matches!(tok, "-r" | "--requirement" | "-c" | "--constraint") {
                i += 1;
                tokens.get(i).copied().or(Some(tok))
            } else if let Some(val) = tok
                .strip_prefix("--requirement=")
                .or_else(|| tok.strip_prefix("--constraint="))
                .or_else(|| tok.strip_prefix("-r="))
                .or_else(|| tok.strip_prefix("-c="))
            {
                Some(val)
            } else if let Some(val) = tok
                .strip_prefix("-r")
                .filter(|v| !v.is_empty())
                .or_else(|| tok.strip_prefix("-c").filter(|v| !v.is_empty()))
            {
                Some(val)
            } else {
                None
            };
        if let Some(raw) = extracted {
            let cleaned = raw.trim().trim_matches('"').trim_matches('\'');
            let value = if cleaned.is_empty() { tok } else { cleaned };
            targets.push(value.to_string());
        }
        i += 1;
    }
    targets
}

fn strip_requirements_inline_options(line: &str) -> &str {
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() && line[idx + ch.len_utf8()..].starts_with("--") {
            return &line[..idx];
        }
    }
    line
}

fn parse_requirements_txt(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut has_private_index = false;
    let mut logical_lines: Vec<String> = Vec::new();
    let mut buf = String::new();
    for raw_line in content.lines() {
        let without_comment = raw_line.split('#').next().unwrap_or("").trim();
        if let Some(cont) = without_comment.strip_suffix('\\') {
            buf.push_str(cont.trim());
            buf.push(' ');
            continue;
        }
        if buf.is_empty() {
            logical_lines.push(without_comment.to_string());
        } else {
            let mut joined = std::mem::take(&mut buf);
            joined.push_str(without_comment);
            logical_lines.push(joined);
        }
    }
    if !buf.is_empty() {
        logical_lines.push(buf);
    }
    for full in logical_lines {
        let line = full.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('-') {
            if requirements_option_line_uses_private_index(line) {
                has_private_index = true;
            }
            for target in extract_requirements_include_targets(line) {
                if out.unfollowed_includes.len() < 8 && !out.unfollowed_includes.contains(&target) {
                    out.unfollowed_includes.push(target);
                }
            }
            if line == "-e"
                || line.starts_with("-e ")
                || line.starts_with("--editable ")
                || line.starts_with("--editable=")
            {
                out.skipped_private += 1;
            }
            continue;
        }
        // Strip inline `--hash=...` / `--global-option=...` (preceded by any whitespace,
        // including tabs) and environment markers (`; python_version >= "3.8"`).
        let without_opts = strip_requirements_inline_options(line);
        let spec = without_opts
            .split(';')
            .next()
            .unwrap_or(without_opts)
            .trim();
        if spec.is_empty() {
            continue;
        }
        if spec.contains("://")
            || spec.starts_with("./")
            || spec.starts_with("../")
            || spec.starts_with('/')
            || spec.contains('/')
            || spec.contains('\\')
            || spec.contains(" @ ")
        {
            out.skipped_private += 1;
            continue;
        }
        // Extract PEP 508 package name (`[A-Za-z0-9._-]+`), strip optional `[extras]`,
        // then inspect comma-separated PEP 440 version specifier clauses.
        let name_end = spec
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
            .unwrap_or(spec.len());
        let name = spec[..name_end].trim();
        if !is_valid_package_name(name) {
            continue;
        }
        let mut rest = spec[name_end..].trim();
        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close_idx) = after_open.find(']') {
                rest = after_open[close_idx + 1..].trim();
            } else {
                continue;
            }
        }
        if rest.starts_with('@') {
            out.skipped_private += 1;
            continue;
        }
        let mut exact_version: Option<&str> = None;
        for clause in rest.split(',') {
            let clause = clause.trim();
            let raw_ver = if let Some(v) = clause.strip_prefix("===") {
                Some(v.trim())
            } else if let Some(v) = clause.strip_prefix("==") {
                let v = v.trim();
                // Reject PEP 440 prefix-matching wildcards (e.g. `==4.2.*`) which are ranges,
                // not exact versions queryable in OSV.dev.
                if v.contains('*') { None } else { Some(v) }
            } else {
                None
            };
            if let Some(v) = raw_ver
                && !v.contains('*')
                && is_valid_version(v)
            {
                exact_version = Some(v);
                break;
            }
        }
        if let Some(version) = exact_version {
            seen.insert((name.to_string(), version.to_string()));
        } else {
            out.unpinned_count += 1;
        }
    }
    if has_private_index {
        // Non-public `-i`/`--index-url`/`--extra-index-url`/`--find-links`/`--no-index`
        // applies across the requirements file; skip all entries locally to avoid
        // leaking private package names to OSV.dev.
        out.skipped_private += seen.len() + out.unpinned_count;
        out.unpinned_count = 0;
        return out;
    }
    for (name, version) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "PyPI".to_string(),
            name,
            version,
            dev: false,
        });
    }
    out
}

fn parse_uv_lock(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let parsed: toml::Value = match toml::from_str(content) {
        Ok(v) => v,
        Err(e) => {
            out.parse_error = Some(format!("Invalid TOML: {e}"));
            return out;
        }
    };
    let Some(packages) = parsed.get("package").and_then(toml::Value::as_array) else {
        return out;
    };
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(toml::Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(version) = pkg
            .get("version")
            .and_then(toml::Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        if !is_valid_package_name(name) || !is_valid_version(version) {
            continue;
        }
        let Some(source) = pkg.get("source").and_then(toml::Value::as_table) else {
            out.skipped_private += 1;
            continue;
        };
        let Some(registry) = source.get("registry").and_then(toml::Value::as_str) else {
            // editable / virtual / directory / git / path
            out.skipped_private += 1;
            continue;
        };
        if !is_public_host(registry, PUBLIC_PYPI_HOSTS) {
            out.skipped_private += 1;
            continue;
        }
        seen.insert((name.to_string(), version.to_string()));
    }
    for (name, version) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "PyPI".to_string(),
            name,
            version,
            dev: false,
        });
    }
    out
}

fn parse_poetry_lock(content: &str) -> LockfileParseResult {
    let mut out = LockfileParseResult::default();
    let parsed: toml::Value = match toml::from_str(content) {
        Ok(v) => v,
        Err(e) => {
            out.parse_error = Some(format!("Invalid TOML: {e}"));
            return out;
        }
    };
    let Some(packages) = parsed.get("package").and_then(toml::Value::as_array) else {
        return out;
    };
    let mut seen: HashMap<(String, String), bool> = HashMap::new();
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(toml::Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(version) = pkg
            .get("version")
            .and_then(toml::Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        if !is_valid_package_name(name) || !is_valid_version(version) {
            continue;
        }
        if let Some(source) = pkg.get("source").and_then(toml::Value::as_table) {
            let stype = source
                .get("type")
                .and_then(toml::Value::as_str)
                .unwrap_or("");
            if matches!(stype, "directory" | "file" | "git" | "url") {
                out.skipped_private += 1;
                continue;
            }
            if let Some(url) = source.get("url").and_then(toml::Value::as_str)
                && !is_public_host(url, PUBLIC_PYPI_HOSTS)
            {
                out.skipped_private += 1;
                continue;
            }
        }
        // Poetry 1.2+/2.x records dependency groups (`groups = ["main"]` / `groups = ["dev"]`);
        // fall back to legacy `category = "dev"` for older lockfiles.
        let dev = if let Some(groups) = pkg.get("groups").and_then(toml::Value::as_array) {
            let group_names: Vec<&str> = groups
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if group_names.is_empty() {
                pkg.get("category")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|c| c.eq_ignore_ascii_case("dev"))
            } else {
                !group_names.iter().any(|g| g.eq_ignore_ascii_case("main"))
            }
        } else {
            pkg.get("category")
                .and_then(toml::Value::as_str)
                .is_some_and(|c| c.eq_ignore_ascii_case("dev"))
        };
        seen.entry((name.to_string(), version.to_string()))
            .and_modify(|prev_dev| *prev_dev = *prev_dev && dev)
            .or_insert(dev);
    }
    for ((name, version), dev) in seen {
        out.dependencies.push(ParsedDependency {
            ecosystem: "PyPI".to_string(),
            name,
            version,
            dev,
        });
    }
    out
}
