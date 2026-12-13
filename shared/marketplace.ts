import type { ResolvedLocale } from './i18n';
import type { LocalizedText, MarketplaceSkillItem, MarketplaceTier, Skill } from './types';

export const CONTROLLED_MARKETPLACE_TAGS = [
  'security',
  'performance',
  'database',
  'concurrency',
  'architecture',
  'testing',
  'frontend',
  'backend',
  'rust',
  'typescript',
  'python',
  'go',
  'java',
  'devops',
] as const;

export type ControlledMarketplaceTag = (typeof CONTROLLED_MARKETPLACE_TAGS)[number];

const CONTROLLED_TAG_SET = new Set<string>(CONTROLLED_MARKETPLACE_TAGS);

export function isControlledMarketplaceTag(tag: string): tag is ControlledMarketplaceTag {
  return CONTROLLED_TAG_SET.has(tag);
}

/** 规范化展示目录版本号，去重前导 `v`/`V` 并统一补齐单个 `v` 前缀。 */
export function formatCatalogVersion(version: string | undefined): string | null {
  const trimmed = version?.trim();
  if (!trimmed) return null;
  const stripped = trimmed.replace(/^v+/i, '');
  if (!stripped) return null;
  return `v${stripped}`;
}

/** 格式化市场条目的锁定引用展示，40 位 SHA 统一截断为 `#<前7位>`，避免冗余拼接。 */
export function formatMarketplacePinnedRef(item: Pick<MarketplaceSkillItem, 'gitRef' | 'commitSha'>): string {
  const ref = item.gitRef.trim();
  if (/^[0-9a-f]{40}$/i.test(ref)) {
    return `#${ref.slice(0, 7)}`;
  }
  const sha = item.commitSha?.trim();
  if (sha) {
    return `${ref} (#${sha.slice(0, 7)})`;
  }
  return ref;
}

/** 按当前 UI 语言取值，依次回退 `en` → `zh-CN` → 首个非空值。 */
export function resolveLocalizedText(text: LocalizedText | undefined, locale: ResolvedLocale): string {
  if (!text) return '';
  const direct = text[locale]?.trim();
  if (direct) return direct;
  const en = text.en?.trim();
  if (en) return en;
  const zh = text['zh-CN']?.trim();
  if (zh) return zh;
  for (const value of Object.values(text)) {
    const trimmed = value?.trim();
    if (trimmed) return trimmed;
  }
  return '';
}

/**
 * 与 Rust `engine/src/skills.rs::normalize_git_identity` 严格同构的归一化函数：
 * 仅接受不含凭据/查询参数/片段的 `https://` URL，host 小写、去除默认 `:443`、
 * 去除路径末尾 `/` 和不区分大小写的 `.git`，并将 `subpath` 去除首尾 `/`。
 */
export function normalizeGitIdentity(gitUrl?: string, subpath?: string): string | null {
  const trimmed = gitUrl?.trim();
  if (!trimmed || /[\s\u0000-\u001f\u007f]/.test(trimmed)) return null;
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (
    parsed.protocol.toLowerCase() !== 'https:' ||
    parsed.username !== '' ||
    parsed.password !== '' ||
    parsed.search !== '' ||
    parsed.hash !== ''
  ) {
    return null;
  }
  const host = parsed.hostname.toLowerCase();
  if (!host) return null;
  const port = parsed.port && parsed.port !== '443' ? `:${parsed.port}` : '';
  let cleanPath = parsed.pathname.replace(/\/+$/, '');
  if (cleanPath.toLowerCase().endsWith('.git')) {
    cleanPath = cleanPath.slice(0, -4).replace(/\/+$/, '');
  }
  if (!cleanPath || cleanPath === '/') return null;
  const normalizedUrl = `https://${host}${port}${cleanPath}`;
  const normalizedSubpath = (subpath ?? '').trim().split('/').filter(Boolean).join('/');
  return `${normalizedUrl}#${normalizedSubpath}`;
}

/** 根据稳定 `catalogId`（优先）或归一化 `(gitUrl, subpath)` 查找本地已安装的对应技能。 */
export function findInstalledMarketplaceSkill(
  skills: Skill[],
  item: MarketplaceSkillItem,
): Skill | undefined {
  const byCatalogId = skills.find((s) => s.catalogId === item.id);
  if (byCatalogId) return byCatalogId;
  const targetIdentity = normalizeGitIdentity(item.gitUrl, item.subpath);
  if (!targetIdentity) return undefined;
  return skills.find((s) => {
    const existingIdentity = normalizeGitIdentity(s.gitUrl, s.subpath);
    return existingIdentity !== null && existingIdentity === targetIdentity;
  });
}

interface ParsedSemver {
  core: [number, number, number];
  prerelease: string | null;
}

function parseSemver(raw: string): ParsedSemver | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const withoutBuild = trimmed.split('+')[0];
  const dashIdx = withoutBuild.indexOf('-');
  let coreStr = withoutBuild;
  let prerelease: string | null = null;
  if (dashIdx !== -1) {
    coreStr = withoutBuild.slice(0, dashIdx);
    prerelease = withoutBuild.slice(dashIdx + 1);
    if (!prerelease || prerelease.split('.').some((seg) => seg.length === 0)) {
      return null;
    }
  }
  if (!/^\d+\.\d+\.\d+$/.test(coreStr)) return null;
  const parts = coreStr.split('.').map((p) => Number.parseInt(p, 10));
  if (parts.length !== 3 || parts.some((n) => !Number.isFinite(n))) return null;
  return { core: [parts[0], parts[1], parts[2]], prerelease };
}

function comparePrerelease(a: string, b: string): number {
  const segsA = a.split('.');
  const segsB = b.split('.');
  const len = Math.min(segsA.length, segsB.length);
  for (let i = 0; i < len; i += 1) {
    const sa = segsA[i];
    const sb = segsB[i];
    if (sa === sb) continue;
    const isNumA = /^\d+$/.test(sa);
    const isNumB = /^\d+$/.test(sb);
    if (isNumA && isNumB) {
      const na = BigInt(sa);
      const nb = BigInt(sb);
      if (na !== nb) return na < nb ? -1 : 1;
    } else if (isNumA) {
      // SemVer 2.0.0 §11.4.3：纯数字预发布标识符优先级低于非数字标识符。
      return -1;
    } else if (isNumB) {
      return 1;
    } else {
      return sa < sb ? -1 : 1;
    }
  }
  return segsA.length - segsB.length;
}

function compareSemver(a: ParsedSemver, b: ParsedSemver): number {
  for (let i = 0; i < 3; i += 1) {
    if (a.core[i] !== b.core[i]) return a.core[i] - b.core[i];
  }
  if (a.prerelease === null && b.prerelease === null) return 0;
  // SemVer 2.0.0 §11.3：正式版优先级高于同核心版本的预发布版。
  if (a.prerelease === null) return 1;
  if (b.prerelease === null) return -1;
  return comparePrerelease(a.prerelease, b.prerelease);
}

/** 按 SemVer 2.0.0 规则校验当前客户端版本是否满足 `minAppVersion`，与后端 `semver_newer` 严格同构。 */
export function isMinAppVersionSatisfied(
  minAppVersion: string | undefined,
  currentVersion: string | undefined,
): boolean {
  if (!minAppVersion || !currentVersion) return true;
  const min = parseSemver(minAppVersion);
  const cur = parseSemver(currentVersion);
  if (!min || !cur) return true;
  return compareSemver(cur, min) >= 0;
}

/** 提取目录中出现的标签并按频次降序、字母升序排列。 */
export function extractMarketplaceTags(items: MarketplaceSkillItem[]): string[] {
  const counts = new Map<string, number>();
  for (const item of items) {
    for (const tag of item.tags) {
      counts.set(tag, (counts.get(tag) ?? 0) + 1);
    }
  }
  return [...counts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([tag]) => tag);
}

export interface FilterMarketplaceOptions {
  query: string;
  tier: 'all' | MarketplaceTier;
  tag: string | null;
  locale: ResolvedLocale;
  translateTag?: (tag: string) => string;
}

/** 按关键词（双语名称/简介、ID、作者、License、原标签及本地化标签）、来源层级与标签筛选精选条目。 */
export function filterMarketplaceItems(
  items: MarketplaceSkillItem[],
  options: FilterMarketplaceOptions,
): MarketplaceSkillItem[] {
  const normalizedQuery = options.query.trim().toLowerCase();
  return items.filter((item) => {
    if (options.tier !== 'all' && item.tier !== options.tier) return false;
    if (options.tag && !item.tags.includes(options.tag)) return false;
    if (!normalizedQuery) return true;

    const haystacks: string[] = [
      item.id,
      item.author,
      item.license,
      resolveLocalizedText(item.name, options.locale),
      resolveLocalizedText(item.description, options.locale),
      ...Object.values(item.name).filter((v): v is string => Boolean(v)),
      ...Object.values(item.description).filter((v): v is string => Boolean(v)),
    ];
    for (const tag of item.tags) {
      haystacks.push(tag);
      if (options.translateTag) {
        const translated = options.translateTag(tag);
        if (translated) haystacks.push(translated);
      }
    }
    return haystacks.some((text) => text.toLowerCase().includes(normalizedQuery));
  });
}
