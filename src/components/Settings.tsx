import {
  createContext,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { useTranslation } from 'react-i18next';
import {
  Check,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  SlidersHorizontal,
  Sparkles,
  Terminal,
  Trash2,
  Volume2,
  X,
  Zap,
} from 'lucide-react';
import { formatAppError, resolveAiLocale } from '../../shared/i18n';
import type {
  AiLanguagePreference,
  CliInstallStatus,
  LocalePreference,
  ModelSettings,
  Profile,
  ProfileAuthMode,
  ProfileConfig,
  RemoteModelInfo,
  Rule,
  ThinkingMode,
} from '../../shared/types';
import {
  DEFAULT_RULE_INFER_LIMIT,
  defaultMessageRulePrompt,
  extractMessageRulePrompt,
} from '../../shared/rules';
import {
  CONTEXT_TOKEN_PRESETS,
  DEFAULT_EXCLUSIONS,
  DEFAULT_MAX_CONCURRENCY,
  DEFAULT_MAX_INPUT_BYTES,
  DEFAULT_MAX_OUTPUT_TOKENS,
  DEFAULT_MAX_TOOL_CALLS,
  DEFAULT_TIMEOUT_SECONDS,
  MAX_CONTEXT_TOKENS_CEILING,
  MAX_MAX_CONCURRENCY,
  MAX_OUTPUT_TOKENS_CEILING,
  MIN_CONTEXT_TOKENS,
  MIN_MAX_CONCURRENCY,
  MIN_OUTPUT_TOKENS,
  OUTPUT_TOKEN_PRESETS,
  PROVIDER_PRESETS,
  buildPresetConfig,
  deriveProviderInputBytes,
  findPreset,
  formatBytes,
  formatContextTokens,
  isProfileReady,
  lookupModelSpec,
  normalizeMaxConcurrency,
  presetDisplayName,
  thinkingEffortShortKey,
  previewChatEndpoint,
  profileModels,
  resolveEffectiveModelConfig,
  sanitizeModelSettings,
  type EffectiveValueSource,
  type ProviderPreset,
} from '../../shared/models';
import { i18n } from '../i18n';
import { useModalDialog } from '../dialog';
import { MOTION_EASE, REDUCED_FADE_MS, applyStretchClip, prefersReducedMotion, safeAnimate } from '../motion';
import { call, useApp } from '../state';
import { ACCENT_THEMES, fullPath } from '../workbench';
import { Collapsible } from './Collapsible';
import { InfoTip } from './InfoTip';
import { confirmDialog } from './ConfirmDialog';
import { ScrollArea } from './ScrollArea';
import { Segmented } from './Segmented';
import { SkillsSettings } from './SkillsSettings';
import { Select } from './Select';

const ModalCloseContext = createContext<(() => void) | null>(null);

export function Modal({
  title,
  close,
  beforeClose,
  initialFocusSelector,
  children,
  wide = false,
  className = '',
}: {
  title: string;
  close: () => void;
  beforeClose?: () => boolean | Promise<boolean>;
  initialFocusSelector?: string;
  children: React.ReactNode;
  wide?: boolean;
  className?: string;
}) {
  const { t } = useTranslation('common');
  const titleId = useId();
  const ref = useRef<HTMLDialogElement>(null);
  const confirmingRef = useRef(false);
  const { requestClose } = useModalDialog(ref, {
    initialFocusSelector,
    contentSelector: '.modal-tabs, .settings-body-area, .rule-body',
  });
  const handleClose = () => {
    if (!beforeClose) {
      requestClose(close);
      return;
    }
    if (confirmingRef.current) return;
    const verdict = beforeClose();
    if (typeof verdict === 'boolean') {
      if (verdict) requestClose(close);
      return;
    }
    confirmingRef.current = true;
    void verdict
      .then((ok) => {
        if (ok) requestClose(close);
      })
      .finally(() => {
        confirmingRef.current = false;
      });
  };
  return (
    <dialog
      ref={ref}
      tabIndex={-1}
      aria-labelledby={titleId}
      className={`modal ${wide ? 'wide' : ''} ${className}`.trim()}
      onCancel={(e) => {
        e.preventDefault();
        handleClose();
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) handleClose();
      }}
    >
      <header>
        <h2 id={titleId}>{title}</h2>
        <button className="icon-btn" aria-label={t('actions.close')} onClick={handleClose}>
          <X size={16} />
        </button>
      </header>
      <ModalCloseContext.Provider value={handleClose}>{children}</ModalCloseContext.Provider>
    </dialog>
  );
}

const defaultConfig: ProfileConfig = {
  provider: 'compatible',
  baseUrl: '',
  authMode: 'stored',
  model: '',
  models: [],
  maxInputBytes: DEFAULT_MAX_INPUT_BYTES,
  maxOutputTokens: DEFAULT_MAX_OUTPUT_TOKENS,
  maxToolCalls: DEFAULT_MAX_TOOL_CALLS,
  maxConcurrency: DEFAULT_MAX_CONCURRENCY,
  timeoutSeconds: DEFAULT_TIMEOUT_SECONDS,
  exclusions: [...DEFAULT_EXCLUSIONS],
  thinking: 'default',
};
const ENV_VAR_PATTERN = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
function isAllowedEnvVar(name: string): boolean {
  const trimmed = name.trim();
  return (
    ENV_VAR_PATTERN.test(trimmed) && (/(?:^|_)API_?KEY(?:_|$)/i.test(trimmed) || /^COLLATE_/i.test(trimmed))
  );
}

/**
 * 数字输入允许暂时清空/输入中间态，失焦时才校验并提交。
 * 直接 `+e.target.value` 会把空串写成 0；只读受控回显又会让用户无法清空重输。
 */
function NumberField({
  value,
  min,
  max,
  onCommit,
}: {
  value: number;
  min?: number;
  max?: number;
  onCommit: (value: number) => void;
}) {
  const [text, setText] = useState(String(value));
  useEffect(() => setText(String(value)), [value]);
  function commit() {
    const next = Number(text);
    if (text.trim() === '' || !Number.isFinite(next)) {
      setText(String(value));
      return;
    }
    const clamped = Math.max(min ?? -Infinity, Math.min(max ?? Infinity, Math.round(next)));
    setText(String(clamped));
    if (clamped !== value) onCommit(clamped);
  }
  return (
    <input
      type="number"
      min={min}
      max={max}
      value={text}
      onChange={(event) => setText(event.target.value)}
      onBlur={commit}
      onKeyDown={(event) => {
        if (event.key === 'Enter') event.currentTarget.blur();
      }}
    />
  );
}

/** 可留空的数字输入：清空失焦即清除覆盖值并回退自动识别；输入有效值则按范围钳制提交。 */
function OptionalNumberField({
  value,
  min,
  max,
  step,
  placeholder,
  onCommit,
}: {
  value?: number;
  min?: number;
  max?: number;
  step?: number;
  placeholder?: string;
  onCommit: (value: number | undefined) => void;
}) {
  const [text, setText] = useState(value != null ? String(value) : '');
  useEffect(() => setText(value != null ? String(value) : ''), [value]);
  function commit() {
    const trimmed = text.trim();
    if (trimmed === '') {
      if (value != null) onCommit(undefined);
      return;
    }
    const next = Number(trimmed);
    if (!Number.isFinite(next) || next <= 0) {
      setText(value != null ? String(value) : '');
      return;
    }
    const clamped = Math.max(min ?? -Infinity, Math.min(max ?? Infinity, Math.round(next)));
    setText(String(clamped));
    if (clamped !== value) onCommit(clamped);
  }
  return (
    <input
      className="mono"
      type="number"
      min={min}
      max={max}
      step={step}
      value={text}
      placeholder={placeholder}
      onChange={(event) => setText(event.target.value)}
      onBlur={commit}
      onKeyDown={(event) => {
        if (event.key === 'Enter') event.currentTarget.blur();
      }}
    />
  );
}

export type SettingsTab = 'skills' | 'providers' | 'git' | 'application';

const SETTINGS_TAB_ORDER: readonly SettingsTab[] = ['skills', 'providers', 'git', 'application'];

export function Settings({ close, initialTab = 'skills' }: { close: () => void; initialTab?: SettingsTab }) {
  const { t } = useTranslation(['settings', 'common', 'errors']);
  const profiles = useApp((s) => s.profiles);
  const profileId = useApp((s) => s.profileId);
  const selectedModel = useApp((s) => s.selectedModel);
  const globalExclusions = useApp((s) => s.exclusions);
  const capabilities = useApp((s) => s.capabilities);
  const workspaces = useApp((s) => s.workspaces);
  const activeId = useApp((s) => s.activeId);
  const repositories = useApp((s) => s.repositories);
  const theme = useApp((s) => s.theme);
  const accent = useApp((s) => s.accent);
  const locale = useApp((s) => s.locale);
  const resolvedLocale = useApp((s) => s.resolvedLocale);
  const aiLanguage = useApp((s) => s.aiLanguage);
  const soundEnabled = useApp((s) => s.soundEnabled);
  const activeWorkspace = workspaces.find((w) => w.id === activeId);
  const aiLocale = resolveAiLocale(aiLanguage, resolvedLocale);
  const defaultCommitRulePrompt = defaultMessageRulePrompt(aiLocale);

  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const tabBarRef = useRef<HTMLElement>(null);
  const tabIndicatorRef = useRef<HTMLSpanElement>(null);
  const tabBodyRef = useRef<HTMLDivElement>(null);
  const prevTabBtnRef = useRef<HTMLButtonElement | null>(null);
  const prevTabIdxRef = useRef(Math.max(0, SETTINGS_TAB_ORDER.indexOf(initialTab)));

  useLayoutEffect(() => {
    const bar = tabBarRef.current;
    const ind = tabIndicatorRef.current;
    if (!bar || !ind) return;
    const activeBtn = bar.querySelector<HTMLButtonElement>('button.active');
    const prevBtn = prevTabBtnRef.current;
    applyStretchClip(bar, ind, prevBtn, activeBtn, {
      padX: 10,
      radius: 2,
      barOnly: true,
      animate: Boolean(prevBtn && prevBtn !== activeBtn),
    });
    prevTabBtnRef.current = activeBtn;

    const nextIdx = SETTINGS_TAB_ORDER.indexOf(tab);
    const prevIdx = prevTabIdxRef.current;
    if (prevBtn && prevIdx !== nextIdx) {
      const pane = tabBodyRef.current?.firstElementChild as HTMLElement | null;
      const dir = nextIdx > prevIdx ? 1 : -1;
      safeAnimate(
        pane,
        prefersReducedMotion()
          ? [{ opacity: 0 }, { opacity: 1 }]
          : [
              { opacity: 0, transform: `translate3d(${dir * 16}px, 0, 0)` },
              { opacity: 1, transform: 'translate3d(0, 0, 0)' },
            ],
        { duration: prefersReducedMotion() ? REDUCED_FADE_MS : 230, easing: MOTION_EASE },
      );
    }
    prevTabIdxRef.current = nextIdx;
  }, [tab]);

  useEffect(() => {
    const bar = tabBarRef.current;
    const ind = tabIndicatorRef.current;
    if (!bar || !ind || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      const activeBtn = bar.querySelector<HTMLButtonElement>('button.active');
      applyStretchClip(bar, ind, null, activeBtn, {
        padX: 10,
        radius: 2,
        barOnly: true,
        animate: false,
      });
    });
    ro.observe(bar);
    return () => ro.disconnect();
  }, []);
  const [selected, setSelected] = useState<string | undefined>(() => {
    const initial = useApp.getState().profiles;
    const current = useApp.getState().profileId;
    return initial.find((p) => p.id === current)?.id ?? initial[0]?.id;
  });
  const [name, setName] = useState(() => {
    const initial = useApp.getState().profiles;
    const current = useApp.getState().profileId;
    return (initial.find((p) => p.id === current) ?? initial[0])?.name ?? '';
  });
  const [config, setConfig] = useState<ProfileConfig>(() => {
    const initial = useApp.getState().profiles;
    const current = useApp.getState().profileId;
    const chosen = initial.find((p) => p.id === current) ?? initial[0];
    return chosen
      ? { ...defaultConfig, ...chosen.config, models: profileModels(chosen.config) }
      : { ...defaultConfig };
  });
  const [key, setKey] = useState('');
  const [clearKey, setClearKey] = useState(false);
  const [showKey, setShowKey] = useState(false);
  const [confirmEnvOrigin, setConfirmEnvOrigin] = useState(false);
  const [busy, setBusy] = useState(false);
  const [globalMsgRule, setGlobalMsgRule] = useState<Rule | null>(null);
  const [globalMsgPrompt, setGlobalMsgPrompt] = useState('');
  const globalMsgDirtyRef = useRef(false);

  useEffect(() => {
    if (tab !== 'git') return;
    let alive = true;
    void call(window.collate.rules.get({ repoId: null, kind: 'message' }))
      .then((rule) => {
        if (!alive) return;
        setGlobalMsgRule(rule);
        if (!globalMsgDirtyRef.current) {
          setGlobalMsgPrompt(extractMessageRulePrompt(rule.content, aiLocale));
        }
      })
      .catch(useApp.getState().setError);
    return () => {
      alive = false;
    };
  }, [tab, aiLocale]);
  const [fetchingModels, setFetchingModels] = useState(false);
  const [remoteModels, setRemoteModels] = useState<RemoteModelInfo[]>([]);
  const [remoteModelsOpen, setRemoteModelsOpen] = useState(false);
  const remoteModelsOpenRef = useRef(false);
  remoteModelsOpenRef.current = remoteModelsOpen;
  const [remoteFilter, setRemoteFilter] = useState('');
  const [manualModel, setManualModel] = useState('');
  const [expandedModel, setExpandedModel] = useState<string | null>(null);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [providerFormKey, setProviderFormKey] = useState(0);
  const advancedPanelId = useId();
  const [exclusionText, setExclusionText] = useState(() => globalExclusions.join('\n'));

  useEffect(() => {
    setExclusionText(globalExclusions.join('\n'));
  }, [globalExclusions]);

  const selectedProfile = profiles.find((p) => p.id === selected);
  const activePreset = useMemo(
    () => findPreset(config.presetId, config.provider, config.baseUrl),
    [config.presetId, config.provider, config.baseUrl],
  );
  const enabledModels = useMemo(() => profileModels(config), [config]);
  const endpointPreview = useMemo(() => previewChatEndpoint(config.baseUrl), [config.baseUrl]);
  const originChanged = useMemo(() => {
    const prevRaw = selectedProfile?.config.baseUrl?.trim();
    const nextRaw = config.baseUrl.trim();
    if (!prevRaw || !nextRaw) return false;
    try {
      return new URL(prevRaw).origin !== new URL(nextRaw).origin;
    } catch {
      return false;
    }
  }, [selectedProfile?.config.baseUrl, config.baseUrl]);
  const remoteCtxMap = useMemo(
    () => new Map(remoteModels.map((m) => [m.id, m.contextTokens])),
    [remoteModels],
  );
  const filteredRemoteModels = useMemo(() => {
    const q = remoteFilter.trim().toLowerCase();
    return q ? remoteModels.filter((m) => m.id.toLowerCase().includes(q)) : remoteModels;
  }, [remoteModels, remoteFilter]);

  function pick(profile?: Profile) {
    setSelected(profile?.id);
    setName(profile?.name ?? '');
    setConfig(
      profile
        ? {
            ...defaultConfig,
            ...profile.config,
            authMode: profile.config.authMode ?? 'stored',
            models: profileModels(profile.config),
          }
        : { ...defaultConfig, exclusions: [...globalExclusions] },
    );
    setKey('');
    setClearKey(false);
    setShowKey(false);
    setRemoteModelsOpen(false);
    setRemoteModels([]);
    setRemoteFilter('');
    setManualModel('');
    setExpandedModel(null);
    setProviderFormKey((n) => n + 1);
  }

  function applyPreset(preset: ProviderPreset) {
    setSelected(undefined);
    setName(presetDisplayName(preset, t));
    setConfig(buildPresetConfig(preset, globalExclusions));
    setKey('');
    setClearKey(false);
    setShowKey(false);
    setRemoteModelsOpen(false);
    setRemoteModels([]);
    setRemoteFilter('');
    setManualModel('');
    setExpandedModel(null);
    setProviderFormKey((n) => n + 1);
  }

  const update = (patch: Partial<ProfileConfig>) => setConfig((c) => ({ ...c, ...patch }));
  const authMode: ProfileAuthMode = config.authMode ?? 'stored';
  const envOriginNeedsConfirm = Boolean(
    selectedProfile &&
    (selectedProfile.config.authMode ?? 'stored') === 'env' &&
    authMode === 'env' &&
    originChanged &&
    Boolean((selectedProfile.config.envVar ?? '').trim()) &&
    (selectedProfile.config.envVar ?? '').trim() === (config.envVar ?? '').trim(),
  );

  useEffect(() => {
    setConfirmEnvOrigin(false);
  }, [selected, config.baseUrl, config.envVar, authMode]);

  function setAuthMode(next: ProfileAuthMode) {
    setConfig((c) => ({
      ...c,
      authMode: next,
      ...(next === 'env' ? { envVar: c.envVar || activePreset?.defaultEnvVar || '' } : {}),
    }));
    if (next !== 'stored') {
      setKey('');
      setClearKey(false);
      setShowKey(false);
      setConfirmEnvOrigin(false);
    }
  }

  function setDefaultModel(modelId: string) {
    setConfig((c) => ({ ...c, model: modelId }));
  }

  function updateModelSetting(modelId: string, patch: Partial<ModelSettings>) {
    setConfig((c) => {
      const prevMap = c.modelSettings ?? {};
      const nextEntry: ModelSettings = { ...prevMap[modelId], ...patch };
      if (nextEntry.contextTokens == null) {
        delete nextEntry.contextTokens;
        delete nextEntry.contextSource;
      }
      if (nextEntry.maxOutputTokens == null) {
        delete nextEntry.maxOutputTokens;
      }
      if (nextEntry.thinking == null) {
        delete nextEntry.thinking;
      }
      if (nextEntry.toolsEnabled == null) {
        delete nextEntry.toolsEnabled;
      }
      if (nextEntry.maxConcurrency == null) {
        delete nextEntry.maxConcurrency;
      }
      const nextMap: Record<string, ModelSettings> = { ...prevMap };
      if (Object.keys(nextEntry).length > 0) {
        nextMap[modelId] = nextEntry;
      } else {
        delete nextMap[modelId];
      }
      return {
        ...c,
        modelSettings: Object.keys(nextMap).length > 0 ? nextMap : undefined,
      };
    });
  }

  function resetModelSetting(modelId: string) {
    const remoteCtx = remoteCtxMap.get(modelId);
    const builtin = lookupModelSpec(modelId);
    setConfig((c) => {
      const nextMap: Record<string, ModelSettings> = { ...(c.modelSettings ?? {}) };
      if (remoteCtx && remoteCtx > 0 && (!builtin || builtin.contextTokens !== remoteCtx)) {
        nextMap[modelId] = { contextTokens: remoteCtx, contextSource: 'remote' };
      } else {
        delete nextMap[modelId];
      }
      return {
        ...c,
        modelSettings: Object.keys(nextMap).length > 0 ? nextMap : undefined,
      };
    });
  }

  function addModel(modelId: string, remoteCtx?: number) {
    const id = modelId.trim();
    if (!id) return;
    const builtin = lookupModelSpec(id);
    setConfig((c) => {
      const currentList = profileModels(c);
      const nextList = currentList.includes(id) ? currentList : [...currentList, id];
      const nextDefault = c.model || id;
      let nextModelSettings = c.modelSettings;
      if (remoteCtx && remoteCtx > 0 && (!builtin || builtin.contextTokens !== remoteCtx)) {
        const existing = c.modelSettings?.[id];
        if (!existing?.contextTokens) {
          nextModelSettings = {
            ...(c.modelSettings ?? {}),
            [id]: { ...existing, contextTokens: remoteCtx, contextSource: 'remote' },
          };
        }
      }
      return {
        ...c,
        model: nextDefault,
        models: nextList,
        modelSettings: nextModelSettings,
      };
    });
  }

  function removeModel(modelId: string) {
    setConfig((c) => {
      const nextList = profileModels(c).filter((m) => m !== modelId);
      const nextDefault = c.model === modelId ? (nextList[0] ?? '') : c.model;
      const nextMap = c.modelSettings ? { ...c.modelSettings } : undefined;
      if (nextMap) delete nextMap[modelId];
      return {
        ...c,
        model: nextDefault,
        models: nextList,
        modelSettings: nextMap && Object.keys(nextMap).length > 0 ? nextMap : undefined,
      };
    });
    setExpandedModel((prev) => (prev === modelId ? null : prev));
  }

  async function run(action: () => Promise<void>) {
    setBusy(true);
    try {
      await action();
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    } finally {
      setBusy(false);
    }
  }

  async function save(silent = false): Promise<string | undefined> {
    let savedId: string | undefined;
    await run(async () => {
      const store = useApp.getState();
      const models = profileModels(config);
      const primaryModel = config.model.trim() || models[0] || '';
      if (!name.trim()) throw new Error(t('settings:providers.nameRequired'));
      if (!config.baseUrl.trim()) throw new Error(t('settings:providers.baseUrlRequired'));
      if (!primaryModel) throw new Error(t('settings:providers.modelRequired'));
      const effectiveMode: ProfileAuthMode = config.authMode ?? 'stored';
      const trimmedEnvVar = (config.envVar ?? '').trim();
      if (effectiveMode === 'env' && !isAllowedEnvVar(trimmedEnvVar)) {
        throw new Error(t('settings:providers.envVarInvalidSave'));
      }
      const normalizedModels = models.includes(primaryModel) ? models : [primaryModel, ...models];
      const cleanedModelSettings = sanitizeModelSettings(config.modelSettings, normalizedModels);
      const effectivePrimary = resolveEffectiveModelConfig(
        { ...config, modelSettings: cleanedModelSettings },
        primaryModel,
      );
      const safeInputBytes = deriveProviderInputBytes({
        model: primaryModel,
        models: normalizedModels,
        modelSettings: cleanedModelSettings,
        maxInputBytes: config.maxInputBytes,
      });
      const payloadConfig: ProfileConfig = {
        ...config,
        authMode: effectiveMode,
        model: primaryModel,
        models: normalizedModels,
        maxInputBytes: safeInputBytes,
        maxOutputTokens: effectivePrimary.outputClamped
          ? config.maxOutputTokens > 0
            ? config.maxOutputTokens
            : DEFAULT_MAX_OUTPUT_TOKENS
          : effectivePrimary.maxOutputTokens,
        maxConcurrency: normalizeMaxConcurrency(config.maxConcurrency, DEFAULT_MAX_CONCURRENCY),
        exclusions: [...store.exclusions],
      };
      if (cleanedModelSettings) payloadConfig.modelSettings = cleanedModelSettings;
      else delete payloadConfig.modelSettings;
      if (effectiveMode === 'env') payloadConfig.envVar = trimmedEnvVar;
      else delete payloadConfig.envVar;
      const apiKeyPayload =
        effectiveMode !== 'stored' ? {} : key.trim() ? { apiKey: key } : clearKey ? { apiKey: '' } : {};
      const result = await call(
        window.collate.profiles.save({
          id: selected,
          name: name.trim(),
          config: payloadConfig,
          ...apiKeyPayload,
          ...(envOriginNeedsConfirm && confirmEnvOrigin ? { confirmOriginChange: true } : {}),
        }),
      );
      savedId = result.id;
      const nextProfiles = await call(window.collate.profiles.list({}));
      const nextProfileId = store.profileId || result.id;
      const nextSelectedModel =
        nextProfileId === result.id
          ? normalizedModels.includes(store.selectedModel)
            ? store.selectedModel
            : primaryModel
          : store.selectedModel;
      useApp.setState({
        profiles: nextProfiles,
        profileId: nextProfileId,
        selectedModel: nextSelectedModel,
      });
      await useApp.getState().persistShell({ profileId: nextProfileId, selectedModel: nextSelectedModel });
      setSelected(result.id);
      setConfig(payloadConfig);
      setKey('');
      setClearKey(false);
      setShowKey(false);
      setConfirmEnvOrigin(false);
      if (!silent) useApp.getState().notify('success', t('settings:providers.providerSaved'));
    });
    return savedId;
  }

  function sameUrlOrigin(a?: string, b?: string): boolean {
    if (!a || !b) return false;
    try {
      return new URL(a.trim()).origin === new URL(b.trim()).origin;
    } catch {
      return false;
    }
  }

  async function fetchRemoteModelList() {
    const trimmedBaseUrl = config.baseUrl.trim();
    if (!trimmedBaseUrl) {
      useApp.getState().notify('warning', t('settings:providers.enterBaseUrlFirst'));
      return;
    }
    const effectiveMode: ProfileAuthMode = config.authMode ?? 'stored';
    const trimmedEnvVar = (config.envVar ?? '').trim();
    if (effectiveMode === 'env' && !isAllowedEnvVar(trimmedEnvVar)) {
      useApp.getState().notify('warning', t('settings:providers.envVarInvalidFetch'));
      return;
    }
    let fetchProfileId = selected && effectiveMode === 'stored' && !clearKey ? selected : undefined;
    if (effectiveMode === 'env') {
      const savedMatches = Boolean(
        selected &&
        selectedProfile &&
        (selectedProfile.config.authMode ?? 'stored') === 'env' &&
        (selectedProfile.config.envVar ?? '').trim() === trimmedEnvVar &&
        sameUrlOrigin(selectedProfile.config.baseUrl, trimmedBaseUrl),
      );
      if (savedMatches) {
        fetchProfileId = selected;
      } else if (envOriginNeedsConfirm && !confirmEnvOrigin) {
        useApp.getState().notify('warning', t('errors:profiles.envOriginChangeConfirmRequired'));
        return;
      } else {
        const primaryModel = config.model.trim() || enabledModels[0] || '';
        if (name.trim() && primaryModel) {
          const savedId = await save(true);
          if (!savedId) return;
          fetchProfileId = savedId;
        } else {
          useApp.getState().notify('warning', t('errors:profiles.envFetchRequiresSaved'));
          return;
        }
      }
    }
    setFetchingModels(true);
    try {
      const items = await call(
        window.collate.profiles.fetchModels({
          ...(fetchProfileId ? { id: fetchProfileId } : {}),
          baseUrl: trimmedBaseUrl,
          authMode: effectiveMode,
          ...(effectiveMode === 'env' ? { envVar: trimmedEnvVar } : {}),
          ...(effectiveMode === 'stored' && key.trim() ? { apiKey: key } : {}),
        }),
      );
      setRemoteModels(items);
      setRemoteModelsOpen(items.length > 0);
      if (items.length > 0) {
        const fetchedCtx = new Map(
          items
            .filter((m): m is RemoteModelInfo & { contextTokens: number } =>
              Boolean(m.contextTokens && m.contextTokens > 0),
            )
            .map((m) => [m.id, m.contextTokens]),
        );
        if (fetchedCtx.size > 0) {
          setConfig((c) => {
            const currentModels = profileModels(c);
            let changed = false;
            const nextMap: Record<string, ModelSettings> = { ...(c.modelSettings ?? {}) };
            for (const id of currentModels) {
              const remoteCtx = fetchedCtx.get(id);
              if (!remoteCtx) continue;
              const existing = nextMap[id];
              if (existing?.contextSource === 'custom' && existing.contextTokens) continue;
              const builtin = lookupModelSpec(id);
              if (!builtin || builtin.contextTokens !== remoteCtx) {
                if (existing?.contextTokens !== remoteCtx || existing?.contextSource !== 'remote') {
                  nextMap[id] = { ...existing, contextTokens: remoteCtx, contextSource: 'remote' };
                  changed = true;
                }
              }
            }
            return changed ? { ...c, modelSettings: nextMap } : c;
          });
        }
      }
      if (items.length === 0) {
        useApp.getState().notify('info', t('settings:providers.remoteModelsEmpty'));
      } else {
        useApp
          .getState()
          .notify('success', t('settings:providers.remoteModelsFetched', { count: items.length }));
      }
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    } finally {
      setFetchingModels(false);
    }
  }

  async function testConnection() {
    const id = await save(true);
    if (!id) return;
    await run(async () => {
      const targetModel = config.model.trim() || enabledModels[0];
      const result = await call(
        window.collate.profiles.test({
          id,
          capability: 'all',
          ...(targetModel ? { model: targetModel } : {}),
        }),
      );
      useApp
        .getState()
        .notify(
          result.toolsSupported === false ? 'warning' : 'success',
          result.detail ?? t('settings:providers.testPassed'),
        );
    });
  }

  function sourceBadgeMeta(source: EffectiveValueSource): { label: string; cls: string } {
    switch (source) {
      case 'custom':
        return { label: t('settings:providers.sourceCustom'), cls: 'accent' };
      case 'remote':
        return { label: t('settings:providers.sourceRemote'), cls: 'remote' };
      case 'builtin':
        return { label: t('settings:providers.sourceBuiltin'), cls: '' };
      default:
        return { label: t('settings:providers.sourceFallback'), cls: '' };
    }
  }

  return (
    <Modal
      title={t('settings:title')}
      close={close}
      initialFocusSelector=".modal-tabs button.active"
      wide
      className="settings"
    >
      <nav ref={tabBarRef} className="modal-tabs has-indicator">
        <span ref={tabIndicatorRef} className="modal-tab-indicator" aria-hidden="true" />
        <button
          data-testid="settings-tab-skills"
          className={tab === 'skills' ? 'active' : ''}
          onClick={() => setTab('skills')}
        >
          {t('settings:tabs.skills')}
        </button>
        <button
          data-testid="settings-tab-providers"
          className={tab === 'providers' ? 'active' : ''}
          onClick={() => setTab('providers')}
        >
          {t('settings:tabs.providers')}
        </button>
        <button
          data-testid="settings-tab-git"
          className={tab === 'git' ? 'active' : ''}
          onClick={() => setTab('git')}
        >
          {t('settings:tabs.git')}
        </button>
        <button
          data-testid="settings-tab-application"
          className={tab === 'application' ? 'active' : ''}
          onClick={() => setTab('application')}
        >
          {t('settings:tabs.application')}
        </button>
      </nav>
      {/* 固定高度的面板主体：切 tab 高度不变，内容放不下时悬浮滚动条不挤压内容 */}
      <ScrollArea
        className="settings-body-area"
        layout="fill"
        visibility="always"
        topShadow
        viewportRef={tabBodyRef}
        viewportClassName="settings-body"
      >
        {tab === 'skills' && <SkillsSettings onOpenGitSettings={() => setTab('git')} />}
        {tab === 'providers' && (
          <div className="provider-layout">
            <aside className="provider-list">
              <div className="provider-section-label">{t('settings:providers.configuredSection')}</div>
              {profiles.length === 0 && (
                <div className="provider-empty-hint">{t('settings:providers.emptyHint')}</div>
              )}
              {profiles.map((profile) => {
                const count = profileModels(profile.config).length;
                const ready = isProfileReady(profile);
                return (
                  <button
                    className={selected === profile.id ? 'selected' : ''}
                    key={profile.id}
                    onClick={() => pick(profile)}
                  >
                    <span className="provider-item-head">
                      <span className={`provider-dot ${ready ? 'ok' : 'warn'}`} />
                      <strong>{profile.name}</strong>
                    </span>
                    <small>
                      {count > 1
                        ? t('settings:providers.modelsSummary', { count, model: profile.config.model })
                        : profile.config.model}
                    </small>
                  </button>
                );
              })}
              <div className="preset-buttons">
                <div className="preset-label">{t('settings:providers.addSection')}</div>
                {PROVIDER_PRESETS.map((preset) => (
                  <button
                    key={preset.id}
                    className={!selected && config.presetId === preset.id ? 'selected' : ''}
                    onClick={() => applyPreset(preset)}
                  >
                    <Plus size={12} />
                    <span>{presetDisplayName(preset, t)}</span>
                  </button>
                ))}
              </div>
            </aside>
            <div className="provider-form">
              <div className="field-pair">
                <label>
                  {t('settings:providers.nameLabel')}
                  <input
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                    placeholder={t('settings:providers.namePlaceholder')}
                  />
                </label>
                <label>
                  {t('settings:providers.protocolLabel')}
                  <Select
                    variant="block"
                    value={config.provider}
                    onChange={(v) => update({ provider: v as ProfileConfig['provider'] })}
                    options={[
                      { value: 'compatible', label: t('settings:providers.protocolCompatible') },
                      { value: 'deepseek', label: t('settings:providers.protocolDeepseek') },
                      { value: 'glm', label: t('settings:providers.protocolGlm') },
                    ]}
                  />
                </label>
              </div>
              <div className="secret-field">
                <div className="secret-field-head">
                  <span className="secret-field-label">
                    {t('settings:providers.apiKeyLabel')}
                    <InfoTip text={t('settings:providers.apiKeyInfoTip')} />
                  </span>
                  <Segmented
                    className="compact"
                    role="group"
                    aria-label={t('settings:providers.authModeAria')}
                  >
                    {(
                      [
                        ['stored', t('settings:providers.authStored')],
                        ['env', t('settings:providers.authEnv')],
                        ['none', t('settings:providers.authNone')],
                      ] as const
                    ).map(([modeValue, label]) => (
                      <button
                        key={modeValue}
                        type="button"
                        className={authMode === modeValue ? 'active' : ''}
                        aria-pressed={authMode === modeValue}
                        onClick={() => setAuthMode(modeValue)}
                      >
                        {label}
                      </button>
                    ))}
                  </Segmented>
                </div>
                {authMode === 'stored' && (
                  <>
                    <div className="secret-input-wrap">
                      <input
                        type={showKey ? 'text' : 'password'}
                        autoComplete="off"
                        value={key}
                        onChange={(e) => {
                          setKey(e.target.value);
                          if (e.target.value) setClearKey(false);
                        }}
                        placeholder={
                          clearKey
                            ? t('settings:providers.keyPlaceholderClear')
                            : selectedProfile?.hasKey
                              ? t('settings:providers.keyPlaceholderSaved')
                              : activePreset?.keyOptional
                                ? t('settings:providers.keyPlaceholderOptional')
                                : t('settings:providers.keyPlaceholderInput')
                        }
                      />
                      <button
                        type="button"
                        className="icon-btn secret-toggle-btn"
                        title={showKey ? t('settings:providers.hideKey') : t('settings:providers.showKey')}
                        aria-label={
                          showKey ? t('settings:providers.hideKey') : t('settings:providers.showKey')
                        }
                        onClick={() => setShowKey((v) => !v)}
                      >
                        {showKey ? <EyeOff size={14} /> : <Eye size={14} />}
                      </button>
                      {selectedProfile?.hasKey && !clearKey && (
                        <button
                          type="button"
                          className="btn ghost"
                          title={t('settings:providers.clearKeyTitle')}
                          onClick={() => {
                            setKey('');
                            setClearKey(true);
                          }}
                        >
                          {t('common:actions.clear')}
                        </button>
                      )}
                    </div>
                    {clearKey ? (
                      <div className="secret-meta warn">
                        <span>{t('settings:providers.clearKeyConfirm')}</span>
                        <button type="button" className="text-button" onClick={() => setClearKey(false)}>
                          {t('common:actions.undo')}
                        </button>
                      </div>
                    ) : selectedProfile?.hasKey ? (
                      originChanged && !key.trim() ? (
                        <div className="secret-meta warn">
                          <span>{t('settings:providers.keyOriginChanged')}</span>
                        </div>
                      ) : selectedProfile.keyStatus === 'legacy' ? (
                        <div className="secret-meta warn">
                          <span>{t('settings:providers.keyLegacy')}</span>
                        </div>
                      ) : selectedProfile.keyStatus === 'missing' ? (
                        <div className="secret-meta warn">
                          <span>{t('settings:providers.keyMissing')}</span>
                        </div>
                      ) : selectedProfile.keyStatus === 'corrupt' ? (
                        <div className="secret-meta warn">
                          <span>{t('settings:providers.keyCorrupt')}</span>
                        </div>
                      ) : (
                        <div className="secret-meta ok">
                          <span>{t('settings:providers.keySaved')}</span>
                          {selectedProfile.keyHint && <code className="mono">{selectedProfile.keyHint}</code>}
                        </div>
                      )
                    ) : null}
                  </>
                )}
                {authMode === 'env' && (
                  <>
                    <input
                      className="mono"
                      autoComplete="off"
                      spellCheck={false}
                      value={config.envVar ?? ''}
                      onChange={(e) => update({ envVar: e.target.value })}
                      placeholder={activePreset?.defaultEnvVar ?? t('settings:providers.envPlaceholder')}
                    />
                    <div
                      className={`secret-meta ${
                        selectedProfile?.config.authMode === 'env' &&
                        selectedProfile.config.envVar === (config.envVar ?? '').trim()
                          ? selectedProfile.envReady
                            ? 'ok'
                            : 'warn'
                          : ''
                      }`}
                    >
                      <span>
                        {selectedProfile?.config.authMode === 'env' &&
                        selectedProfile.config.envVar === (config.envVar ?? '').trim()
                          ? selectedProfile.envReady
                            ? t('settings:providers.envDetected', { name: selectedProfile.config.envVar })
                            : t('settings:providers.envMissing', { name: selectedProfile.config.envVar })
                          : t('settings:providers.envHint')}
                      </span>
                    </div>
                    {envOriginNeedsConfirm && (
                      <div className="secret-meta warn">
                        <label
                          style={{ display: 'inline-flex', alignItems: 'center', gap: 6, cursor: 'pointer' }}
                        >
                          <input
                            type="checkbox"
                            checked={confirmEnvOrigin}
                            onChange={(e) => setConfirmEnvOrigin(e.target.checked)}
                          />
                          <span>
                            {t('settings:providers.envOriginChangeConfirm', {
                              name: (config.envVar ?? '').trim(),
                            })}
                          </span>
                        </label>
                        <span>{t('settings:providers.envOriginChanged')}</span>
                      </div>
                    )}
                    {selectedProfile?.hasKey && !originChanged && (
                      <div className="secret-meta">
                        <span>{t('settings:providers.storedKeyPreserved')}</span>
                      </div>
                    )}
                  </>
                )}
                {authMode === 'none' && (
                  <>
                    <div className="secret-meta">
                      <span>{t('settings:providers.noneAuthHint')}</span>
                    </div>
                    {selectedProfile?.hasKey && !originChanged && (
                      <div className="secret-meta">
                        <span>{t('settings:providers.storedKeyPreserved')}</span>
                      </div>
                    )}
                  </>
                )}
              </div>
              <label>
                {t('settings:providers.baseUrlLabel')}
                <input
                  value={config.baseUrl}
                  onChange={(e) => update({ baseUrl: e.target.value })}
                  placeholder="https://api.example.com/v1"
                />
                {endpointPreview && (
                  <small className="endpoint-preview mono">
                    {t('settings:providers.endpointPreview', { url: endpointPreview })}
                  </small>
                )}
              </label>

              <section className="models-section">
                <div className="models-section-head">
                  <span className="models-section-title">
                    {t('settings:providers.modelsTitle')}{' '}
                    <span className="count-tag">{enabledModels.length}</span>
                  </span>
                  <span className="spacer" />
                  <button
                    type="button"
                    className="btn small"
                    disabled={fetchingModels || !config.baseUrl.trim()}
                    onClick={() => void fetchRemoteModelList()}
                  >
                    <RefreshCw size={12} className={fetchingModels ? 'spin' : ''} />
                    {fetchingModels
                      ? t('settings:providers.fetchingModels')
                      : t('settings:providers.fetchModels')}
                  </button>
                </div>

                <div className="enabled-models">
                  {enabledModels.length === 0 && (
                    <div className="models-empty">{t('settings:providers.modelsEmpty')}</div>
                  )}
                  {enabledModels.map((modelId) => {
                    const eff = resolveEffectiveModelConfig(config, modelId);
                    const ctxLabel = formatContextTokens(eff.contextTokens);
                    const outLabel = formatContextTokens(eff.maxOutputTokens);
                    const ctxSource = sourceBadgeMeta(eff.contextSource);
                    const outSource = sourceBadgeMeta(eff.outputSource);
                    const isDefault = config.model === modelId;
                    const isExpanded = expandedModel === modelId;
                    const raw = eff.rawOverride;
                    const providerToolsState =
                      config.maxToolCalls > 0
                        ? t('settings:providers.toolsEnabledOptionShort')
                        : t('settings:providers.toolsDisabledShort');
                    const providerConcurrency = normalizeMaxConcurrency(
                      config.maxConcurrency,
                      DEFAULT_MAX_CONCURRENCY,
                    );
                    const providerConcurrencyState =
                      providerConcurrency === 0
                        ? t('settings:providers.concurrencyDisabledShort')
                        : t('settings:providers.concurrencyShort', { count: providerConcurrency });
                    return (
                      <div
                        key={modelId}
                        className={`model-card ${isDefault ? 'is-default' : ''} ${isExpanded ? 'is-expanded' : ''}`}
                      >
                        <div className="model-row">
                          <button
                            type="button"
                            className="model-pick"
                            title={
                              isDefault
                                ? t('settings:providers.currentDefaultModel')
                                : t('settings:providers.setDefaultModel')
                            }
                            onClick={() => setDefaultModel(modelId)}
                          >
                            <span className={`model-radio ${isDefault ? 'on' : ''}`}>
                              {isDefault && <Check size={10} />}
                            </span>
                            <span className="model-id mono">{modelId}</span>
                            {ctxLabel && (
                              <span
                                className={`model-cap-tag ${ctxSource.cls}`.trim()}
                                title={ctxSource.label}
                              >
                                {ctxLabel}
                              </span>
                            )}
                            {outLabel && (
                              <span
                                className={`model-cap-tag ${eff.outputClamped ? 'warn' : ''}`.trim()}
                                title={
                                  eff.outputClamped
                                    ? t('settings:providers.outputClampedTip', {
                                        output: eff.maxOutputTokens.toLocaleString(),
                                        context: eff.contextTokens.toLocaleString(),
                                      })
                                    : outSource.label
                                }
                              >
                                {t('settings:providers.modelOutputShort', { output: outLabel })}
                              </span>
                            )}
                            {(() => {
                              const effortShortKey = thinkingEffortShortKey(eff.thinking);
                              if (effortShortKey) {
                                return <span className="model-cap-tag accent">{t(effortShortKey)}</span>;
                              }
                              if (eff.thinking === 'enabled') {
                                return (
                                  <span className="model-cap-tag accent">
                                    {t('settings:providers.thinkingOnShort')}
                                  </span>
                                );
                              }
                              if (eff.thinking === 'disabled') {
                                return (
                                  <span className="model-cap-tag">
                                    {t('settings:providers.thinkingOffShort')}
                                  </span>
                                );
                              }
                              if (eff.supportsThinking) {
                                return (
                                  <span className="model-cap-tag accent">
                                    {t('settings:providers.thinkingTag')}
                                  </span>
                                );
                              }
                              return null;
                            })()}
                            {!eff.toolsEnabled && (
                              <span className="model-cap-tag warn">
                                {t('settings:providers.toolsDisabledBadge')}
                              </span>
                            )}
                            {eff.toolsEnabled && eff.maxConcurrency === 0 && (
                              <span className="model-cap-tag warn">
                                {t('settings:providers.concurrencyDisabledShort')}
                              </span>
                            )}
                            {eff.toolsEnabled && eff.concurrencyOverridden && eff.maxConcurrency > 0 && (
                              <span className="model-cap-tag">
                                {t('settings:providers.concurrencyShort', { count: eff.maxConcurrency })}
                              </span>
                            )}
                            {isDefault && (
                              <span className="model-default-tag">{t('common:actions.default')}</span>
                            )}
                          </button>
                          <button
                            type="button"
                            className={`model-params-btn ${isExpanded ? 'active' : eff.hasCustomOverride ? 'customized' : ''}`}
                            title={t('settings:providers.modelParamsTitle')}
                            aria-label={t('settings:providers.modelParamsAria', { model: modelId })}
                            aria-expanded={isExpanded}
                            onClick={() => setExpandedModel(isExpanded ? null : modelId)}
                          >
                            <SlidersHorizontal size={12} />
                            <span>
                              {isExpanded
                                ? t('settings:providers.modelParamsCollapse')
                                : t('settings:providers.modelParamsBtn')}
                            </span>
                          </button>
                          <button
                            type="button"
                            className="icon-btn xs"
                            title={t('settings:providers.removeModelTitle')}
                            aria-label={t('settings:providers.removeModelAria', { model: modelId })}
                            onClick={() => removeModel(modelId)}
                          >
                            <X size={12} />
                          </button>
                        </div>

                        <Collapsible key={`mp:${providerFormKey}:${modelId}`} open={isExpanded}>
                          <div className="model-params-panel">
                            <div className="field-pair">
                              <div className="model-param-field">
                                <div className="model-param-head">
                                  <span>{t('settings:providers.modelContextLabel')}</span>
                                  <span className={`model-cap-tag ${ctxSource.cls}`.trim()}>
                                    {ctxSource.label}
                                  </span>
                                </div>
                                <OptionalNumberField
                                  min={MIN_CONTEXT_TOKENS}
                                  max={MAX_CONTEXT_TOKENS_CEILING}
                                  step={1024}
                                  value={raw?.contextTokens}
                                  placeholder={t('settings:providers.modelAutoPlaceholder', {
                                    value: eff.contextTokens.toLocaleString(),
                                  })}
                                  onCommit={(v) =>
                                    updateModelSetting(modelId, {
                                      contextTokens: v,
                                      contextSource: v != null ? 'custom' : undefined,
                                    })
                                  }
                                />
                                <div className="model-preset-chips">
                                  {CONTEXT_TOKEN_PRESETS.map((preset) => (
                                    <button
                                      key={preset.label}
                                      type="button"
                                      className={`model-preset-chip ${
                                        raw?.contextTokens === preset.value && eff.contextSource === 'custom'
                                          ? 'active'
                                          : ''
                                      }`}
                                      onClick={() =>
                                        updateModelSetting(modelId, {
                                          contextTokens: preset.value,
                                          contextSource: 'custom',
                                        })
                                      }
                                    >
                                      {preset.label}
                                    </button>
                                  ))}
                                </div>
                              </div>

                              <div className="model-param-field">
                                <div className="model-param-head">
                                  <span>{t('settings:providers.modelOutputLabel')}</span>
                                  {eff.outputClamped ? (
                                    <span
                                      className="model-cap-tag warn"
                                      title={t('settings:providers.outputClampedTip', {
                                        output: eff.maxOutputTokens.toLocaleString(),
                                        context: eff.contextTokens.toLocaleString(),
                                      })}
                                    >
                                      {t('settings:providers.outputClampedBadge', { output: outLabel })}
                                    </span>
                                  ) : (
                                    <span className={`model-cap-tag ${outSource.cls}`.trim()}>
                                      {outSource.label}
                                    </span>
                                  )}
                                </div>
                                <OptionalNumberField
                                  min={MIN_OUTPUT_TOKENS}
                                  max={MAX_OUTPUT_TOKENS_CEILING}
                                  step={1024}
                                  value={raw?.maxOutputTokens}
                                  placeholder={t('settings:providers.modelAutoPlaceholder', {
                                    value: eff.maxOutputTokens.toLocaleString(),
                                  })}
                                  onCommit={(v) => updateModelSetting(modelId, { maxOutputTokens: v })}
                                />
                                <div className="model-preset-chips">
                                  {OUTPUT_TOKEN_PRESETS.map((preset) => (
                                    <button
                                      key={preset.label}
                                      type="button"
                                      className={`model-preset-chip ${
                                        raw?.maxOutputTokens === preset.value ? 'active' : ''
                                      }`}
                                      onClick={() =>
                                        updateModelSetting(modelId, { maxOutputTokens: preset.value })
                                      }
                                    >
                                      {preset.label}
                                    </button>
                                  ))}
                                </div>
                              </div>
                            </div>

                            <div className="field-pair">
                              <label>
                                {t('settings:providers.thinkingLabel')}
                                <Select
                                  variant="block"
                                  value={eff.thinking}
                                  onChange={(v) => {
                                    const next = v as ThinkingMode;
                                    updateModelSetting(modelId, {
                                      thinking:
                                        next === 'default' && config.thinking === 'default'
                                          ? undefined
                                          : next,
                                    });
                                  }}
                                  options={[
                                    { value: 'default', label: t('settings:providers.thinkingDefault') },
                                    { value: 'disabled', label: t('settings:providers.thinkingDisabled') },
                                    { value: 'enabled', label: t('settings:providers.thinkingEnabled') },
                                    { value: 'low', label: t('settings:providers.thinkingLow') },
                                    { value: 'medium', label: t('settings:providers.thinkingMedium') },
                                    { value: 'high', label: t('settings:providers.thinkingHigh') },
                                    { value: 'xhigh', label: t('settings:providers.thinkingXHigh') },
                                    { value: 'max', label: t('settings:providers.thinkingMax') },
                                  ]}
                                />
                              </label>
                              <label>
                                {t('settings:providers.maxToolCallsLabel')}
                                <Select
                                  variant="block"
                                  value={
                                    typeof raw?.toolsEnabled !== 'boolean'
                                      ? 'inherit'
                                      : raw.toolsEnabled
                                        ? 'enabled'
                                        : 'disabled'
                                  }
                                  onChange={(v) =>
                                    updateModelSetting(modelId, {
                                      toolsEnabled: v === 'inherit' ? undefined : v === 'enabled',
                                    })
                                  }
                                  options={[
                                    {
                                      value: 'inherit',
                                      label: t('settings:providers.toolsFollowProvider', {
                                        state: providerToolsState,
                                      }),
                                    },
                                    {
                                      value: 'enabled',
                                      label: t('settings:providers.toolsEnabledOptionShort'),
                                    },
                                    {
                                      value: 'disabled',
                                      label: t('settings:providers.toolsDisabledOptionShort'),
                                    },
                                  ]}
                                />
                              </label>
                            </div>

                            <div className="field-pair">
                              <div className="model-param-field">
                                <div className="model-param-head">
                                  <span className="secret-field-label">
                                    {t('settings:providers.concurrencyLabel')}
                                    <InfoTip text={t('settings:providers.concurrencyTip')} />
                                  </span>
                                </div>
                                <Select
                                  variant="block"
                                  value={
                                    typeof raw?.maxConcurrency === 'number'
                                      ? String(
                                          normalizeMaxConcurrency(raw.maxConcurrency, providerConcurrency),
                                        )
                                      : 'inherit'
                                  }
                                  onChange={(v) =>
                                    updateModelSetting(modelId, {
                                      maxConcurrency:
                                        v === 'inherit' ? undefined : normalizeMaxConcurrency(Number(v)),
                                    })
                                  }
                                  options={[
                                    {
                                      value: 'inherit',
                                      label: t('settings:providers.concurrencyFollowProvider', {
                                        state: providerConcurrencyState,
                                      }),
                                    },
                                    ...Array.from(
                                      { length: MAX_MAX_CONCURRENCY - MIN_MAX_CONCURRENCY + 1 },
                                      (_, idx) => {
                                        const n = MIN_MAX_CONCURRENCY + idx;
                                        const label =
                                          n === 0
                                            ? t('settings:providers.concurrencyDisabledOptionShort')
                                            : n === 1
                                              ? t('settings:providers.concurrencySerialOption')
                                              : String(n);
                                        return { value: String(n), label };
                                      },
                                    ),
                                  ]}
                                />
                              </div>
                            </div>

                            {eff.hasCustomOverride && (
                              <div className="model-params-foot">
                                <button
                                  type="button"
                                  className="btn small ghost"
                                  onClick={() => resetModelSetting(modelId)}
                                >
                                  <RotateCcw size={11} />
                                  {t('settings:providers.resetModelDefault')}
                                </button>
                              </div>
                            )}
                          </div>
                        </Collapsible>
                      </div>
                    );
                  })}
                </div>

                <div className="manual-model-row">
                  <input
                    value={manualModel}
                    onChange={(e) => setManualModel(e.target.value)}
                    placeholder={t('settings:providers.manualModelPlaceholder', {
                      example: activePreset?.placeholderModel || 'deepseek-flash',
                    })}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && manualModel.trim()) {
                        e.preventDefault();
                        addModel(manualModel);
                        setManualModel('');
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="btn small"
                    disabled={!manualModel.trim()}
                    onClick={() => {
                      addModel(manualModel);
                      setManualModel('');
                    }}
                  >
                    <Plus size={12} />
                    {t('common:actions.add')}
                  </button>
                </div>

                <Collapsible
                  key={`remote:${providerFormKey}`}
                  open={remoteModelsOpen && remoteModels.length > 0}
                  onExited={() => {
                    if (!remoteModelsOpenRef.current) {
                      setRemoteModels([]);
                      setRemoteFilter('');
                    }
                  }}
                >
                  <div className="remote-models-box">
                    <div className="remote-models-head">
                      <Search size={12} />
                      <input
                        value={remoteFilter}
                        onChange={(e) => setRemoteFilter(e.target.value)}
                        placeholder={t('settings:providers.remoteFilterPlaceholder', {
                          count: remoteModels.length,
                        })}
                      />
                      <button
                        type="button"
                        className="icon-btn xs"
                        title={t('settings:providers.collapseList')}
                        onClick={() => setRemoteModelsOpen(false)}
                      >
                        <X size={12} />
                      </button>
                    </div>
                    <ScrollArea viewportClassName="remote-models-list">
                      {filteredRemoteModels.slice(0, 80).map((m) => {
                        const added = enabledModels.includes(m.id);
                        const ctx = formatContextTokens(
                          m.contextTokens ?? lookupModelSpec(m.id)?.contextTokens,
                        );
                        return (
                          <button
                            key={m.id}
                            type="button"
                            className={`remote-model-item ${added ? 'added' : ''}`}
                            onClick={() => (added ? removeModel(m.id) : addModel(m.id, m.contextTokens))}
                          >
                            <span className="mono">{m.id}</span>
                            {ctx && <span className="model-cap-tag">{ctx}</span>}
                            <span className="spacer" />
                            {added ? <Check size={12} /> : <Plus size={12} />}
                          </button>
                        );
                      })}
                      {filteredRemoteModels.length === 0 && (
                        <div className="models-empty">{t('settings:providers.noMatchingRemoteModels')}</div>
                      )}
                    </ScrollArea>
                  </div>
                </Collapsible>
              </section>

              <section className={`budget-settings${advancedOpen ? ' is-open' : ''}`}>
                <button
                  type="button"
                  className="budget-toggle"
                  aria-expanded={advancedOpen}
                  aria-controls={advancedOpen ? advancedPanelId : undefined}
                  onClick={() => setAdvancedOpen((v) => !v)}
                >
                  <ChevronRight size={13} className={`chev-rot ${advancedOpen ? 'open' : ''}`} />
                  <span>{t('settings:providers.advancedTitle')}</span>
                  <span className="budget-summary-meta">
                    {(() => {
                      const effConc = normalizeMaxConcurrency(config.maxConcurrency, DEFAULT_MAX_CONCURRENCY);
                      return t('settings:providers.advancedSummary', {
                        timeout: config.timeoutSeconds,
                        concurrency:
                          effConc === 0
                            ? t('settings:providers.concurrencyDisabledShort')
                            : t('settings:providers.concurrencyShort', { count: effConc }),
                        tools:
                          config.maxToolCalls > 0
                            ? t('settings:providers.toolsEnabledShort')
                            : t('settings:providers.toolsDisabledShort'),
                      });
                    })()}
                  </span>
                </button>
                <Collapsible open={advancedOpen} id={advancedPanelId}>
                  <div className="budget-body">
                    <div className="field-pair">
                      <label>
                        {t('settings:providers.timeoutSecondsLabel')}
                        <NumberField
                          min={10}
                          max={1800}
                          value={config.timeoutSeconds}
                          onCommit={(v) => update({ timeoutSeconds: v })}
                        />
                      </label>
                      <label>
                        {t('settings:providers.defaultToolsLabel')}
                        <Select
                          variant="block"
                          value={config.maxToolCalls > 0 ? 'enabled' : 'disabled'}
                          onChange={(v) =>
                            update({
                              maxToolCalls:
                                v === 'enabled'
                                  ? config.maxToolCalls > 0
                                    ? config.maxToolCalls
                                    : DEFAULT_MAX_TOOL_CALLS
                                  : 0,
                            })
                          }
                          options={[
                            { value: 'enabled', label: t('settings:providers.toolsEnabledOption') },
                            { value: 'disabled', label: t('settings:providers.toolsDisabledOption') },
                          ]}
                        />
                      </label>
                    </div>
                    <div className="field-pair">
                      <div className="model-param-field">
                        <div className="model-param-head">
                          <span className="secret-field-label">
                            {t('settings:providers.defaultConcurrencyLabel')}
                            <InfoTip text={t('settings:providers.concurrencyTip')} />
                          </span>
                        </div>
                        <Select
                          variant="block"
                          value={String(
                            normalizeMaxConcurrency(config.maxConcurrency, DEFAULT_MAX_CONCURRENCY),
                          )}
                          onChange={(v) =>
                            update({
                              maxConcurrency: normalizeMaxConcurrency(Number(v), DEFAULT_MAX_CONCURRENCY),
                            })
                          }
                          options={Array.from(
                            { length: MAX_MAX_CONCURRENCY - MIN_MAX_CONCURRENCY + 1 },
                            (_, idx) => {
                              const n = MIN_MAX_CONCURRENCY + idx;
                              const label =
                                n === 0
                                  ? t('settings:providers.concurrencyDisabledOption')
                                  : n === 1
                                    ? t('settings:providers.concurrencySerialOption')
                                    : n === DEFAULT_MAX_CONCURRENCY
                                      ? t('settings:providers.concurrencyDefaultOption', { count: n })
                                      : String(n);
                              return { value: String(n), label };
                            },
                          )}
                        />
                      </div>
                    </div>
                  </div>
                </Collapsible>
              </section>

              <div className="form-actions">
                <button className="btn primary" disabled={busy} onClick={() => void save()}>
                  <Save size={14} />
                  {t('settings:providers.saveProvider')}
                </button>
                <button
                  className="btn"
                  disabled={busy || !config.baseUrl.trim() || enabledModels.length === 0}
                  onClick={() => void testConnection()}
                >
                  <Zap size={14} />
                  {t('settings:providers.testConnection')}
                </button>
                <span className="spacer" />
                {selected && (
                  <button
                    className="icon-btn danger"
                    title={t('settings:providers.removeProviderTitle')}
                    aria-label={t('settings:providers.removeProviderTitle')}
                    disabled={busy}
                    onClick={() => {
                      void confirmDialog({
                        title: t('settings:providers.removeProviderTitle'),
                        message: t('settings:providers.removeProviderConfirm', {
                          name: name || selectedProfile?.name || '',
                        }),
                        confirmLabel: t('common:actions.remove'),
                        tone: 'danger',
                      }).then((ok) => {
                        if (!ok) return;
                        void run(async () => {
                          await call(window.collate.profiles.disable({ id: selected }));
                          const nextProfiles = await call(window.collate.profiles.list({}));
                          const nextPid = profileId === selected ? (nextProfiles[0]?.id ?? '') : profileId;
                          const nextModel =
                            profileId === selected ? (nextProfiles[0]?.config.model ?? '') : selectedModel;
                          useApp.setState({
                            profiles: nextProfiles,
                            profileId: nextPid,
                            selectedModel: nextModel,
                          });
                          await useApp
                            .getState()
                            .persistShell({ profileId: nextPid, selectedModel: nextModel });
                          pick(nextProfiles[0]);
                          useApp.getState().notify('success', t('settings:providers.providerRemoved'));
                        });
                      });
                    }}
                  >
                    <Trash2 size={15} />
                  </button>
                )}
              </div>
            </div>
          </div>
        )}
        {tab === 'git' && (
          <div className="settings-application">
            <section className="setting-card">
              <div className="setting-card-head">
                <h3>{t('settings:git.systemTitle')}</h3>
                <span className={`git-status-pill ${capabilities?.git ? 'ok' : 'off'}`}>
                  <span className={`sb-dot ${capabilities?.git ? '' : 'off'}`} />
                  {capabilities?.git ? t('settings:git.statusConnected') : t('settings:git.statusMissing')}
                </span>
              </div>
              <p>{capabilities?.git?.version ?? t('settings:git.gitNotDetected')}</p>
              {(capabilities?.git?.path || capabilities?.gitError) && (
                <code>
                  {capabilities?.git?.path
                    ? fullPath(capabilities.git.path, window.collate.platform)
                    : capabilities?.gitError
                      ? formatAppError(capabilities.gitError, t)
                      : ''}
                </code>
              )}
              {!capabilities?.git && <p className="setting-subhint">{t('settings:git.optionalDesc')}</p>}
              <div className="form-actions">
                {(
                  [
                    ['choose', t('settings:git.chooseGitPath')],
                    ['auto', t('settings:git.autoDetect')],
                    ['recheck', t('settings:git.recheck')],
                  ] as const
                ).map(([mode, label]) => (
                  <button
                    className="btn"
                    disabled={busy}
                    key={mode}
                    onClick={() =>
                      void run(async () => {
                        const nextCaps = await call(window.collate.git.configure({ mode }));
                        useApp.setState({ capabilities: nextCaps });
                        const wsId = useApp.getState().activeId;
                        if (nextCaps?.git && wsId) {
                          await call(window.collate.repository.discover({ workspaceId: wsId })).catch(
                            () => {},
                          );
                        }
                        await useApp.getState().refresh();
                      })
                    }
                  >
                    {label}
                  </button>
                ))}
              </div>
            </section>

            <section className="setting-card">
              <div className="setting-card-title">
                <h3>{t('settings:git.workspaceReposTitle')}</h3>
                <InfoTip text={t('settings:git.scanScopeHint')} />
              </div>
              {!activeWorkspace ? (
                <p>{t('settings:git.noWorkspaceOpen')}</p>
              ) : (
                <>
                  <p>
                    {!capabilities?.git
                      ? t('settings:git.workspaceGitUnavailable', { workspace: activeWorkspace.displayName })
                      : repositories.length > 0
                        ? t('settings:git.workspaceReposSummary', {
                            workspace: activeWorkspace.displayName,
                            count: repositories.length,
                          })
                        : t('settings:git.workspaceNoRepos', { workspace: activeWorkspace.displayName })}
                  </p>
                  {capabilities?.git && repositories.length > 0 && (
                    <ul className="settings-repo-list">
                      {repositories.map((repo) => (
                        <li key={repo.id}>
                          <strong>{repo.displayName}</strong>
                          <code>{fullPath(repo.rootDisplayPath, window.collate.platform)}</code>
                        </li>
                      ))}
                    </ul>
                  )}
                  <div className="form-actions">
                    <button
                      type="button"
                      className="btn"
                      disabled={busy || !capabilities?.git}
                      onClick={() =>
                        void run(async () => {
                          const discovery = await call(
                            window.collate.repository.discover({ workspaceId: activeWorkspace.id }),
                          );
                          await useApp.getState().refresh();
                          const count = discovery.repositoryIds.length;
                          useApp
                            .getState()
                            .notify(
                              'info',
                              count > 0
                                ? t('settings:git.rescanDone', { count })
                                : t('settings:git.rescanEmpty'),
                            );
                        })
                      }
                    >
                      <RefreshCw size={13} />
                      {t('settings:git.rescanWorkspace')}
                    </button>
                  </div>
                </>
              )}
            </section>

            <section className="setting-card">
              <div className="setting-card-title">
                <h3>{t('settings:git.commitRuleTitle')}</h3>
                <InfoTip text={t('settings:git.commitRuleDesc')} />
              </div>
              <textarea
                rows={5}
                value={globalMsgPrompt}
                disabled={!globalMsgRule || busy}
                spellCheck={false}
                placeholder={t('settings:git.commitRulePlaceholder')}
                onChange={(e) => {
                  setGlobalMsgPrompt(e.target.value);
                  globalMsgDirtyRef.current = true;
                }}
              />
              <div className="form-actions">
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || !globalMsgRule || !globalMsgPrompt.trim()}
                  onClick={() =>
                    void run(async () => {
                      if (!globalMsgRule) return;
                      const updated = await call(
                        window.collate.rules.save({
                          repoId: null,
                          kind: 'message',
                          expectedVersion: globalMsgRule.bindingVersion,
                          content: { prompt: globalMsgPrompt.trim() },
                        }),
                      );
                      setGlobalMsgRule(updated);
                      setGlobalMsgPrompt(extractMessageRulePrompt(updated.content, aiLocale));
                      globalMsgDirtyRef.current = false;
                      useApp.getState().notify('success', t('settings:git.commitRuleSaved'));
                    })
                  }
                >
                  <Save size={13} />
                  {t('settings:git.saveCommitRule')}
                </button>
                <button
                  type="button"
                  className="btn"
                  disabled={busy || globalMsgPrompt.trim() === defaultCommitRulePrompt.trim()}
                  onClick={() => {
                    setGlobalMsgPrompt(defaultCommitRulePrompt);
                    globalMsgDirtyRef.current = true;
                  }}
                >
                  <RotateCcw size={13} />
                  {t('settings:git.restoreCommitRule')}
                </button>
              </div>
            </section>
          </div>
        )}
        {tab === 'application' && (
          <div className="settings-application">
            <section className="setting-card">
              <h3>{t('settings:application.languageTitle')}</h3>
              <div className="appearance-row">
                <span className="appearance-label">{t('settings:application.uiLanguageLabel')}</span>
                <Segmented role="group" aria-label={t('settings:application.uiLanguageAria')}>
                  {(['system', 'zh-CN', 'en'] as const satisfies readonly LocalePreference[]).map((opt) => (
                    <button
                      key={opt}
                      type="button"
                      data-locale-option={opt}
                      className={locale === opt ? 'active' : ''}
                      aria-pressed={locale === opt}
                      onClick={() => useApp.getState().setLocale(opt)}
                    >
                      {t(`common:locale.${opt}`)}
                    </button>
                  ))}
                </Segmented>
              </div>
              <div className="appearance-row">
                <span className="appearance-label">
                  {t('settings:application.aiLanguageLabel')}
                  <InfoTip text={t('settings:application.aiLanguageHint')} />
                </span>
                <Segmented role="group" aria-label={t('settings:application.aiLanguageAria')}>
                  {(['ui', 'zh-CN', 'en'] as const satisfies readonly AiLanguagePreference[]).map((opt) => (
                    <button
                      key={opt}
                      type="button"
                      data-ai-language-option={opt}
                      className={aiLanguage === opt ? 'active' : ''}
                      aria-pressed={aiLanguage === opt}
                      onClick={() => useApp.getState().setAiLanguage(opt)}
                    >
                      {t(`common:aiLanguage.${opt}`)}
                    </button>
                  ))}
                </Segmented>
              </div>
            </section>
            <section className="setting-card">
              <h3>{t('settings:application.appearanceTitle')}</h3>
              <div className="appearance-row">
                <span className="appearance-label">{t('settings:application.colorModeLabel')}</span>
                <Segmented role="group" aria-label={t('settings:application.colorModeAria')}>
                  <button
                    type="button"
                    className={theme === 'light' ? 'active' : ''}
                    aria-pressed={theme === 'light'}
                    onClick={() => useApp.getState().setTheme('light')}
                  >
                    {t('common:theme.light')}
                  </button>
                  <button
                    type="button"
                    className={theme === 'dark' ? 'active' : ''}
                    aria-pressed={theme === 'dark'}
                    onClick={() => useApp.getState().setTheme('dark')}
                  >
                    {t('common:theme.dark')}
                  </button>
                </Segmented>
              </div>
              <span className="appearance-label">{t('settings:application.accentLabel')}</span>
              <div className="accent-grid" role="group" aria-label={t('settings:application.accentAria')}>
                {ACCENT_THEMES.map((option) => {
                  const active = accent === option.id;
                  const swatches = theme === 'dark' ? option.swatches : option.lightSwatches;
                  return (
                    <button
                      key={option.id}
                      type="button"
                      className={`accent-choice ${active ? 'active' : ''}`}
                      data-accent-option={option.id}
                      aria-pressed={active}
                      onClick={() => useApp.getState().setAccent(option.id)}
                    >
                      <span className="accent-swatches" aria-hidden="true">
                        <span className="accent-swatch" style={{ background: swatches[0] }} />
                        <span className="accent-swatch" style={{ background: swatches[1] }} />
                      </span>
                      <span className="accent-meta">
                        <span className="accent-name">{t(`common:accent.${option.id}.name`)}</span>
                        <span className="accent-desc">{t(`common:accent.${option.id}.description`)}</span>
                      </span>
                      {active && <Check size={14} className="accent-check" />}
                    </button>
                  );
                })}
              </div>
            </section>
            <section className="setting-card">
              <h3>{t('settings:application.soundTitle')}</h3>
              <div className="appearance-row">
                <span className="appearance-label">
                  {t('settings:application.soundToggleLabel')}
                  <InfoTip text={t('settings:application.soundHint')} />
                </span>
                <Segmented role="group" aria-label={t('settings:application.soundToggleAria')}>
                  <button
                    type="button"
                    data-sound-option="off"
                    className={!soundEnabled ? 'active' : ''}
                    aria-pressed={!soundEnabled}
                    onClick={() => useApp.getState().setSoundEnabled(false)}
                  >
                    {t('settings:application.soundOff')}
                  </button>
                  <button
                    type="button"
                    data-sound-option="on"
                    className={soundEnabled ? 'active' : ''}
                    aria-pressed={soundEnabled}
                    onClick={() => useApp.getState().setSoundEnabled(true)}
                  >
                    {t('settings:application.soundOn')}
                  </button>
                </Segmented>
              </div>
              <div className="form-actions">
                <button
                  type="button"
                  className="btn"
                  onClick={() =>
                    void call(window.collate.app.previewSound({ cue: 'complete' })).catch(
                      useApp.getState().setError,
                    )
                  }
                >
                  <Volume2 size={13} />
                  {t('settings:application.previewCompleteSound')}
                </button>
                <button
                  type="button"
                  className="btn"
                  onClick={() =>
                    void call(window.collate.app.previewSound({ cue: 'failed' })).catch(
                      useApp.getState().setError,
                    )
                  }
                >
                  <Volume2 size={13} />
                  {t('settings:application.previewFailedSound')}
                </button>
              </div>
            </section>
            <section className="setting-card">
              <div className="setting-card-title">
                <h3>{t('settings:application.privacyTitle')}</h3>
                <InfoTip text={t('settings:application.privacyDesc')} />
              </div>
              <textarea
                rows={4}
                value={exclusionText}
                onChange={(e) => setExclusionText(e.target.value)}
                spellCheck={false}
                placeholder=".env*&#10;*.pem&#10;*.key"
              />
              <div className="form-actions">
                <button
                  className="btn primary"
                  disabled={busy}
                  onClick={() =>
                    void run(async () => {
                      const list = exclusionText
                        .split('\n')
                        .map((s) => s.trim())
                        .filter(Boolean);
                      await useApp.getState().saveExclusions(list);
                      useApp.getState().notify('success', t('settings:application.exclusionsSaved'));
                    })
                  }
                >
                  <Save size={13} />
                  {t('settings:application.saveRules')}
                </button>
                <button
                  className="btn"
                  disabled={busy}
                  onClick={() => setExclusionText(DEFAULT_EXCLUSIONS.join('\n'))}
                >
                  <RotateCcw size={13} />
                  {t('settings:application.restoreDefault')}
                </button>
              </div>
            </section>
            <section className="setting-card">
              <div className="setting-card-title">
                <h3>{t('settings:application.storageTitle')}</h3>
                <InfoTip text={t('settings:application.storageHint')} />
              </div>
              <div className="form-actions">
                <button
                  className="btn"
                  disabled={busy}
                  onClick={() =>
                    void run(async () => {
                      const stats = await call(window.collate.storage.gc({}));
                      const store = useApp.getState();
                      const cleaned =
                        stats.snapshots +
                        stats.blobs +
                        stats.operations +
                        stats.runs +
                        stats.plans +
                        stats.drafts +
                        stats.decisions +
                        stats.sessions +
                        (stats.hookReports ?? 0);
                      if (cleaned === 0) {
                        store.notify('info', t('settings:application.gcEmpty'));
                      } else {
                        store.notify(
                          'success',
                          t('settings:application.gcDone', {
                            snapshots: stats.snapshots,
                            blobs: stats.blobs,
                            size: formatBytes(stats.bytes),
                          }),
                        );
                      }
                    })
                  }
                >
                  {t('settings:application.gcAction')}
                </button>
              </div>
            </section>
            <CliIntegrationCard busy={busy} run={run} />
            <section className="setting-card">
              <h3>Collate</h3>
              <p>
                Collate {capabilities?.version ?? '1.0.0'} · {capabilities?.platform}
              </p>
              <div className="form-actions">
                <button
                  className="btn"
                  onClick={() =>
                    void run(async () => {
                      const result = await call(window.collate.app.checkUpdates({}));
                      if (result.state === 'available') {
                        useApp
                          .getState()
                          .notify('info', result.notes || t('settings:application.updateAvailableFallback'), {
                            id: 'update',
                            title: t('settings:application.updateAvailableTitle', {
                              version: result.version ?? '',
                            }),
                            ttl: 0,
                            action: {
                              label: t('settings:application.openDownloadPage'),
                              run: () => {
                                if (result.url)
                                  void call(window.collate.app.openExternal({ url: result.url })).catch(
                                    useApp.getState().setError,
                                  );
                              },
                            },
                          });
                      } else
                        useApp
                          .getState()
                          .notify(
                            'info',
                            result.state === 'unconfigured'
                              ? t('settings:application.updateUnconfigured')
                              : t('settings:application.updateCurrent'),
                          );
                    })
                  }
                >
                  {t('settings:application.checkUpdates')}
                </button>
              </div>
            </section>
          </div>
        )}
      </ScrollArea>
    </Modal>
  );
}

const CLI_QUICK_COMMANDS = [
  { id: 'trust', command: 'collate trust' },
  { id: 'claude', command: 'collate integrate claude-code' },
  { id: 'cursor', command: 'collate integrate cursor' },
  { id: 'codex', command: 'collate integrate codex' },
  { id: 'doctor', command: 'collate doctor --ping' },
] as const;

function CliIntegrationCard({
  busy,
  run,
}: {
  busy: boolean;
  run: (fn: () => Promise<void>) => Promise<void>;
}) {
  const { t } = useTranslation(['settings', 'common']);
  const [status, setStatus] = useState<CliInstallStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const loadStatus = async () => {
    setLoading(true);
    try {
      const next = await call(window.collate.cli.status({}));
      setStatus(next);
    } catch (e) {
      useApp.getState().setError(e);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadStatus();
  }, []);

  const copyCommand = async (id: string, command: string) => {
    try {
      await call(window.collate.app.copy({ text: command }));
      setCopiedId(id);
      window.setTimeout(() => setCopiedId((prev) => (prev === id ? null : prev)), 1500);
    } catch (e) {
      useApp.getState().setError(e);
    }
  };

  return (
    <section className="setting-card cli-integration-card">
      <div className="setting-card-title">
        <h3>
          <Terminal size={14} style={{ verticalAlign: '-2px', marginRight: 6 }} />
          {t('settings:application.cliTitle')}
        </h3>
        <InfoTip text={t('settings:application.cliHint')} />
      </div>
      <div className="cli-status-row">
        {loading ? (
          <span className="pill">{t('common:actions.loading')}</span>
        ) : status ? (
          <>
            <span className={`pill ${status.installed ? 'accent' : ''}`}>
              {status.installState === 'conflict'
                ? t('settings:application.cliStatusConflict')
                : status.installed
                  ? t('settings:application.cliStatusInstalled')
                  : t('settings:application.cliStatusNotInstalled')}
            </span>
            <span className="pill mono">v{status.version}</span>
            {status.hosts.claudeCode && <span className="pill">Claude Code</span>}
            {status.hosts.cursor && <span className="pill">Cursor</span>}
            {status.hosts.codex && <span className="pill">Codex</span>}
          </>
        ) : null}
      </div>
      {status && (
        <div className="cli-meta-lines">
          <p className="cli-meta-path mono" title={status.installPath}>
            {t('settings:application.cliInstallPathLabel')}: {status.installPath}
          </p>
          {status.installState === 'conflict' && (
            <p className="cli-meta-warn">
              {t('settings:application.cliPathConflictHint', { path: status.installPath })}
            </p>
          )}
          {!status.bundledAvailable && (
            <p className="cli-meta-warn">{t('settings:application.cliBundledMissing')}</p>
          )}
          {status.installed && !status.inPath && status.platform !== 'windows' && (
            <p className="cli-meta-warn">
              {t('settings:application.cliPathHint', { dir: status.pathEntry })}
            </p>
          )}
        </div>
      )}
      <div className="form-actions">
        <button
          type="button"
          className="btn primary"
          disabled={busy || loading || !status?.bundledAvailable}
          onClick={() =>
            void run(async () => {
              const next = await call(window.collate.cli.install({}));
              setStatus(next);
              useApp.getState().notify('success', t('settings:application.cliInstalledToast'));
            })
          }
        >
          {status?.installed
            ? t('settings:application.cliReinstallAction')
            : t('settings:application.cliInstallAction')}
        </button>
        {status?.installed && (
          <button
            type="button"
            className="btn"
            disabled={busy || loading}
            onClick={() =>
              void run(async () => {
                const next = await call(window.collate.cli.uninstall({}));
                setStatus(next);
                useApp.getState().notify('success', t('settings:application.cliUninstalledToast'));
              })
            }
          >
            {t('settings:application.cliUninstallAction')}
          </button>
        )}
        <button
          type="button"
          className="btn ghost"
          disabled={busy || loading}
          onClick={() => void loadStatus()}
        >
          <RefreshCw size={13} />
          {t('settings:application.cliRefreshAction')}
        </button>
      </div>
      <div className="cli-commands">
        <p className="cli-commands-title">{t('settings:application.cliQuickCommandsTitle')}</p>
        <div className="cli-command-list">
          {CLI_QUICK_COMMANDS.map((item) => (
            <div className="cli-command-row" key={item.id}>
              <code className="mono">{item.command}</code>
              <button
                type="button"
                className="icon-btn xs"
                title={t('common:actions.copy')}
                aria-label={item.command}
                onClick={() => void copyCommand(item.id, item.command)}
              >
                {copiedId === item.id ? <Check size={12} /> : <Copy size={12} />}
              </button>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}

function ModalCancelButton({
  disabled,
  fallbackClose,
  label,
}: {
  disabled: boolean;
  fallbackClose: () => void;
  label: string;
}) {
  const modalClose = useContext(ModalCloseContext);
  return (
    <button
      type="button"
      className="btn"
      disabled={disabled}
      onClick={() => (modalClose ? modalClose() : fallbackClose())}
    >
      {label}
    </button>
  );
}

export function RuleEditor({ repoId, name, close }: { repoId: string; name: string; close: () => void }) {
  const { t } = useTranslation(['settings', 'common']);
  const [global, setGlobal] = useState(false);
  const [rule, setRule] = useState<Rule | null>(null);
  const [prompt, setPrompt] = useState('');
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [inferring, setInferring] = useState(false);
  const profileId = useApp((s) => s.profileId);
  const selectedModel = useApp((s) => s.selectedModel);
  const resolvedLocale = useApp((s) => s.resolvedLocale);
  const aiLanguage = useApp((s) => s.aiLanguage);
  const aiLocale = resolveAiLocale(aiLanguage, resolvedLocale);
  const activeBuiltinPrompt = defaultMessageRulePrompt(aiLocale);

  useEffect(() => {
    let alive = true;
    void call(window.collate.rules.get({ repoId: global ? null : repoId, kind: 'message' }))
      .then((r) => {
        if (alive) {
          setRule(r);
          setPrompt(extractMessageRulePrompt(r.content, aiLocale));
          setDirty(false);
        }
      })
      .catch(useApp.getState().setError);
    return () => {
      alive = false;
    };
  }, [repoId, global, aiLocale]);

  async function save() {
    const trimmed = prompt.trim();
    if (!trimmed || !rule || busy || inferring) return;
    setBusy(true);
    try {
      const updated = await call(
        window.collate.rules.save({
          repoId: global ? null : repoId,
          kind: 'message',
          expectedVersion: rule.bindingVersion,
          content: { prompt: trimmed },
        }),
      );
      setRule(updated);
      setPrompt(extractMessageRulePrompt(updated.content, aiLocale));
      setDirty(false);
      useApp
        .getState()
        .notify(
          'success',
          global ? t('settings:ruleEditor.savedGlobal') : t('settings:ruleEditor.savedRepo'),
        );
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    } finally {
      setBusy(false);
    }
  }

  async function inferFromHistory() {
    if (!profileId || busy || inferring) return;
    setInferring(true);
    try {
      const result = await call(
        window.collate.rules.infer({
          repoId,
          profileId,
          ...(selectedModel ? { model: selectedModel } : {}),
          limit: DEFAULT_RULE_INFER_LIMIT,
        }),
      );
      setPrompt(extractMessageRulePrompt(result.content, aiLocale));
      setDirty(true);
      useApp.getState().notify('info', t('settings:ruleEditor.inferredToast', { count: result.actualCount }));
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    } finally {
      setInferring(false);
    }
  }

  async function resetRepoRule() {
    if (global || !rule || rule.inherited || busy || inferring) return;
    setBusy(true);
    try {
      await call(
        window.collate.rules.reset({
          repoId,
          kind: 'message',
          expectedVersion: rule.bindingVersion,
        }),
      );
      const refreshed = await call(window.collate.rules.get({ repoId, kind: 'message' }));
      setRule(refreshed);
      setPrompt(extractMessageRulePrompt(refreshed.content, aiLocale));
      setDirty(false);
      useApp.getState().notify('success', t('settings:ruleEditor.resetRepoToast'));
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    } finally {
      setBusy(false);
    }
  }

  function restoreBuiltinDefault() {
    if (busy || inferring) return;
    setPrompt(activeBuiltinPrompt);
    setDirty(true);
    useApp.getState().notify('info', t('settings:ruleEditor.restoredBuiltinToast'));
  }

  async function copyRule() {
    if (!prompt.trim()) return;
    try {
      await call(window.collate.app.copy({ text: prompt }));
      useApp.getState().notify('success', t('settings:ruleEditor.copiedToast'));
    } catch (e) {
      useApp.getState().notify('error', formatAppError(e, i18n.t));
    }
  }

  const working = busy || inferring;

  const confirmDiscard = async () =>
    !dirty ||
    confirmDialog({
      title: t('common:confirm.discardTitle'),
      message: t('settings:ruleEditor.discardConfirm'),
      confirmLabel: t('common:actions.discard'),
      tone: 'warning',
    });

  const confirmSwitchScope = async () =>
    !dirty ||
    confirmDialog({
      title: t('common:confirm.discardTitle'),
      message: t('settings:ruleEditor.discardSwitchConfirm'),
      confirmLabel: t('common:actions.discard'),
      tone: 'warning',
    });

  return (
    <Modal
      title={t('settings:ruleEditor.title', { name })}
      className="rule-modal"
      initialFocusSelector=".rule-editor-textarea"
      close={close}
      beforeClose={confirmDiscard}
    >
      <div className="rule-body">
        <div className="rule-toolbar">
          <Segmented>
            <button
              className={!global ? 'active' : ''}
              disabled={working}
              onClick={() => {
                if (!global) return;
                void confirmSwitchScope().then((ok) => {
                  if (ok) setGlobal(false);
                });
              }}
            >
              {t('settings:ruleEditor.projectRule')}
            </button>
            <button
              className={global ? 'active' : ''}
              disabled={working}
              onClick={() => {
                if (global) return;
                void confirmSwitchScope().then((ok) => {
                  if (ok) setGlobal(true);
                });
              }}
            >
              {t('settings:ruleEditor.globalDefault')}
            </button>
          </Segmented>
          {!global && rule && (
            <span className={`rule-status-badge ${rule.inherited ? '' : 'custom'}`}>
              {rule.inherited
                ? t('settings:ruleEditor.inheritedBadge')
                : t('settings:ruleEditor.overrideBadge')}
            </span>
          )}
          {!global && rule?.inherited && <InfoTip text={t('settings:ruleEditor.inheritedInfoTip')} />}
          {global && <span className="rule-scope-note">{t('settings:ruleEditor.globalScopeNote')}</span>}
          <span className="spacer" />
          <button
            className="btn small ghost"
            disabled={!prompt.trim()}
            onClick={() => void copyRule()}
            title={t('settings:ruleEditor.copyRuleTitle')}
          >
            <Copy size={13} />
            {t('settings:ruleEditor.copyRule')}
          </button>
        </div>

        <p className="rule-hint">{t('settings:ruleEditor.hint')}</p>

        <textarea
          aria-label={t('settings:ruleEditor.textareaAria')}
          className="rule-editor-textarea"
          value={prompt}
          disabled={!rule || inferring}
          spellCheck={false}
          placeholder={t('settings:ruleEditor.textareaPlaceholder')}
          onChange={(e) => {
            setPrompt(e.target.value);
            setDirty(true);
          }}
          onKeyDown={(event) => {
            if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
              event.preventDefault();
              void save();
            }
          }}
        />

        <div className="form-actions">
          <button
            className="btn"
            disabled={working || !profileId}
            title={t('settings:ruleEditor.inferTitle', { name, limit: DEFAULT_RULE_INFER_LIMIT })}
            onClick={() => void inferFromHistory()}
          >
            <Sparkles size={13} />
            {inferring ? t('settings:ruleEditor.inferring') : t('settings:ruleEditor.inferFromHistory')}
          </button>
          <button
            className="btn"
            disabled={working || prompt.trim() === activeBuiltinPrompt.trim()}
            onClick={restoreBuiltinDefault}
          >
            <RotateCcw size={13} />
            {t('settings:ruleEditor.restoreBuiltin')}
          </button>
          {!global && rule && !rule.inherited && (
            <button className="btn" disabled={working} onClick={() => void resetRepoRule()}>
              {t('settings:ruleEditor.restoreInherited')}
            </button>
          )}
          <span className="spacer" />
          <ModalCancelButton
            disabled={working}
            fallbackClose={() => {
              void confirmDiscard().then((ok) => {
                if (ok) close();
              });
            }}
            label={t('common:actions.cancel')}
          />
          <button
            className="btn primary"
            disabled={!rule || !prompt.trim() || working}
            onClick={() => void save()}
          >
            <Save size={13} />
            {busy ? t('settings:ruleEditor.saving') : t('settings:ruleEditor.saveRule')}
          </button>
        </div>
      </div>
    </Modal>
  );
}
