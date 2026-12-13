#!/usr/bin/env node
/**
 * 发版前手动或 CI 同步脚本：从 `shared/marketplace.json` 配置的官方源拉取 `registry.json`，
 * 执行与 Rust `engine/src/skill_marketplace.rs` 同口径的严格安全与格式校验后，
 * 原子写入 `shared/skills-registry.snapshot.json`。
 * 不耦合进 `tauri build`，确保离线可复现构建。
 */
import { readFile, rename, unlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

const MAX_BYTES = 1_048_576;
const MAX_SKILLS = 500;
const MAX_NAME_CHARS = 80;
const MAX_DESC_CHARS = 300;
const MAX_AUTHOR_CHARS = 64;
const MAX_LICENSE_CHARS = 32;
const MAX_VERSION_CHARS = 32;
const MAX_GIT_REF_CHARS = 128;
const MAX_TAGS_COUNT = 5;
const MAX_REQUIRES_COUNT = 16;
const MAX_REQUIRES_ITEM_CHARS = 40;
const MAX_LOCALES_COUNT = 10;

const ID_RE = /^(official|community)\/[a-z0-9][a-z0-9._-]{1,63}$/;
const TAG_RE = /^[a-z0-9][a-z0-9._-]{0,31}$/;
const SEMVER_RE = /^\d+\.\d+\.\d+$/;
const SHA_RE = /^[0-9a-f]{40}$/i;
const RFC3339_RE = /^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.\d+)?([Zz]|[+-](\d{2}):(\d{2}))$/;
const ALLOWED_CAPS = new Set(['readonly', 'subagent', 'bash', 'write', 'interactive', 'sandbox']);
const FLOATING_REFS = new Set(['main', 'master', 'head']);

function isFloatingGitRef(gitRef) {
  const lower = gitRef.toLowerCase();
  return FLOATING_REFS.has(lower) || lower.startsWith('refs/heads/');
}

function isValidRfc3339(raw) {
  if (typeof raw !== 'string') return false;
  const m = RFC3339_RE.exec(raw);
  if (!m) return false;
  const year = Number.parseInt(m[1], 10);
  const month = Number.parseInt(m[2], 10);
  const day = Number.parseInt(m[3], 10);
  const hour = Number.parseInt(m[4], 10);
  const minute = Number.parseInt(m[5], 10);
  const second = Number.parseInt(m[6], 10);
  if (month < 1 || month > 12 || day < 1 || day > 31) return false;
  if (hour > 23 || minute > 59 || second > 59) return false;
  if (m[8] !== undefined && m[9] !== undefined) {
    const tzHour = Number.parseInt(m[8], 10);
    const tzMin = Number.parseInt(m[9], 10);
    if (tzHour > 23 || tzMin > 59) return false;
  }
  // 校验真实日历日期，避免 V8 Date.parse 将 2026-02-31 自动顺延为合法日期。
  const probe = new Date(0);
  probe.setUTCFullYear(year, month - 1, day);
  if (probe.getUTCFullYear() !== year || probe.getUTCMonth() !== month - 1 || probe.getUTCDate() !== day) {
    return false;
  }
  return Number.isFinite(Date.parse(raw));
}

function hasControlChars(s) {
  return /[\u0000-\u001f\u007f-\u009f]/.test(s);
}

function charLength(s) {
  return Array.from(s).length;
}

function isPlainObject(val) {
  return val !== null && typeof val === 'object' && !Array.isArray(val);
}

function validateHttpsUrl(raw, label) {
  if (typeof raw !== 'string') {
    throw new Error(`${label} must be a string`);
  }
  const trimmed = raw.trim();
  if (
    !trimmed ||
    trimmed !== raw ||
    !trimmed.startsWith('https://') ||
    /\s/.test(trimmed) ||
    hasControlChars(trimmed)
  ) {
    throw new Error(`${label} must be a clean https:// URL without surrounding whitespace`);
  }
  const parsed = new URL(trimmed);
  if (parsed.protocol !== 'https:' || parsed.username || parsed.password) {
    throw new Error(`${label} must not contain credentials`);
  }
  if (!parsed.hostname || parsed.hostname.startsWith('-')) {
    throw new Error(`${label} has invalid hostname`);
  }
  return parsed;
}

function validateMarketplaceGitUrl(raw, label) {
  if (typeof raw !== 'string') {
    throw new Error(`${label} must be a string`);
  }
  const trimmed = raw.trim();
  if (
    !trimmed ||
    trimmed !== raw ||
    !trimmed.startsWith('https://') ||
    /\s/.test(trimmed) ||
    hasControlChars(trimmed)
  ) {
    throw new Error(`${label} must be a clean https:// URL without surrounding whitespace`);
  }
  const parsed = new URL(trimmed);
  if (parsed.protocol !== 'https:' || parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error(`${label} must not contain credentials, query, or fragment`);
  }
  if (!parsed.hostname || parsed.hostname.startsWith('-')) {
    throw new Error(`${label} has invalid hostname`);
  }
  if (parsed.pathname.endsWith('/')) {
    throw new Error(`${label} must not end with '/'`);
  }
  const lowerPath = parsed.pathname.toLowerCase();
  if (lowerPath.endsWith('.git') || lowerPath.includes('/tree/') || lowerPath.includes('/blob/')) {
    throw new Error(`${label} must be a bare repository URL without .git, /tree/, or /blob/`);
  }
  const segments = parsed.pathname.split('/').filter(Boolean);
  if (segments.length < 2) {
    throw new Error(`${label} must include at least owner/repo path segments`);
  }
  return parsed;
}

function validateLocalizedMap(raw, maxChars, label) {
  if (!isPlainObject(raw)) {
    throw new Error(`${label} must be an object`);
  }
  const entries = Object.entries(raw);
  if (entries.length === 0 || entries.length > MAX_LOCALES_COUNT) {
    throw new Error(`${label} must contain 1..=${MAX_LOCALES_COUNT} locale entries`);
  }
  for (const [k, v] of entries) {
    const key = k.trim();
    if (!key || key.length > 16 || hasControlChars(key)) {
      throw new Error(`${label} contains invalid locale key "${k}"`);
    }
    if (typeof v !== 'string') {
      throw new Error(`${label}.${k} must be a string`);
    }
    const val = v.trim();
    if (!val || hasControlChars(val) || charLength(val) > maxChars) {
      throw new Error(`${label}.${k} must be non-empty, <= ${maxChars} chars, without control chars`);
    }
  }
}

function validateSubpathLexical(raw, label) {
  if (typeof raw !== 'string') {
    throw new Error(`${label} must be a string`);
  }
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const hasWinDrive = /^[a-zA-Z]:/.test(trimmed);
  if (
    trimmed.includes('\0') ||
    trimmed.includes('\\') ||
    trimmed.startsWith('/') ||
    hasWinDrive ||
    hasControlChars(trimmed)
  ) {
    throw new Error(`${label} contains unsafe path characters or absolute prefix`);
  }
  const segments = trimmed.split('/').filter(Boolean);
  if (segments.some((seg) => seg === '.' || seg === '..')) {
    throw new Error(`${label} must not contain '.' or '..' segments`);
  }
  return segments.length > 0 ? segments.join('/') : null;
}

function normalizeGitIdentity(parsedUrl, normalizedSubpath) {
  const host = parsedUrl.hostname.toLowerCase();
  const port = parsedUrl.port && parsedUrl.port !== '443' ? `:${parsedUrl.port}` : '';
  let cleanPath = parsedUrl.pathname.replace(/\/+$/, '');
  if (cleanPath.toLowerCase().endsWith('.git')) {
    cleanPath = cleanPath.slice(0, -4).replace(/\/+$/, '');
  }
  return `https://${host}${port}${cleanPath}#${normalizedSubpath ?? ''}`;
}

export function validateRegistry(data) {
  if (!isPlainObject(data)) throw new Error('Registry must be a JSON object');
  if (data.schemaVersion !== 1) throw new Error(`Unsupported schemaVersion: ${data.schemaVersion}`);
  if (!isValidRfc3339(data.updatedAt)) {
    throw new Error('updatedAt must be a valid RFC 3339 timestamp');
  }
  if (!Array.isArray(data.skills) || data.skills.length > MAX_SKILLS) {
    throw new Error(`skills must be an array with at most ${MAX_SKILLS} entries`);
  }

  const seenIds = new Set();
  const seenIdentities = new Set();

  for (const item of data.skills) {
    if (!isPlainObject(item)) throw new Error('Invalid skill entry');
    if (typeof item.id !== 'string' || !ID_RE.test(item.id.trim())) {
      throw new Error(`Invalid skill id: ${item.id}`);
    }
    const id = item.id.trim();
    if (
      typeof item.tier !== 'string' ||
      (item.tier.trim() !== 'official' && item.tier.trim() !== 'community')
    ) {
      throw new Error(`Invalid tier for ${id}`);
    }
    const tier = item.tier.trim();
    if (!id.startsWith(`${tier}/`)) {
      throw new Error(`ID prefix mismatch for ${id}`);
    }
    if (seenIds.has(id)) throw new Error(`Duplicate skill id: ${id}`);
    seenIds.add(id);

    if (item.version !== undefined && item.version !== null) {
      if (typeof item.version !== 'string') {
        throw new Error(`Invalid version for ${id}`);
      }
      const ver = item.version.trim();
      if (ver && (charLength(ver) > MAX_VERSION_CHARS || hasControlChars(ver))) {
        throw new Error(`Invalid version for ${id}`);
      }
    }

    validateLocalizedMap(item.name, MAX_NAME_CHARS, `${id}.name`);
    validateLocalizedMap(item.description, MAX_DESC_CHARS, `${id}.description`);

    if (typeof item.author !== 'string') {
      throw new Error(`Missing author for ${id}`);
    }
    const author = item.author.trim();
    if (!author || charLength(author) > MAX_AUTHOR_CHARS || hasControlChars(author)) {
      throw new Error(`Invalid author for ${id}`);
    }

    if (typeof item.license !== 'string') {
      throw new Error(`Missing license for ${id}`);
    }
    const license = item.license.trim();
    if (!license || charLength(license) > MAX_LICENSE_CHARS || hasControlChars(license)) {
      throw new Error(`Invalid license for ${id}`);
    }

    if (!Array.isArray(item.tags) || item.tags.length < 1 || item.tags.length > MAX_TAGS_COUNT) {
      throw new Error(`Invalid tags count for ${id}`);
    }
    for (const rawTag of item.tags) {
      if (typeof rawTag !== 'string' || !TAG_RE.test(rawTag.trim().toLowerCase())) {
        throw new Error(`Invalid tag "${rawTag}" for ${id}`);
      }
    }

    const parsedGitUrl = validateMarketplaceGitUrl(item.gitUrl, `${id}.gitUrl`);

    if (typeof item.gitRef !== 'string') {
      throw new Error(`Invalid gitRef for ${id}`);
    }
    const gitRef = item.gitRef.trim();
    if (
      !gitRef ||
      charLength(gitRef) > MAX_GIT_REF_CHARS ||
      gitRef.startsWith('-') ||
      gitRef.includes('..') ||
      /\s/.test(gitRef) ||
      hasControlChars(gitRef)
    ) {
      throw new Error(`Invalid gitRef for ${id}`);
    }
    const isFloatingRef = isFloatingGitRef(gitRef);
    const gitRefIsSha = SHA_RE.test(gitRef);
    if (tier === 'community' && isFloatingRef) {
      throw new Error(`Community skill ${id} cannot use floating gitRef ${gitRef}`);
    }

    let commitSha = null;
    if (item.commitSha !== undefined && item.commitSha !== null) {
      if (typeof item.commitSha !== 'string') {
        throw new Error(`Invalid commitSha for ${id}`);
      }
      const sha = item.commitSha.trim();
      if (sha) {
        if (!SHA_RE.test(sha)) {
          throw new Error(`Invalid commitSha for ${id}`);
        }
        commitSha = sha.toLowerCase();
      }
    }

    if (tier === 'community' && !commitSha && !gitRefIsSha) {
      throw new Error(`Community skill ${id} must pin commitSha or a 40-char SHA gitRef`);
    }

    if (commitSha) {
      if (isFloatingRef) {
        throw new Error(`Skill ${id} cannot combine floating gitRef "${gitRef}" with commitSha`);
      }
      if (gitRefIsSha && gitRef.toLowerCase() !== commitSha) {
        throw new Error(`Skill ${id} has mismatched gitRef and commitSha`);
      }
    }

    const normalizedSubpath =
      item.subpath !== undefined && item.subpath !== null
        ? validateSubpathLexical(item.subpath, `${id}.subpath`)
        : null;

    const identity = normalizeGitIdentity(parsedGitUrl, normalizedSubpath);
    if (seenIdentities.has(identity)) {
      throw new Error(`Duplicate normalized (gitUrl, subpath) identity "${identity}" for ${id}`);
    }
    seenIdentities.add(identity);

    if (item.homepage !== undefined && item.homepage !== null) {
      if (typeof item.homepage !== 'string') {
        throw new Error(`Invalid homepage for ${id}`);
      }
      if (item.homepage !== '') {
        validateHttpsUrl(item.homepage, `${id}.homepage`);
      }
    }

    if (item.caps !== undefined) {
      if (
        !Array.isArray(item.caps) ||
        item.caps.some((c) => typeof c !== 'string' || !ALLOWED_CAPS.has(c.trim()))
      ) {
        throw new Error(`Invalid caps for ${id}`);
      }
    }

    if (item.requires !== undefined) {
      if (!Array.isArray(item.requires) || item.requires.length > MAX_REQUIRES_COUNT) {
        throw new Error(`Invalid requires for ${id}`);
      }
      for (const req of item.requires) {
        if (typeof req !== 'string') {
          throw new Error(`Invalid requires item for ${id}`);
        }
        const trimmedReq = req.trim();
        if (!trimmedReq || charLength(trimmedReq) > MAX_REQUIRES_ITEM_CHARS || hasControlChars(trimmedReq)) {
          throw new Error(`Invalid requires item "${req}" for ${id}`);
        }
      }
    }

    if (item.minAppVersion !== undefined && item.minAppVersion !== null) {
      if (typeof item.minAppVersion !== 'string') {
        throw new Error(`Invalid minAppVersion for ${id}`);
      }
      const minVer = item.minAppVersion.trim();
      if (minVer && !SEMVER_RE.test(minVer)) {
        throw new Error(`Invalid minAppVersion for ${id}`);
      }
    }
  }
}

async function fetchRegistry(url) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 10_000);
  try {
    const res = await fetch(url, {
      redirect: 'error',
      headers: { Accept: 'application/json', 'User-Agent': 'Collate-Snapshot-Sync/1.0' },
      signal: controller.signal,
    });
    if (!res.ok) throw new Error(`HTTP ${res.status} from ${url}`);

    const chunks = [];
    let total = 0;
    if (res.body) {
      for await (const chunk of res.body) {
        total += chunk.byteLength;
        if (total > MAX_BYTES) {
          throw new Error(`Registry exceeds ${MAX_BYTES} bytes`);
        }
        chunks.push(Buffer.from(chunk));
      }
    } else {
      const buf = Buffer.from(await res.arrayBuffer());
      if (buf.byteLength > MAX_BYTES) throw new Error(`Registry exceeds ${MAX_BYTES} bytes`);
      chunks.push(buf);
    }

    const parsed = JSON.parse(Buffer.concat(chunks).toString('utf8'));
    validateRegistry(parsed);
    return parsed;
  } finally {
    clearTimeout(timer);
  }
}

async function writeAtomicFile(targetPath, content) {
  const tmpPath = `${targetPath}.${process.pid}.tmp`;
  try {
    await writeFile(tmpPath, content, 'utf8');
    await rename(tmpPath, targetPath);
  } catch (err) {
    await unlink(tmpPath).catch(() => {});
    throw err;
  }
}

async function main() {
  const configPath = path.join(REPO_ROOT, 'shared/marketplace.json');
  const snapshotPath = path.join(REPO_ROOT, 'shared/skills-registry.snapshot.json');
  const config = JSON.parse(await readFile(configPath, 'utf8'));
  const urls = Array.isArray(config.registryUrls) ? config.registryUrls : [];
  if (urls.length === 0) throw new Error('No registryUrls configured in shared/marketplace.json');

  let lastErr;
  for (const url of urls) {
    validateHttpsUrl(url, 'registryUrl');
    try {
      const registry = await fetchRegistry(url);
      await writeAtomicFile(snapshotPath, `${JSON.stringify(registry, null, 2)}\n`);
      console.log(`Synced ${registry.skills.length} marketplace skills from ${url}`);
      return;
    } catch (err) {
      lastErr = err;
      console.warn(`Failed source ${url}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }
  throw lastErr ?? new Error('All marketplace sources failed');
}

const isMain =
  Boolean(process.argv[1]) && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;
if (isMain) {
  main().catch((err) => {
    console.error(err instanceof Error ? err.message : String(err));
    process.exitCode = 1;
  });
}
