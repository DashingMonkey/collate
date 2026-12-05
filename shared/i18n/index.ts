import i18next, { type i18n, type TFunction } from 'i18next';
import zhCommon from './locales/zh-CN/common.json';
import zhWorkbench from './locales/zh-CN/workbench.json';
import zhSettings from './locales/zh-CN/settings.json';
import zhDesktop from './locales/zh-CN/desktop.json';
import zhErrors from './locales/zh-CN/errors.json';
import enCommon from './locales/en/common.json';
import enWorkbench from './locales/en/workbench.json';
import enSettings from './locales/en/settings.json';
import enDesktop from './locales/en/desktop.json';
import enErrors from './locales/en/errors.json';

export const SUPPORTED_LOCALES = ['zh-CN', 'en'] as const;
export type ResolvedLocale = (typeof SUPPORTED_LOCALES)[number];
export type LocalePreference = 'system' | ResolvedLocale;
export type AiLanguagePreference = 'ui' | ResolvedLocale;

export const I18N_NAMESPACES = ['common', 'workbench', 'settings', 'desktop', 'errors'] as const;
export type I18nNamespace = (typeof I18N_NAMESPACES)[number];

export const i18nResources = {
  'zh-CN': {
    common: zhCommon,
    workbench: zhWorkbench,
    settings: zhSettings,
    desktop: zhDesktop,
    errors: zhErrors,
  },
  en: {
    common: enCommon,
    workbench: enWorkbench,
    settings: enSettings,
    desktop: enDesktop,
    errors: enErrors,
  },
} as const;

export type I18nResources = (typeof i18nResources)['en'];

/**
 * 将任意 BCP-47 / POSIX 语言标签归一化为应用支持的语种；无法匹配时返回 null。
 * 参考 VS Code / Electron 实践：优先用标准 Intl.Locale.maximize() 提取主语言，
 * 避免 macOS 下 `en-CN`、`zh-Hans-CN`、`zh_TW` 等标签被粗暴子串误判。
 */
export function normalizeLocaleTag(raw?: string | null): ResolvedLocale | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const cleaned = trimmed.split('.')[0].replaceAll('_', '-');
  if (!cleaned) return null;
  try {
    const parsed = new Intl.Locale(cleaned).maximize();
    if (parsed.language === 'zh') return 'zh-CN';
    if (parsed.language === 'en') return 'en';
    return null;
  } catch {
    if (/^zh(?:$|[-_])/i.test(cleaned)) return 'zh-CN';
    if (/^en(?:$|[-_])/i.test(cleaned)) return 'en';
    return null;
  }
}

/**
 * 按操作系统语言偏好列表解析首次启动默认语言：
 * 1. 若存在显式环境变量覆盖（COLLATE_LOCALE），优先采用；
 * 2. 顺序遍历 app.getPreferredSystemLanguages()；
 * 3. 回退 app.getLocale()；
 * 4. 均未命中（如日/法/德等）时统一回退国际通用英语 'en'。
 */
export function resolveSystemLocale(
  preferredLanguages: readonly (string | null | undefined)[] = [],
  fallbackLocale?: string | null,
  envOverride?: string | null,
): ResolvedLocale {
  const fromEnv = normalizeLocaleTag(envOverride);
  if (fromEnv) return fromEnv;
  for (const tag of preferredLanguages) {
    const hit = normalizeLocaleTag(tag);
    if (hit) return hit;
  }
  const fromFallback = normalizeLocaleTag(fallbackLocale);
  if (fromFallback) return fromFallback;
  return 'en';
}

export function parseLocalePreference(value: unknown): LocalePreference {
  if (value === 'zh-CN' || value === 'en' || value === 'system') return value;
  return 'system';
}

export function resolveLocalePreference(
  value: unknown,
  systemLocale: ResolvedLocale,
): { preference: LocalePreference; resolved: ResolvedLocale } {
  const preference = parseLocalePreference(value);
  return {
    preference,
    resolved: preference === 'system' ? systemLocale : preference,
  };
}

export function parseAiLanguagePreference(value: unknown): AiLanguagePreference {
  if (value === 'zh-CN' || value === 'en' || value === 'ui') return value;
  return 'ui';
}

export function resolveAiLocale(preference: AiLanguagePreference, uiLocale: ResolvedLocale): ResolvedLocale {
  return preference === 'ui' ? uiLocale : preference;
}

/** 创建同步就绪、完全离线的 i18next 实例（Main 与 Renderer 共享同一套词典）。 */
export function createCollateI18n(initialLocale: ResolvedLocale = 'zh-CN'): i18n {
  const instance = i18next.createInstance();
  void instance.init({
    lng: initialLocale,
    fallbackLng: 'en',
    supportedLngs: [...SUPPORTED_LOCALES],
    ns: [...I18N_NAMESPACES],
    defaultNS: 'common',
    resources: i18nResources,
    initAsync: false,
    interpolation: { escapeValue: false },
    returnNull: false,
  });
  return instance;
}

export interface ErrorLike {
  code?: string;
  message?: string;
  i18nKey?: string;
  params?: Record<string, string | number | undefined>;
}

/** 统一渲染结构化 AppError / CollateError：优先按 i18nKey + params 翻译，缺失时回退原始 message。 */
export function formatAppError(error: unknown, t: TFunction): string {
  if (error && typeof error === 'object') {
    const e = error as ErrorLike;
    if (typeof e.i18nKey === 'string' && e.i18nKey.trim()) {
      const params: Record<string, string | number | undefined> = { ...(e.params ?? {}) };
      // 后端参数统一是字符串；i18next 只有拿到数字 count 才会走 _one/_other。
      if (typeof params.count === 'string' && params.count.trim() !== '') {
        const count = Number(params.count);
        if (Number.isFinite(count)) params.count = count;
      }
      const translated = t(`errors:${e.i18nKey}`, {
        ...params,
        defaultValue: '',
      });
      if (translated) return translated;
    }
    if (typeof e.message === 'string' && e.message.trim()) {
      return e.message;
    }
  }
  if (typeof error === 'string' && error.trim()) return error;
  return t('errors:generic.operationFailed');
}

/** 将 Rust Core 返回的 discovery.limitations 文本条目映射为当前语言（兼容结构化与旧中文原文）。 */
export function formatDiscoveryLimitation(raw: string, t: TFunction): string {
  if (raw === '扫描达到工程限制，可重新扫描或打开更小目录') {
    return t('errors:discovery.scanLimitReached');
  }
  if (raw === '当前目录位于外部仓库内部；请打开仓库根目录，未扩大访问范围') {
    return t('errors:discovery.insideOuterRepo');
  }
  if (raw.startsWith('未继续扫描深层目录：')) {
    return t('errors:discovery.depthLimit', { path: raw.slice('未继续扫描深层目录：'.length) });
  }
  if (raw.startsWith('无法读取目录：')) {
    return t('errors:discovery.cannotReadDir', { path: raw.slice('无法读取目录：'.length) });
  }
  if (raw.startsWith('无法读取目录条目：')) {
    return t('errors:discovery.cannotReadEntry', { path: raw.slice('无法读取目录条目：'.length) });
  }
  return raw;
}
