import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  I18N_NAMESPACES,
  createCollateI18n,
  formatAppError,
  formatDiscoveryLimitation,
  i18nResources,
  normalizeLocaleTag,
  parseAiLanguagePreference,
  parseLocalePreference,
  resolveAiLocale,
  resolveLocalePreference,
  resolveSystemLocale,
} from '../shared/i18n';
import {
  DEFAULT_MESSAGE_RULE_PROMPT,
  DEFAULT_MESSAGE_RULE_PROMPT_EN,
  DEFAULT_REVIEW_TEMPLATE_EN,
  DEFAULT_REVIEW_TEMPLATE_ZH,
  LEGACY_DEFAULT_REVIEW_TEMPLATE_EN,
  LEGACY_DEFAULT_REVIEW_TEMPLATE_ZH,
  defaultMessageRulePrompt,
  defaultReviewTemplate,
  extractMessageRulePrompt,
  extractReviewTemplate,
  isBuiltinDefaultMessageRule,
  isBuiltinDefaultReviewTemplate,
} from '../shared/rules';
import { PROVIDER_PRESETS, presetDisplayName } from '../shared/models';
import { normalizeSkillCap } from '../shared/types';

function flattenKeys(obj: Record<string, unknown>, prefix = ''): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, value] of Object.entries(obj)) {
    const next = prefix ? `${prefix}.${key}` : key;
    if (value && typeof value === 'object' && !Array.isArray(value)) {
      Object.assign(out, flattenKeys(value as Record<string, unknown>, next));
    } else {
      out[next] = String(value);
    }
  }
  return out;
}

function extractPlaceholders(template: string): string[] {
  return [...new Set([...template.matchAll(/\{\{(\w+)\}\}/g)].map((m) => m[1]))].sort();
}

describe('locale detection and preference resolution', () => {
  it('normalizes BCP-47 and POSIX locale tags safely via Intl.Locale', () => {
    expect(normalizeLocaleTag('zh-CN')).toBe('zh-CN');
    expect(normalizeLocaleTag('zh-Hans-CN')).toBe('zh-CN');
    expect(normalizeLocaleTag('zh-TW')).toBe('zh-CN');
    expect(normalizeLocaleTag('zh_HK.UTF-8')).toBe('zh-CN');
    expect(normalizeLocaleTag('en')).toBe('en');
    expect(normalizeLocaleTag('en-US')).toBe('en');
    expect(normalizeLocaleTag('en-GB')).toBe('en');
    // macOS 常见组合：英语界面 + 中国大陆地区，必须判为英语而非中文。
    expect(normalizeLocaleTag('en-CN')).toBe('en');
    expect(normalizeLocaleTag('ja-JP')).toBeNull();
    expect(normalizeLocaleTag('fr-FR')).toBeNull();
    expect(normalizeLocaleTag('')).toBeNull();
    expect(normalizeLocaleTag(undefined)).toBeNull();
  });

  it('resolves system locale with env override, preferred list, fallback, and default en', () => {
    expect(resolveSystemLocale(['zh-Hans-CN', 'en-US'], 'zh-CN', 'en')).toBe('en');
    expect(resolveSystemLocale(['en-CN', 'zh-Hans-CN'], 'zh-CN')).toBe('en');
    expect(resolveSystemLocale(['ja-JP', 'zh-Hans-CN'], 'en-US')).toBe('zh-CN');
    expect(resolveSystemLocale(['ja-JP', 'de-DE'], 'zh-CN')).toBe('zh-CN');
    expect(resolveSystemLocale(['ja-JP', 'fr-FR'], 'ja-JP')).toBe('en');
    expect(resolveSystemLocale([], undefined)).toBe('en');
  });

  it('parses UI and AI language preferences with safe defaults', () => {
    expect(parseLocalePreference(undefined)).toBe('system');
    expect(parseLocalePreference('fr')).toBe('system');
    expect(resolveLocalePreference('system', 'en')).toEqual({ preference: 'system', resolved: 'en' });
    expect(resolveLocalePreference('zh-CN', 'en')).toEqual({ preference: 'zh-CN', resolved: 'zh-CN' });
    expect(resolveLocalePreference('en', 'zh-CN')).toEqual({ preference: 'en', resolved: 'en' });

    expect(parseAiLanguagePreference(undefined)).toBe('ui');
    expect(parseAiLanguagePreference('invalid')).toBe('ui');
    expect(resolveAiLocale('ui', 'en')).toBe('en');
    expect(resolveAiLocale('ui', 'zh-CN')).toBe('zh-CN');
    expect(resolveAiLocale('en', 'zh-CN')).toBe('en');
    expect(resolveAiLocale('zh-CN', 'en')).toBe('zh-CN');
  });
});

describe('dictionary parity, placeholders, pluralization and Rust error keys', () => {
  it('keeps 100% key and interpolation placeholder parity between zh-CN and en across all namespaces', () => {
    for (const ns of I18N_NAMESPACES) {
      const zh = flattenKeys(i18nResources['zh-CN'][ns] as unknown as Record<string, unknown>);
      const en = flattenKeys(i18nResources.en[ns] as unknown as Record<string, unknown>);
      expect(Object.keys(en).sort(), `key parity mismatch in namespace ${ns}`).toEqual(
        Object.keys(zh).sort(),
      );
      for (const key of Object.keys(zh)) {
        expect(extractPlaceholders(en[key]), `placeholder mismatch in ${ns}:${key}`).toEqual(
          extractPlaceholders(zh[key]),
        );
      }
    }
  });

  it('renders pluralized keys accurately in both zh-CN and en', () => {
    const zh = createCollateI18n('zh-CN');
    const en = createCollateI18n('en');
    expect(zh.t('common:counts.repos', { count: 1 })).toBe('1 个仓库');
    expect(zh.t('common:counts.repos', { count: 3 })).toBe('3 个仓库');
    expect(en.t('common:counts.repos', { count: 1 })).toBe('1 repo');
    expect(en.t('common:counts.repos', { count: 3 })).toBe('3 repos');
    expect(en.t('common:counts.files', { count: 1 })).toBe('1 file');
    expect(en.t('common:counts.files', { count: 5 })).toBe('5 files');
  });

  it('covers every i18n key emitted by Rust core and src-tauri in both zh-CN and en dictionaries', async () => {
    const rustFiles: string[] = [];
    async function walk(dir: string) {
      for (const entry of await readdir(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) await walk(full);
        else if (entry.name.endsWith('.rs')) rustFiles.push(full);
      }
    }
    await walk(path.resolve('core/src'));
    await walk(path.resolve('engine/src'));
    await walk(path.resolve('src-tauri/src'));
    const zhErrors = flattenKeys(i18nResources['zh-CN'].errors as unknown as Record<string, unknown>);
    const enErrors = flattenKeys(i18nResources.en.errors as unknown as Record<string, unknown>);
    const zhDesktop = flattenKeys(i18nResources['zh-CN'].desktop as unknown as Record<string, unknown>);
    const enDesktop = flattenKeys(i18nResources.en.desktop as unknown as Record<string, unknown>);
    const errorKeys = new Set<string>();
    const desktopKeys = new Set<string>();
    for (const file of rustFiles) {
      const text = await readFile(file, 'utf8');
      for (const match of text.matchAll(/AppError::i18n\(\s*"[^"]+"\s*,\s*"([a-zA-Z0-9_.-]+)"/g)) {
        errorKeys.add(match[1]);
      }
      for (const match of text.matchAll(/invalid_i18n\(\s*"([a-zA-Z0-9_.-]+)"/g)) {
        errorKeys.add(match[1]);
      }
      for (const match of text.matchAll(/collate_error\(\s*"[^"]+"\s*,\s*"([a-zA-Z0-9_.-]+)"/g)) {
        errorKeys.add(match[1]);
      }
      for (const match of text.matchAll(/error_t\(\s*"([a-zA-Z0-9_.-]+)"/g)) {
        errorKeys.add(match[1]);
      }
      for (const match of text.matchAll(/desktop_t(?:_params)?\(\s*"([a-zA-Z0-9_.-]+)"/g)) {
        desktopKeys.add(match[1]);
      }
      for (const match of text.matchAll(/ai_t\(\s*"(desktop|errors)"\s*,\s*"([a-zA-Z0-9_.-]+)"/g)) {
        if (match[1] === 'desktop') desktopKeys.add(match[2]);
        else errorKeys.add(match[2]);
      }
    }
    expect(errorKeys.size).toBeGreaterThan(40);
    expect(desktopKeys.size).toBeGreaterThan(20);
    for (const key of errorKeys) {
      expect(zhErrors[key], `missing zh-CN errors key: ${key}`).toBeTruthy();
      expect(enErrors[key], `missing en errors key: ${key}`).toBeTruthy();
    }
    for (const key of desktopKeys) {
      expect(zhDesktop[key], `missing zh-CN desktop key: ${key}`).toBeTruthy();
      expect(enDesktop[key], `missing en desktop key: ${key}`).toBeTruthy();
    }
  });

  it('formats structured AppError and discovery limitations in active locale with safe fallbacks', () => {
    const zh = createCollateI18n('zh-CN');
    const en = createCollateI18n('en');

    const err = {
      code: 'AUTH_REQUIRED',
      message: 'raw fallback',
      i18nKey: 'provider.authFailed',
      params: { status: '401' },
    };
    expect(formatAppError(err, zh.t)).toContain('HTTP 401');
    expect(formatAppError(err, en.t)).toContain('HTTP 401');
    expect(formatAppError(err, en.t)).toMatch(/authentication failed/i);

    expect(formatAppError({ code: 'UNKNOWN', message: 'custom raw text' }, en.t)).toBe('custom raw text');
    expect(formatAppError({ code: 'UNKNOWN', i18nKey: 'nonexistent.key', message: 'fallback' }, en.t)).toBe(
      'fallback',
    );
    expect(formatAppError(null, en.t)).toBe('Operation failed');

    const one = formatAppError(
      { code: 'WORKTREE_DIRTY', i18nKey: 'git.hardResetDirty', params: { count: '1' } },
      en.t,
    );
    const many = formatAppError(
      { code: 'WORKTREE_DIRTY', i18nKey: 'git.hardResetDirty', params: { count: '3' } },
      en.t,
    );
    expect(one).toContain('1 tracked file has');
    expect(many).toContain('3 tracked files have');

    const conflictOne = formatAppError(
      {
        code: 'UNTRACKED_CONFLICT',
        i18nKey: 'git.hardResetUntrackedConflict',
        params: { count: '1', paths: 'original.txt' },
      },
      en.t,
    );
    const conflictMany = formatAppError(
      {
        code: 'UNTRACKED_CONFLICT',
        i18nKey: 'git.hardResetUntrackedConflict',
        params: { count: '2', paths: 'a.txt, b.txt' },
      },
      en.t,
    );
    expect(conflictOne).toContain('1 path');
    expect(conflictOne).toContain('original.txt');
    expect(conflictMany).toContain('2 paths');
    expect(conflictMany).toContain('a.txt, b.txt');

    expect(formatDiscoveryLimitation('扫描达到工程限制，可重新扫描或打开更小目录', en.t)).toContain(
      'engineering limits',
    );
    expect(formatDiscoveryLimitation('未继续扫描深层目录：a/b/c', en.t)).toContain('a/b/c');
    expect(formatDiscoveryLimitation('custom limitation', en.t)).toBe('custom limitation');
  });
});

describe('bilingual built-in default rules, presets, and skill capabilities', () => {
  it('switches unmodified built-in commit message and review rules to active AI locale without touching custom rules', () => {
    expect(defaultMessageRulePrompt('zh-CN')).toBe(DEFAULT_MESSAGE_RULE_PROMPT);
    expect(defaultMessageRulePrompt('en')).toBe(DEFAULT_MESSAGE_RULE_PROMPT_EN);
    expect(isBuiltinDefaultMessageRule(DEFAULT_MESSAGE_RULE_PROMPT)).toBe(true);
    expect(isBuiltinDefaultMessageRule(DEFAULT_MESSAGE_RULE_PROMPT_EN)).toBe(true);
    expect(isBuiltinDefaultMessageRule('Custom commit message policy')).toBe(false);

    // SQLite 初始种子保存的中文默认规则，在英文 AI 语言下应自动切换为英文默认规则。
    expect(extractMessageRulePrompt({ prompt: DEFAULT_MESSAGE_RULE_PROMPT }, 'en')).toBe(
      DEFAULT_MESSAGE_RULE_PROMPT_EN,
    );
    expect(extractMessageRulePrompt({ prompt: DEFAULT_MESSAGE_RULE_PROMPT_EN }, 'zh-CN')).toBe(
      DEFAULT_MESSAGE_RULE_PROMPT,
    );
    expect(extractMessageRulePrompt({ prompt: 'Custom commit format' }, 'en')).toBe('Custom commit format');
    expect(extractMessageRulePrompt(undefined, 'en')).toBe(DEFAULT_MESSAGE_RULE_PROMPT_EN);

    expect(defaultReviewTemplate('zh-CN')).toBe(DEFAULT_REVIEW_TEMPLATE_ZH);
    expect(defaultReviewTemplate('en')).toBe(DEFAULT_REVIEW_TEMPLATE_EN);
    expect(isBuiltinDefaultReviewTemplate(DEFAULT_REVIEW_TEMPLATE_ZH)).toBe(true);
    expect(isBuiltinDefaultReviewTemplate(DEFAULT_REVIEW_TEMPLATE_EN)).toBe(true);
    expect(extractReviewTemplate({ template: DEFAULT_REVIEW_TEMPLATE_ZH }, 'en')).toBe(
      DEFAULT_REVIEW_TEMPLATE_EN,
    );
    // 旧版 SQLite 种子保存的未修改中/英文默认模板应自动升级为新版默认模板
    expect(extractReviewTemplate({ template: LEGACY_DEFAULT_REVIEW_TEMPLATE_ZH }, 'zh-CN')).toBe(
      DEFAULT_REVIEW_TEMPLATE_ZH,
    );
    expect(extractReviewTemplate({ template: LEGACY_DEFAULT_REVIEW_TEMPLATE_EN }, 'zh-CN')).toBe(
      DEFAULT_REVIEW_TEMPLATE_ZH,
    );
    expect(extractReviewTemplate({ template: LEGACY_DEFAULT_REVIEW_TEMPLATE_EN }, 'en')).toBe(
      DEFAULT_REVIEW_TEMPLATE_EN,
    );
    expect(extractReviewTemplate({ template: 'Only check SQL injections.' }, 'en')).toBe(
      'Only check SQL injections.',
    );
  });

  it('localizes preset display names and normalizes legacy Chinese skill capabilities', () => {
    const en = createCollateI18n('en');
    const custom = PROVIDER_PRESETS.find((p) => p.id === 'compatible')!;
    expect(presetDisplayName(custom, en.t)).toBe('Custom OpenAI-Compatible');
    const gemini = PROVIDER_PRESETS.find((p) => p.id === 'gemini')!;
    expect(presetDisplayName(gemini, en.t)).toBe('Google Gemini');
    expect(normalizeSkillCap('只读工具')).toBe('readonly');
    expect(normalizeSkillCap('子代理')).toBe('subagent');
    expect(normalizeSkillCap('Bash')).toBe('bash');
    expect(normalizeSkillCap('写文件')).toBe('write');
    expect(normalizeSkillCap('交互提问')).toBe('interactive');
    expect(normalizeSkillCap('沙箱')).toBe('sandbox');
    expect(normalizeSkillCap('readonly')).toBe('readonly');
    expect(normalizeSkillCap('unknown')).toBeNull();
  });
});
