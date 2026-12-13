import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  CONTROLLED_MARKETPLACE_TAGS,
  extractMarketplaceTags,
  filterMarketplaceItems,
  findInstalledMarketplaceSkill,
  formatCatalogVersion,
  formatMarketplacePinnedRef,
  isControlledMarketplaceTag,
  isMinAppVersionSatisfied,
  normalizeGitIdentity,
  resolveLocalizedText,
} from '../shared/marketplace';
import type { MarketplaceSkillItem, Skill } from '../shared/types';

function makeItem(overrides: Partial<MarketplaceSkillItem> = {}): MarketplaceSkillItem {
  return {
    id: 'official/security-audit',
    tier: 'official',
    version: '1.0.0',
    name: { 'zh-CN': '安全漏洞深度审查', en: 'Deep Security Audit' },
    description: { 'zh-CN': '排查认证与注入风险', en: 'Audits auth and injection risks' },
    author: 'Collate',
    license: 'MIT',
    tags: ['security', 'backend'],
    gitUrl: 'https://github.com/DashingMonkey/collate-skills',
    gitRef: 'main',
    subpath: 'skills/security-audit',
    homepage: 'https://github.com/DashingMonkey/collate-skills/tree/main/skills/security-audit',
    caps: ['readonly', 'subagent'],
    requires: [],
    minAppVersion: '1.4.0',
    ...overrides,
  };
}

function makeSkill(overrides: Partial<Skill> = {}): Skill {
  return {
    id: 'uuid-1',
    name: 'Security Audit',
    description: 'desc',
    source: 'git',
    engine: 'native',
    enabled: true,
    caps: ['readonly'],
    updatedAt: '2026-12-13T00:00:00Z',
    ...overrides,
  };
}

describe('marketplace static assets contracts', () => {
  it('validates shared/marketplace.json and shared/skills-registry.snapshot.json', async () => {
    const config = JSON.parse(await readFile(path.resolve('shared/marketplace.json'), 'utf8')) as {
      registryUrls: string[];
    };
    expect(Array.isArray(config.registryUrls)).toBe(true);
    expect(config.registryUrls.length).toBeGreaterThan(0);
    for (const url of config.registryUrls) {
      expect(url.startsWith('https://')).toBe(true);
      const parsed = new URL(url);
      expect(parsed.username).toBe('');
      expect(parsed.password).toBe('');
    }

    const snapshot = JSON.parse(
      await readFile(path.resolve('shared/skills-registry.snapshot.json'), 'utf8'),
    ) as {
      schemaVersion: number;
      updatedAt: string;
      skills: MarketplaceSkillItem[];
    };
    expect(snapshot.schemaVersion).toBe(1);
    expect(Number.isFinite(Date.parse(snapshot.updatedAt))).toBe(true);
    expect(Array.isArray(snapshot.skills)).toBe(true);
    expect(snapshot.skills).toEqual([]);

    const seenIds = new Set<string>();
    const seenIdentities = new Set<string>();
    for (const item of snapshot.skills) {
      expect(item.id).toMatch(/^(official|community)\/[a-z0-9][a-z0-9._-]{1,63}$/);
      expect(item.id.startsWith(`${item.tier}/`)).toBe(true);
      expect(seenIds.has(item.id)).toBe(false);
      seenIds.add(item.id);

      const identity = normalizeGitIdentity(item.gitUrl, item.subpath);
      expect(identity).toBeTruthy();
      expect(seenIdentities.has(identity!)).toBe(false);
      seenIdentities.add(identity!);

      expect(item.tags.length).toBeGreaterThan(0);
      expect(item.tags.length).toBeLessThanOrEqual(5);
      for (const tag of item.tags) {
        expect(isControlledMarketplaceTag(tag)).toBe(true);
      }
      expect(resolveLocalizedText(item.name, 'zh-CN')).not.toBe('');
      expect(resolveLocalizedText(item.name, 'en')).not.toBe('');
      expect(resolveLocalizedText(item.description, 'zh-CN')).not.toBe('');
      expect(resolveLocalizedText(item.description, 'en')).not.toBe('');
    }

    const syncModUrl = pathToFileURL(path.resolve('scripts/sync-marketplace-snapshot.mjs')).href;
    const { validateRegistry } = (await import(syncModUrl)) as {
      validateRegistry: (data: unknown) => void;
    };
    expect(() => validateRegistry(snapshot)).not.toThrow();

    const baseReg = (skills: unknown[]) => ({
      schemaVersion: 1,
      updatedAt: '2026-12-13T00:00:00Z',
      skills,
    });
    expect(() =>
      validateRegistry(
        baseReg([makeItem({ gitUrl: 'https://github.com/DashingMonkey/collate-skills.git' })]),
      ),
    ).toThrow(/bare repository/);
    expect(() =>
      validateRegistry(
        baseReg([makeItem({ gitUrl: 'https://github.com/DashingMonkey/collate-skills/tree/main/skills/a' })]),
      ),
    ).toThrow(/bare repository/);
    expect(() =>
      validateRegistry(baseReg([makeItem({ gitUrl: 'https://github.com/only-one-segment' })])),
    ).toThrow(/owner\/repo/);
    expect(() => validateRegistry(baseReg([makeItem({ subpath: '../escape' })]))).toThrow(/\.\./);
    expect(() => validateRegistry(baseReg([makeItem({ subpath: '/abs/path' })]))).toThrow(/unsafe path/);
    expect(() => validateRegistry(baseReg([makeItem({ author: '   ' })]))).toThrow(/author/);
    expect(() => validateRegistry(baseReg([makeItem({ name: { en: 'a'.repeat(81) } })]))).toThrow(/name/);
    expect(() => validateRegistry(baseReg([makeItem({ requires: [''] })]))).toThrow(/requires/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({ id: 'official/first', subpath: 'skills/dup' }),
          makeItem({
            id: 'official/second',
            gitUrl: 'https://GITHUB.COM/DashingMonkey/collate-skills',
            subpath: 'skills/dup/',
          }),
        ]),
      ),
    ).toThrow(/Duplicate normalized/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            gitRef: 'main',
            commitSha: 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678',
          }),
        ]),
      ),
    ).toThrow(/floating gitRef/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            gitRef: '1111111111111111111111111111111111111111',
            commitSha: '2222222222222222222222222222222222222222',
          }),
        ]),
      ),
    ).toThrow(/mismatched gitRef and commitSha/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            homepage: ' https://github.com/DashingMonkey/collate-skills ',
          }),
        ]),
      ),
    ).toThrow(/surrounding whitespace/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            gitRef: '3333333333333333333333333333333333333333',
            commitSha: '3333333333333333333333333333333333333333',
          }),
        ]),
      ),
    ).not.toThrow();
    // 社区技能必须锁定 commitSha 或 40 位 SHA gitRef，禁止可变 tag / 分支 / refs/heads/*
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            id: 'community/unpinned-tag',
            tier: 'community',
            gitRef: 'v1.0.0',
          }),
        ]),
      ),
    ).toThrow(/must pin commitSha/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            id: 'community/refs-heads',
            tier: 'community',
            gitRef: 'refs/heads/main',
            commitSha: 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678',
          }),
        ]),
      ),
    ).toThrow(/floating gitRef/);
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            id: 'community/pinned-sha-ref',
            tier: 'community',
            gitRef: '4444444444444444444444444444444444444444',
          }),
        ]),
      ),
    ).not.toThrow();
    expect(() =>
      validateRegistry(
        baseReg([
          makeItem({
            id: 'community/pinned-tag-with-sha',
            tier: 'community',
            gitRef: 'v1.0.0',
            commitSha: 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678',
          }),
        ]),
      ),
    ).not.toThrow();
    // 严格 RFC 3339 日历合法性：拒绝 V8 会自动顺延的非法日期
    expect(() =>
      validateRegistry({
        schemaVersion: 1,
        updatedAt: '2026-02-31T00:00:00Z',
        skills: [],
      }),
    ).toThrow(/RFC 3339/);
    expect(() =>
      validateRegistry({
        schemaVersion: 1,
        updatedAt: '2026-02-29T00:00:00Z',
        skills: [],
      }),
    ).toThrow(/RFC 3339/);
    expect(() =>
      validateRegistry({
        schemaVersion: 1,
        updatedAt: '2024-02-29T23:59:59+08:00',
        skills: [],
      }),
    ).not.toThrow();
  });
});

describe('shared/marketplace.ts pure helpers', () => {
  it('formats catalog versions with a single leading v prefix', () => {
    expect(formatCatalogVersion('1.0.0')).toBe('v1.0.0');
    expect(formatCatalogVersion('v1.0.0')).toBe('v1.0.0');
    expect(formatCatalogVersion('V2.3.4-beta.1')).toBe('v2.3.4-beta.1');
    expect(formatCatalogVersion('vv1.2.3')).toBe('v1.2.3');
    expect(formatCatalogVersion('  v1.5.0  ')).toBe('v1.5.0');
    expect(formatCatalogVersion('v')).toBeNull();
    expect(formatCatalogVersion('   ')).toBeNull();
    expect(formatCatalogVersion(undefined)).toBeNull();
  });

  it('formats marketplace pinned ref cleanly without redundant SHA repetition', () => {
    const sha = 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678';
    expect(formatMarketplacePinnedRef({ gitRef: sha })).toBe('#a1b2c3d');
    expect(formatMarketplacePinnedRef({ gitRef: sha, commitSha: sha })).toBe('#a1b2c3d');
    expect(formatMarketplacePinnedRef({ gitRef: 'v1.2.0', commitSha: sha })).toBe('v1.2.0 (#a1b2c3d)');
    expect(formatMarketplacePinnedRef({ gitRef: 'main' })).toBe('main');
  });
  it('resolves localized text with locale -> en -> zh-CN -> first fallback', () => {
    expect(resolveLocalizedText({ 'zh-CN': '中文', en: 'English' }, 'zh-CN')).toBe('中文');
    expect(resolveLocalizedText({ 'zh-CN': '中文', en: 'English' }, 'en')).toBe('English');
    expect(resolveLocalizedText({ en: 'English Only' }, 'zh-CN')).toBe('English Only');
    expect(resolveLocalizedText({ 'zh-CN': '仅中文' }, 'en')).toBe('仅中文');
    expect(resolveLocalizedText({ ja: '日本語' }, 'en')).toBe('日本語');
    expect(resolveLocalizedText({}, 'en')).toBe('');
  });

  it('normalizes HTTPS git identities isomorphically with Rust', () => {
    expect(normalizeGitIdentity('https://GitHub.com:443/Owner/Repo.GIT/', '/skills//a/')).toBe(
      'https://github.com/Owner/Repo#skills/a',
    );
    expect(normalizeGitIdentity('https://github.com/Owner/Repo', '')).toBe('https://github.com/Owner/Repo#');
    expect(normalizeGitIdentity('http://github.com/Owner/Repo', 'skills/a')).toBeNull();
    expect(normalizeGitIdentity('https://tok@github.com/Owner/Repo', 'skills/a')).toBeNull();
    expect(normalizeGitIdentity('https://github.com/Owner/Repo?foo=1', 'skills/a')).toBeNull();
    expect(normalizeGitIdentity('git@github.com:Owner/Repo.git', 'skills/a')).toBeNull();
  });

  it('matches installed skills by catalogId first, then normalized git identity', () => {
    const item = makeItem();
    const byCatalog = makeSkill({ id: 'u1', catalogId: 'official/security-audit' });
    const byManualGit = makeSkill({
      id: 'u2',
      gitUrl: 'https://GITHUB.COM/DashingMonkey/collate-skills.git',
      subpath: '/skills/security-audit/',
    });
    expect(findInstalledMarketplaceSkill([byManualGit, byCatalog], item)?.id).toBe('u1');
    expect(findInstalledMarketplaceSkill([byManualGit], item)?.id).toBe('u2');
    expect(findInstalledMarketplaceSkill([makeSkill({ id: 'u3' })], item)).toBeUndefined();
  });

  it('compares SemVer 2.0.0 minAppVersion (including prerelease and build metadata) accurately', () => {
    expect(isMinAppVersionSatisfied(undefined, '1.4.0')).toBe(true);
    expect(isMinAppVersionSatisfied('1.4.0', '1.4.0')).toBe(true);
    expect(isMinAppVersionSatisfied('1.4.0', '1.5.0')).toBe(true);
    expect(isMinAppVersionSatisfied('1.4.1', '1.4.0')).toBe(false);
    expect(isMinAppVersionSatisfied('2.0.0', '1.9.9')).toBe(false);
    // SemVer 2.0.0：同核心版本的预发布版优先级低于正式版，但更高核心版本的预发布版满足要求
    expect(isMinAppVersionSatisfied('1.4.0', '1.4.0-beta.1')).toBe(false);
    expect(isMinAppVersionSatisfied('1.4.1', '1.4.1-rc.1')).toBe(false);
    expect(isMinAppVersionSatisfied('1.4.1', '1.4.2-beta.1')).toBe(true);
    expect(isMinAppVersionSatisfied('1.4.0', '1.4.0+build.42')).toBe(true);
    expect(isMinAppVersionSatisfied('1.4.1-rc.2', '1.4.1-rc.10')).toBe(true);
    expect(isMinAppVersionSatisfied('1.4.1-rc.10', '1.4.1-rc.2')).toBe(false);
  });

  it('extracts tags by frequency and filters by query (bilingual + translated tags), tier, and tag', () => {
    const items = [
      makeItem(),
      makeItem({
        id: 'community/react-hooks',
        tier: 'community',
        name: { 'zh-CN': 'React 性能审查', en: 'React Hooks Audit' },
        description: { 'zh-CN': '检查重渲染与依赖', en: 'Audits re-renders and deps' },
        author: 'alice',
        license: 'Apache-2.0',
        tags: ['frontend', 'performance'],
        gitUrl: 'https://github.com/alice/skills',
        gitRef: 'v1.0.0',
        subpath: 'skills/react',
      }),
      makeItem({
        id: 'official/sql-review',
        tags: ['database', 'backend', 'performance'],
        subpath: 'skills/sql',
      }),
    ];

    const tags = extractMarketplaceTags(items);
    expect(tags.slice(0, 2)).toEqual(['backend', 'performance']);
    expect(CONTROLLED_MARKETPLACE_TAGS.length).toBe(14);

    // 按英文名在中文界面搜索也能命中
    expect(
      filterMarketplaceItems(items, {
        query: 'hooks',
        tier: 'all',
        tag: null,
        locale: 'zh-CN',
      }).map((i) => i.id),
    ).toEqual(['community/react-hooks']);

    // 按翻译后的中文标签搜索也能命中
    expect(
      filterMarketplaceItems(items, {
        query: '数据库',
        tier: 'all',
        tag: null,
        locale: 'zh-CN',
        translateTag: (t) => (t === 'database' ? '数据库' : t),
      }).map((i) => i.id),
    ).toEqual(['official/sql-review']);

    // 层级与标签组合筛选
    expect(
      filterMarketplaceItems(items, {
        query: '',
        tier: 'community',
        tag: 'frontend',
        locale: 'en',
      }).map((i) => i.id),
    ).toEqual(['community/react-hooks']);
  });
});
