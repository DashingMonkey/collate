import i18next from 'i18next';
import { initReactI18next } from 'react-i18next';
import { I18N_NAMESPACES, SUPPORTED_LOCALES, i18nResources, type ResolvedLocale } from '../shared/i18n';

function detectInitialLocale(): ResolvedLocale {
  if (typeof window !== 'undefined' && window.collate?.initialLocale === 'en') {
    return 'en';
  }
  return 'zh-CN';
}

const initialLocale = detectInitialLocale();

export const i18n = i18next.createInstance();

void i18n.use(initReactI18next).init({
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

function syncDocumentMetadata(locale: ResolvedLocale) {
  if (typeof document === 'undefined') return;
  document.documentElement.lang = locale;
  document.title = String(i18n.t('common:appTitle'));
}

syncDocumentMetadata(initialLocale);

export function setRendererLocale(locale: ResolvedLocale): void {
  if (i18n.language !== locale) {
    void i18n.changeLanguage(locale);
  }
  syncDocumentMetadata(locale);
}

export default i18n;
